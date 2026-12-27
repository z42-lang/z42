//! Native JIT frame, compiled entry descriptors, compact inline buffer + per-thread register slab, and `enter_compiled`.

use core::mem::MaybeUninit;
use std::sync::atomic::AtomicU32;

use z42_rs::engine::layout::NativeFrame;
use z42_rs::engine::scalar::ScalarIntLeaf;
use z42_rs::engine::services::AbiRegBuffer;
use z42_abi::types::{
    AbiCallArgs, AbiCallArgsKind, AbiExecOutcome, AbiOpaqueSpan, AbiValue, FuncHandle,
    ThreadHandle,
};

use super::state::JitRuntime;

/// Inline frames need no slab guard. Wider frames normally borrow slots from
/// the current thread’s Core slab and fall back to owned storage if unavailable.
#[cfg(any(not(debug_assertions), test))]
pub(crate) const INLINE_JIT_REG_CAP: usize = 24;
#[cfg(all(debug_assertions, not(test)))]
pub(crate) const INLINE_JIT_REG_CAP: usize = 0;

/// Borrowed handle to the current thread's Core-owned contiguous virtual register slab.
#[derive(Clone, Copy)]
pub(crate) struct RegSlabAccess {
    pub(crate) slab_ptr: *mut AbiRegBuffer,
    pub(crate) thread: ThreadHandle,
    pub(crate) push_chunk: unsafe extern "C" fn(ThreadHandle, usize) -> u8,
    pub(crate) pop_chunk: unsafe extern "C" fn(ThreadHandle),
}

/// JIT helper return code indicating an async frame captured its continuation and
/// must unwind out of compiled machine code past managed `catch` handlers.
pub(crate) const JIT_STATUS_SUSPEND: u8 = 2;

/// JIT helper return code indicating a non-catchable internal or fatal VM error.
pub(crate) const JIT_STATUS_INTERNAL_ERROR: u8 = 4;

/// Native compiled function entry signature.
pub(crate) type JitFn = unsafe extern "C" fn(frame: *mut NativeFrame, ctx: ThreadHandle) -> u8;

/// Native compiled async-continuation resume entry signature (`site_idx` selects the post-suspend target).
pub(crate) type JitResumeFn =
    unsafe extern "C" fn(frame: *mut NativeFrame, ctx: ThreadHandle, site_idx: i32) -> u8;

// ── JitFrame ────────────────────────────────────────────────────────────────

/// RAII lease releasing a thread `RegSlab` window (or standalone fallback `Vec`) on drop.
struct SlabGuard {
    slab_ptr: *mut AbiRegBuffer,
    slab_start: usize,
    slab_thread: ThreadHandle,
    pop_chunk: Option<unsafe extern "C" fn(ThreadHandle)>,
    #[allow(dead_code)]
    heap_regs: Vec<AbiValue>,
}

impl Drop for SlabGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if !self.slab_ptr.is_null() {
            if self.pop_chunk.is_none() {
                unsafe { (*self.slab_ptr).len = self.slab_start };
            } else {
                self.drop_pushed_chunk_cold();
            }
        }
    }
}

impl SlabGuard {
    #[cold]
    #[inline(never)]
    fn drop_pushed_chunk_cold(&mut self) {
        if let Some(pop_fn) = self.pop_chunk.take() {
            unsafe { pop_fn(self.slab_thread) };
        }
    }

    #[inline(always)]
    fn acquire(slab: Option<RegSlabAccess>, len: usize) -> (AbiRegBuffer, Self) {
        if let Some(s) = slab {
            let hdr = unsafe { &mut *s.slab_ptr };
            let start = hdr.len;
            let end = start.saturating_add(len);
            if end <= hdr.cap && (!hdr.ptr.is_null() || len == 0) {
                hdr.len = end;
                let ptr = if len == 0 {
                    core::ptr::null_mut()
                } else {
                    unsafe { hdr.ptr.add(start) }
                };
                return (
                    AbiRegBuffer {
                        ptr,
                        len,
                        cap: len,
                    },
                    Self {
                        slab_ptr: s.slab_ptr,
                        slab_start: start,
                        slab_thread: s.thread,
                        pop_chunk: None,
                        heap_regs: Vec::new(),
                    },
                );
            }
            if let Some(res) = Self::acquire_cold(s, len) {
                return res;
            }
        }
        Self::alloc_heap_fallback(len)
    }

    #[cold]
    #[inline(never)]
    fn acquire_cold(s: RegSlabAccess, len: usize) -> Option<(AbiRegBuffer, Self)> {
        let rc = unsafe { (s.push_chunk)(s.thread, len) };
        if rc > 1 {
            return None;
        }
        let hdr = unsafe { &mut *s.slab_ptr };
        debug_assert!(hdr.cap >= len && !hdr.ptr.is_null());
        hdr.len = len;
        Some((
            AbiRegBuffer {
                ptr: hdr.ptr,
                len,
                cap: len,
            },
            Self {
                slab_ptr: s.slab_ptr,
                slab_start: 0,
                slab_thread: s.thread,
                pop_chunk: if rc == 1 { Some(s.pop_chunk) } else { None },
                heap_regs: Vec::new(),
            },
        ))
    }

    #[cold]
    #[inline(never)]
    fn alloc_heap_fallback(len: usize) -> (AbiRegBuffer, Self) {
        let mut regs = vec![AbiValue::NULL; len];
        let buf = AbiRegBuffer {
            ptr: if len == 0 {
                core::ptr::null_mut()
            } else {
                regs.as_mut_ptr()
            },
            len: regs.len(),
            cap: regs.capacity(),
        };
        (
            buf,
            Self {
                slab_ptr: core::ptr::null_mut(),
                slab_start: 0,
                slab_thread: core::ptr::null(),
                pop_chunk: None,
                heap_regs: regs,
            },
        )
    }
}

/// Native activation-frame constructor namespace.
///
/// Small-to-medium frames (`<= INLINE_JIT_REG_CAP` registers) construct a zero-`Drop` stack-local
/// [`NativeFrame`] with zero slab-cursor traffic, zero `Vec` fields, and zero unwind landing pad.
/// Wider frames (`> INLINE_JIT_REG_CAP` registers) lazily query the thread's Core-owned contiguous
/// `RegSlab` (`VmLayout::vm_reg_slab_offset`) and release it via [`SlabGuard`].
pub(crate) struct JitFrame;

impl JitFrame {
    /// Construct a native frame in-place from contiguous values and invoke `run`.
    #[inline(always)]
    pub(crate) fn with_values<T>(
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        max_reg: usize,
        values: &[AbiValue],
        frame_id: u32,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut NativeFrame) -> T,
    ) -> T {
        let len = max_reg + 1;
        let copy_len = values.len().min(len);
        if INLINE_JIT_REG_CAP > 0 && len <= INLINE_JIT_REG_CAP {
            let mut inline_regs = [const { MaybeUninit::<AbiValue>::uninit() }; INLINE_JIT_REG_CAP];
            for (slot, &val) in inline_regs[..copy_len].iter_mut().zip(values) {
                slot.write(val);
            }
            for slot in &mut inline_regs[copy_len..len] {
                slot.write(AbiValue::NULL);
            }
            let mut native = NativeFrame {
                regs: AbiRegBuffer {
                    ptr: inline_regs.as_mut_ptr().cast::<AbiValue>(),
                    len,
                    cap: INLINE_JIT_REG_CAP,
                },
                ret: AbiValue::NULL,
                has_ret: 0,
                _pad: [0; 3],
                frame_id,
                method_type_args: mta,
            };
            return run(&mut native);
        }
        Self::with_values_slab(slab_fn(), len, copy_len, values, frame_id, mta, run)
    }

    #[inline(never)]
    fn with_values_slab<T>(
        slab: Option<RegSlabAccess>,
        len: usize,
        copy_len: usize,
        values: &[AbiValue],
        frame_id: u32,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut NativeFrame) -> T,
    ) -> T {
        let (regs, _guard) = SlabGuard::acquire(slab, len);
        let dst = regs.ptr;
        unsafe {
            if copy_len > 0 {
                core::ptr::copy_nonoverlapping(values.as_ptr(), dst, copy_len);
            }
            for i in copy_len..len {
                dst.add(i).write(AbiValue::NULL);
            }
        }
        let mut native = NativeFrame {
            regs,
            ret: AbiValue::NULL,
            has_ret: 0,
            _pad: [0; 3],
            frame_id,
            method_type_args: mta,
        };
        run(&mut native)
    }

    /// Construct a native frame in-place from an [`AbiCallArgs`] view and invoke `run`.
    #[inline(always)]
    pub(crate) unsafe fn with_prepared<T>(
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        max_reg: usize,
        args: &AbiCallArgs,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut NativeFrame) -> T,
    ) -> Result<T, String> {
        let len = max_reg + 1;
        let values: &[AbiValue] = if args.values_len == 0 {
            &[]
        } else if args.values_ptr.is_null() {
            return Err("null call arguments pointer".to_owned());
        } else {
            unsafe { core::slice::from_raw_parts(args.values_ptr, args.values_len) }
        };
        let indices: &[u32] = if args.indices_len == 0 {
            &[]
        } else if args.indices_ptr.is_null() {
            return Err("null register index pointer".to_owned());
        } else {
            unsafe { core::slice::from_raw_parts(args.indices_ptr, args.indices_len) }
        };

        if INLINE_JIT_REG_CAP > 0 && len <= INLINE_JIT_REG_CAP {
            let mut inline_regs = [const { MaybeUninit::<AbiValue>::uninit() }; INLINE_JIT_REG_CAP];
            let filled = match args.kind {
                AbiCallArgsKind::Values => {
                    let n = values.len().min(len);
                    for (slot, &val) in inline_regs[..n].iter_mut().zip(values) {
                        slot.write(val);
                    }
                    n
                }
                AbiCallArgsKind::Registers => {
                    let mut written = 0usize;
                    for (dst_idx, &src_reg) in indices.iter().enumerate() {
                        let Some(&val) = values.get(src_reg as usize) else {
                            return Err(format!("undefined register %{src_reg}"));
                        };
                        if dst_idx < len {
                            inline_regs[dst_idx].write(val);
                            written = dst_idx + 1;
                        }
                    }
                    written
                }
                AbiCallArgsKind::Receiver => {
                    let mut written = 0usize;
                    if len > 0 {
                        inline_regs[0].write(args.receiver);
                        written = 1;
                    }
                    for (i, &src_reg) in indices.iter().enumerate() {
                        let Some(&val) = values.get(src_reg as usize) else {
                            return Err(format!("undefined register %{src_reg}"));
                        };
                        let dst_idx = i + 1;
                        if dst_idx < len {
                            inline_regs[dst_idx].write(val);
                            written = dst_idx + 1;
                        }
                    }
                    written
                }
            };
            for slot in &mut inline_regs[filled..len] {
                slot.write(AbiValue::NULL);
            }
            let mut native = NativeFrame {
                regs: AbiRegBuffer {
                    ptr: inline_regs.as_mut_ptr().cast::<AbiValue>(),
                    len,
                    cap: INLINE_JIT_REG_CAP,
                },
                ret: AbiValue::NULL,
                has_ret: 0,
                _pad: [0; 3],
                frame_id: 0,
                method_type_args: mta,
            };
            return Ok(run(&mut native));
        }

        Self::with_prepared_slab(slab_fn(), len, args, values, indices, mta, run)
    }

    #[inline(never)]
    fn with_prepared_slab<T>(
        slab: Option<RegSlabAccess>,
        len: usize,
        args: &AbiCallArgs,
        values: &[AbiValue],
        indices: &[u32],
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut NativeFrame) -> T,
    ) -> Result<T, String> {
        let (regs, _guard) = SlabGuard::acquire(slab, len);
        let dst = regs.ptr;
        let filled = match args.kind {
            AbiCallArgsKind::Values => {
                let n = values.len().min(len);
                if n > 0 {
                    unsafe { core::ptr::copy_nonoverlapping(values.as_ptr(), dst, n) };
                }
                n
            }
            AbiCallArgsKind::Registers => {
                let mut written = 0usize;
                for (dst_idx, &src_reg) in indices.iter().enumerate() {
                    let Some(&val) = values.get(src_reg as usize) else {
                        return Err(format!("undefined register %{src_reg}"));
                    };
                    if dst_idx < len {
                        unsafe { dst.add(dst_idx).write(val) };
                        written = dst_idx + 1;
                    }
                }
                written
            }
            AbiCallArgsKind::Receiver => {
                let mut written = 0usize;
                if len > 0 {
                    unsafe { dst.write(args.receiver) };
                    written = 1;
                }
                for (i, &src_reg) in indices.iter().enumerate() {
                    let Some(&val) = values.get(src_reg as usize) else {
                        return Err(format!("undefined register %{src_reg}"));
                    };
                    let dst_idx = i + 1;
                    if dst_idx < len {
                        unsafe { dst.add(dst_idx).write(val) };
                        written = dst_idx + 1;
                    }
                }
                written
            }
        };
        for i in filled..len {
            unsafe { dst.add(i).write(AbiValue::NULL) };
        }
        let mut native = NativeFrame {
            regs,
            ret: AbiValue::NULL,
            has_ret: 0,
            _pad: [0; 3],
            frame_id: 0,
            method_type_args: mta,
        };
        Ok(run(&mut native))
    }

    #[inline(always)]
    pub(crate) fn take_ret(native: &NativeFrame) -> Option<AbiValue> {
        if native.has_ret != 0 {
            Some(native.ret)
        } else {
            None
        }
    }
}

// ── NativeFrame slice helpers for JIT runtime helpers ───────────────────────

#[inline(always)]
pub(crate) unsafe fn frame_regs<'a>(frame: *const NativeFrame) -> &'a [AbiValue] {
    let buf = unsafe { (*frame).regs };
    if buf.ptr.is_null() || buf.len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(buf.ptr, buf.len) }
    }
}

#[inline(always)]
pub(crate) unsafe fn frame_regs_mut<'a>(frame: *mut NativeFrame) -> &'a mut [AbiValue] {
    let buf = unsafe { (*frame).regs };
    if buf.ptr.is_null() || buf.len == 0 {
        &mut []
    } else {
        unsafe { core::slice::from_raw_parts_mut(buf.ptr, buf.len) }
    }
}

#[inline(always)]
pub(crate) unsafe fn frame_recv0(frame: *const NativeFrame) -> *const AbiValue {
    let buf = unsafe { (*frame).regs };
    if buf.ptr.is_null() || buf.len == 0 {
        core::ptr::null()
    } else {
        buf.ptr
    }
}

// ── FnEntry ─────────────────────────────────────────────────────────────────

/// One compiled native function entry owned by [`JitRuntime`].
#[derive(Clone)]
pub(crate) struct FnEntry {
    pub ptr: *const u8,
    pub max_reg: usize,
    pub param_count: usize,
    pub func: FuncHandle,
    pub forward: Option<u32>,
    pub has_direct_field_reader: bool,
    /// Verified single-block integer virtual leaf (`x <op> k` / `k - x`), evaluated
    /// directly inside `jit_vcall` without frame creation or Core FFI.
    pub scalar_leaf: Option<ScalarIntLeaf>,
    /// Verified single-block pure field-expression virtual method (`this.f0 <op> this.f1`
    /// or `arg0 <op> this.f0`), published into inline `JitVCallFieldExprPic` slots.
    pub field_expr: Option<z42_rs::engine::scalar::VCallFieldExpr>,
    /// Verified single-append fast path (`List<T>.Add`-like), evaluated directly
    /// inside `call_compiled` without frame creation or Core FFI.
    pub guarded_append: Option<std::sync::Arc<z42_rs::engine::append::GuardedAppend>>,
    /// Verified bounds-checked indexer fast path (`List<T>.get_Item`-like), evaluated
    /// directly inside `call_compiled` and published to inline `JitAppendIc` sites.
    pub guarded_index_get: Option<std::sync::Arc<z42_rs::engine::index_get::GuardedIndexGet>>,
    /// Verified 1-arg tag-guarded field getter / tag predicate, evaluated inside
    /// `call_compiled` and published to inline `JitAppendIc` (`CALL_IC_GUARDED_FIELD`) sites.
    pub guarded_field_get:
        Option<std::sync::Arc<z42_rs::engine::guarded_field::GuardedFieldGet>>,
    /// Verified 2-arg tag-guarded linear key-lookup getter, published to inline
    /// `JitAppendIc` (`CALL_IC_GUARDED_KEY`) sites.
    pub guarded_key_get:
        Option<std::sync::Arc<z42_rs::engine::guarded_key::GuardedKeyGet>>,
    /// Keep folded wrappers, field readers and specialized leaf calls on Core dispatch.
    pub core_vcall: bool,
    pub call_init_ready_ptr: *const AtomicU32,
    pub barrier_epoch_ptr: *const AtomicU32,
}

unsafe impl Send for FnEntry {}
unsafe impl Sync for FnEntry {}

impl FnEntry {
    pub(crate) fn rejected() -> Self {
        Self {
            ptr: core::ptr::null(),
            max_reg: 0,
            param_count: 0,
            func: core::ptr::null(),
            forward: None,
            has_direct_field_reader: false,
            scalar_leaf: None,
            field_expr: None,
            guarded_append: None,
            guarded_index_get: None,
            guarded_field_get: None,
            guarded_key_get: None,
            core_vcall: true,
            call_init_ready_ptr: core::ptr::null(),
            barrier_epoch_ptr: core::ptr::null(),
        }
    }

    #[inline]
    pub(crate) fn is_rejected(&self) -> bool {
        self.ptr.is_null()
    }
}

// ── NativeOutcome & enter_compiled ──────────────────────────────────────────

#[must_use]
pub(crate) enum NativeOutcome {
    Returned(Option<AbiValue>),
    Suspended,
    Threw,
    InternalError,
}

impl NativeOutcome {
    #[inline]
    pub(crate) fn store_into(self, regs: &mut [AbiValue], dst: u32) -> u8 {
        match self {
            NativeOutcome::Returned(ret) => {
                if let Some(slot) = regs.get_mut(dst as usize) {
                    *slot = ret.unwrap_or(AbiValue::NULL);
                }
                0
            }
            NativeOutcome::Suspended => {
                if regs
                    .get(dst as usize)
                    .is_none_or(|v| v.tag != z42_abi::types::value_tag::STRUCT_REF)
                {
                    if let Some(slot) = regs.get_mut(dst as usize) {
                        *slot = AbiValue::NULL;
                    }
                }
                JIT_STATUS_SUSPEND
            }
            NativeOutcome::Threw => 1,
            NativeOutcome::InternalError => JIT_STATUS_INTERNAL_ERROR,
        }
    }

    #[inline]
    pub(crate) unsafe fn into_abi_outcome(self, rt: &JitRuntime, ctx: ThreadHandle) -> AbiExecOutcome {
        match self {
            NativeOutcome::Returned(None) => AbiExecOutcome::VOID,
            NativeOutcome::Returned(Some(v)) => AbiExecOutcome::returned(v),
            NativeOutcome::Suspended => AbiExecOutcome::SUSPENDED,
            NativeOutcome::Threw => {
                let mut exc = AbiValue::NULL;
                let _ = unsafe { (rt.services.frame.take_exception)(ctx, &mut exc) };
                AbiExecOutcome::thrown(exc)
            }
            NativeOutcome::InternalError => AbiExecOutcome::INTERNAL_ERROR,
        }
    }
}

/// Sentinel matching `Core`'s `frames::PC_UNSET`: top frame has no active call site PC.
pub(crate) const PC_UNSET: u32 = u32::MAX;

/// Stamp the running thread's top `VmFrame::pc` inline via `AbiFrameStack` (0 FFI calls).
#[inline(always)]
pub(crate) unsafe fn inline_set_top_pc(rt: &JitRuntime, ctx: ThreadHandle, pc: u32) {
    let fs = unsafe { rt.services.frame_stack_ptr(ctx) };
    if !fs.is_null() {
        let len = unsafe { (*fs).len };
        if len > 0 {
            unsafe { (*(*fs).ptr.add(len - 1)).pc = pc };
            return;
        }
    }
    unsafe { (rt.services.frame.set_top_frame_pc)(ctx, pc) };
}

/// RAII guard that stamps the running thread's top `VmFrame::pc` for the duration of a
/// call/barrier and resets it to [`PC_UNSET`] on every exit path.
pub(crate) struct TopPcGuard<'a> {
    rt: &'a JitRuntime,
    ctx: ThreadHandle,
}

impl<'a> TopPcGuard<'a> {
    #[inline(always)]
    pub(crate) unsafe fn new(rt: &'a JitRuntime, ctx: ThreadHandle, pc: u32) -> Self {
        unsafe { inline_set_top_pc(rt, ctx, pc) };
        Self { rt, ctx }
    }
}

impl Drop for TopPcGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        unsafe { inline_set_top_pc(self.rt, self.ctx, PC_UNSET) };
    }
}

/// Push a nested activation frame directly onto `AbiFrameStack` when `len > 0 && len < cap`,
/// falling back to `FrameService::push_frame` for bottom frames (`engine_guards::install`)
/// and buffer growth.
#[inline(always)]
unsafe fn inline_push_frame(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    func: FuncHandle,
    regs_buf: *const AbiRegBuffer,
) {
    let fs = unsafe { rt.services.frame_stack_ptr(ctx) };
    if !fs.is_null() {
        let h = unsafe { &mut *fs };
        let len = h.len;
        if len > 0 && len < h.cap {
            let tagged_regs = if regs_buf.is_null() {
                core::ptr::null()
            } else {
                (regs_buf as usize | z42_rs::engine::services::ABI_FRAME_REGS_TAG) as *const core::ffi::c_void
            };
            unsafe {
                h.ptr.add(len).write(z42_rs::engine::services::AbiVmFrame {
                    func,
                    regs: tagged_regs,
                    pc: u32::MAX,
                    arena_seq: h.arena_seq,
                    stack_obj_base: h.stack_obj_base,
                    stack_arr_base: h.stack_arr_base,
                    struct_base: h.struct_base,
                    transient_base: h.transient_base,
                });
            }
            let new_len = len + 1;
            h.len = new_len;
            h.depth.store(new_len, std::sync::atomic::Ordering::Relaxed);
            return;
        }
    }
    let _ = unsafe { (rt.services.frame.push_frame)(ctx, func, regs_buf) };
}

/// Pop an arena-clean nested activation frame directly from `AbiFrameStack` when
/// `len > 1 && arena_seq == top.arena_seq`, falling back to `FrameService::pop_frame`
/// for bottom frames (`engine_guards::release`) or frames that grew a frame arena.
#[inline(always)]
unsafe fn inline_pop_frame(rt: &JitRuntime, ctx: ThreadHandle) {
    let fs = unsafe { rt.services.frame_stack_ptr(ctx) };
    if !fs.is_null() {
        let h = unsafe { &mut *fs };
        let len = h.len;
        if len > 1 {
            let new_len = len - 1;
            let top = unsafe { &*h.ptr.add(new_len) };
            if h.arena_seq == top.arena_seq {
                h.len = new_len;
                h.depth.store(new_len, std::sync::atomic::Ordering::Relaxed);
                return;
            }
        }
    }
    unsafe { (rt.services.frame.pop_frame)(ctx) };
}

/// The single native activation sequence:
/// inline `FrameStack` push → invoke compiled machine code → inline `FrameStack` pop.
/// `frame` must already be pinned at its execution address (`sync_native_regs` called).
#[inline]
pub(crate) unsafe fn enter_compiled(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    code: *const u8,
    func: FuncHandle,
    frame: &mut NativeFrame,
    masked: bool,
) -> NativeOutcome {
    let jit_fn: JitFn = unsafe { core::mem::transmute(code) };
    let regs_ptr = if masked {
        (&frame.regs as *const AbiRegBuffer)
            .map_addr(|a| a | z42_rs::engine::services::ABI_FRAME_NATIVE_TAG)
    } else {
        &frame.regs as *const AbiRegBuffer
    };
    unsafe { inline_push_frame(rt, ctx, func, regs_ptr) };
    let r = unsafe { jit_fn(frame, ctx) };
    unsafe { inline_pop_frame(rt, ctx) };
    if r == 0 {
        NativeOutcome::Returned(JitFrame::take_ret(frame))
    } else if r == JIT_STATUS_SUSPEND {
        NativeOutcome::Suspended
    } else if r == JIT_STATUS_INTERNAL_ERROR {
        NativeOutcome::InternalError
    } else {
        NativeOutcome::Threw
    }
}

/// Compiled native async-resume entry owned by a [`JitSlot`].
pub(crate) struct ResumeEntry {
    pub ptr: *const u8,
    pub max_reg: usize,
    pub func: FuncHandle,
    /// Hidden `sret` register index (`param_count`) when the function uses indirect struct return.
    pub sret_reg: Option<u32>,
    /// Ordered `(resume_block, resume_instr)` table indexed by `site_idx`.
    pub sites: Box<[(u32, u32)]>,
}

unsafe impl Send for ResumeEntry {}
unsafe impl Sync for ResumeEntry {}

impl ResumeEntry {
    #[inline]
    pub(crate) fn site_index(&self, resume_block: u32, resume_instr: u32) -> Option<i32> {
        self.sites
            .iter()
            .position(|&(b, i)| b == resume_block && i == resume_instr)
            .and_then(|idx| i32::try_from(idx).ok())
    }
}

/// Native activation sequence for resuming an async continuation directly at `site_idx`.
#[inline]
pub(crate) unsafe fn enter_compiled_resume(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    entry: &ResumeEntry,
    frame: &mut NativeFrame,
    site_idx: i32,
) -> NativeOutcome {
    let resume_fn: JitResumeFn = unsafe { core::mem::transmute(entry.ptr) };
    unsafe { inline_push_frame(rt, ctx, entry.func, &frame.regs) };
    let r = unsafe { resume_fn(frame, ctx, site_idx) };
    if r == 0 && frame.has_ret == 0 {
        if let Some(sret_reg) = entry.sret_reg {
            let idx = sret_reg as usize;
            if idx < frame.regs.len {
                let sret_val = unsafe { *frame.regs.ptr.add(idx) };
                if sret_val.tag == z42_abi::types::value_tag::STRUCT_REF {
                    let slot_idx = sret_val.payload as u32;
                    let owner_fid = (sret_val.payload >> 32) as u32;
                    let mut boxed = AbiValue::NULL;
                    let st = unsafe {
                        (rt.services.structs.box_struct_slot)(ctx, slot_idx, owner_fid, &mut boxed)
                    };
                    unsafe { inline_pop_frame(rt, ctx) };
                    return if st == z42_abi::component::ComponentStatus::OK {
                        NativeOutcome::Returned(Some(boxed))
                    } else {
                        NativeOutcome::InternalError
                    };
                }
            }
            unsafe { inline_pop_frame(rt, ctx) };
            return NativeOutcome::InternalError;
        }
    }
    unsafe { inline_pop_frame(rt, ctx) };
    if r == 0 {
        NativeOutcome::Returned(JitFrame::take_ret(frame))
    } else if r == JIT_STATUS_SUSPEND {
        NativeOutcome::Suspended
    } else if r == JIT_STATUS_INTERNAL_ERROR {
        NativeOutcome::InternalError
    } else {
        NativeOutcome::Threw
    }
}

#[inline(always)]
pub(crate) unsafe fn call_entry(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    entry: &FnEntry,
    frame: &mut NativeFrame,
) -> NativeOutcome {
    unsafe { enter_compiled(rt, ctx, entry.ptr, entry.func, frame, true) }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
