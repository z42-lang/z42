//! Native JIT frame, compiled entry descriptors, inline/pooled register storage, and `enter_compiled`.

use core::mem::MaybeUninit;
use std::cell::RefCell;
use std::sync::atomic::AtomicU32;

use z42_abi::layout::NativeFrame;
use z42_abi::scalar::ScalarIntLeaf;
use z42_abi::services::AbiRegBuffer;
use z42_abi::types::{
    AbiCallArgs, AbiCallArgsKind, AbiExecOutcome, AbiOpaqueSpan, AbiValue, FuncHandle,
    ThreadHandle,
};

use super::state::JitRuntime;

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

// ── Inline & thread-local register storage ──────────────────────────────────
// Small frames (<= 24 registers in release / crate unit tests) live inline on the Rust
// stack with zero heap allocation and zero `thread_local!` (`__tls_get_addr@PLT`) pool
// traffic. Larger frames (and debug non-test builds, to preserve deep-recursion 1 MiB
// stack headroom) spill to `JIT_REG_POOL`. While active on the call stack, `&frame.native.regs`
// is enrolled in Core's `VmFrame` so Core's GC scans every live register.

#[cfg(any(not(debug_assertions), test))]
pub(crate) const INLINE_JIT_REG_CAP: usize = 24;
#[cfg(all(debug_assertions, not(test)))]
pub(crate) const INLINE_JIT_REG_CAP: usize = 0;

const MAX_POOLED_REGS: usize = 32;
const MAX_POOLED_CAP: usize = 1024;

thread_local! {
    static JIT_REG_POOL: RefCell<Vec<Vec<AbiValue>>> = const { RefCell::new(Vec::new()) };
}

#[cold]
#[inline(never)]
fn acquire_regs_vec(need: usize) -> Vec<AbiValue> {
    let mut v = JIT_REG_POOL.with(|pool| pool.borrow_mut().pop()).unwrap_or_default();
    v.clear();
    if v.capacity() < need {
        v.reserve(need - v.capacity());
    }
    v
}

#[cold]
#[inline(never)]
fn recycle_regs_vec(mut v: Vec<AbiValue>) {
    if v.capacity() > MAX_POOLED_CAP {
        return;
    }
    v.clear();
    JIT_REG_POOL.with(|pool| {
        let mut p = pool.borrow_mut();
        if p.len() < MAX_POOLED_REGS {
            p.push(v);
        }
    });
}

// ── JitFrame ────────────────────────────────────────────────────────────────

/// Owned native activation frame wrapping [`NativeFrame`].
///
/// Small frames store registers inline in `inline_regs` (zero TLS/heap traffic); larger
/// frames spill to `heap_regs` (sourced from `JIT_REG_POOL`). [`JitFrame::sync_native_regs`]
/// pins `native.regs` to the live storage at the frame's execution address before `push_frame`.
pub(crate) struct JitFrame {
    pub(crate) native: NativeFrame,
    inline_len: usize,
    inline_regs: [MaybeUninit<AbiValue>; INLINE_JIT_REG_CAP],
    heap_regs: Vec<AbiValue>,
}

impl JitFrame {
    #[inline(always)]
    fn new_inline_uninit(frame_id: u32, mta: AbiOpaqueSpan) -> Self {
        Self {
            native: NativeFrame {
                regs: AbiRegBuffer::EMPTY,
                ret: AbiValue::NULL,
                has_ret: 0,
                _pad: [0; 3],
                frame_id,
                method_type_args: mta,
            },
            inline_len: 0,
            inline_regs: [const { MaybeUninit::uninit() }; INLINE_JIT_REG_CAP],
            heap_regs: Vec::new(),
        }
    }

    /// Pin `native.regs` to this frame's live register storage at its final stack address.
    #[inline(always)]
    pub(crate) fn sync_native_regs(&mut self) {
        if INLINE_JIT_REG_CAP > 0 && self.heap_regs.is_empty() {
            self.native.regs = AbiRegBuffer {
                ptr: self.inline_regs.as_mut_ptr().cast::<AbiValue>(),
                len: self.inline_len,
                cap: INLINE_JIT_REG_CAP,
            };
        } else {
            self.native.regs = AbiRegBuffer {
                ptr: self.heap_regs.as_mut_ptr(),
                len: self.heap_regs.len(),
                cap: self.heap_regs.capacity(),
            };
        }
    }

    /// Construct a native frame in-place from contiguous values and invoke `run`.
    #[inline(always)]
    pub(crate) fn with_values<T>(
        max_reg: usize,
        values: &[AbiValue],
        frame_id: u32,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let len = max_reg + 1;
        let copy_len = values.len().min(len);
        let mut frame = Self::new_inline_uninit(frame_id, mta);
        if INLINE_JIT_REG_CAP > 0 && len <= INLINE_JIT_REG_CAP {
            for (slot, &val) in frame.inline_regs[..copy_len].iter_mut().zip(values) {
                slot.write(val);
            }
            for slot in &mut frame.inline_regs[copy_len..len] {
                slot.write(AbiValue::NULL);
            }
            frame.inline_len = len;
        } else {
            let mut vec = acquire_regs_vec(len);
            vec.extend_from_slice(&values[..copy_len]);
            vec.resize(len, AbiValue::NULL);
            frame.heap_regs = vec;
        }
        frame.sync_native_regs();
        run(&mut frame)
    }

    /// Construct a native frame in-place from an [`AbiCallArgs`] view and invoke `run`.
    #[inline(always)]
    pub(crate) unsafe fn with_prepared<T>(
        max_reg: usize,
        args: &AbiCallArgs,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut Self) -> T,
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

        let mut frame = Self::new_inline_uninit(0, mta);
        if INLINE_JIT_REG_CAP > 0 && len <= INLINE_JIT_REG_CAP {
            let filled = match args.kind {
                AbiCallArgsKind::Values => {
                    let n = values.len().min(len);
                    for (slot, &val) in frame.inline_regs[..n].iter_mut().zip(values) {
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
                            frame.inline_regs[dst_idx].write(val);
                            written = dst_idx + 1;
                        }
                    }
                    written
                }
                AbiCallArgsKind::Receiver => {
                    let mut written = 0usize;
                    if len > 0 {
                        frame.inline_regs[0].write(args.receiver);
                        written = 1;
                    }
                    for (i, &src_reg) in indices.iter().enumerate() {
                        let Some(&val) = values.get(src_reg as usize) else {
                            return Err(format!("undefined register %{src_reg}"));
                        };
                        let dst_idx = i + 1;
                        if dst_idx < len {
                            frame.inline_regs[dst_idx].write(val);
                            written = dst_idx + 1;
                        }
                    }
                    written
                }
            };
            for slot in &mut frame.inline_regs[filled..len] {
                slot.write(AbiValue::NULL);
            }
            frame.inline_len = len;
        } else {
            let mut vec = acquire_regs_vec(len);
            match args.kind {
                AbiCallArgsKind::Values => {
                    let n = values.len().min(len);
                    vec.extend_from_slice(&values[..n]);
                }
                AbiCallArgsKind::Registers => {
                    for (dst_idx, &src_reg) in indices.iter().enumerate() {
                        let Some(&val) = values.get(src_reg as usize) else {
                            recycle_regs_vec(vec);
                            return Err(format!("undefined register %{src_reg}"));
                        };
                        if dst_idx < len {
                            vec.push(val);
                        }
                    }
                }
                AbiCallArgsKind::Receiver => {
                    if len > 0 {
                        vec.push(args.receiver);
                    }
                    for (i, &src_reg) in indices.iter().enumerate() {
                        let Some(&val) = values.get(src_reg as usize) else {
                            recycle_regs_vec(vec);
                            return Err(format!("undefined register %{src_reg}"));
                        };
                        if i + 1 < len {
                            vec.push(val);
                        }
                    }
                }
            }
            vec.resize(len, AbiValue::NULL);
            frame.heap_regs = vec;
        }
        frame.sync_native_regs();
        Ok(run(&mut frame))
    }

    #[inline(always)]
    pub(crate) fn take_ret(&self) -> Option<AbiValue> {
        if self.native.has_ret != 0 {
            Some(self.native.ret)
        } else {
            None
        }
    }
}

impl Drop for JitFrame {
    #[inline(always)]
    fn drop(&mut self) {
        if self.heap_regs.capacity() > 0 {
            let v = core::mem::take(&mut self.heap_regs);
            recycle_regs_vec(v);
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
    /// Verified single-append fast path (`List<T>.Add`-like), evaluated directly
    /// inside `call_compiled` without frame creation or Core FFI.
    pub guarded_append: Option<std::sync::Arc<z42_abi::append::GuardedAppend>>,
    /// Verified bounds-checked indexer fast path (`List<T>.get_Item`-like), evaluated
    /// directly inside `call_compiled` and published to inline `JitAppendIc` sites.
    pub guarded_index_get: Option<std::sync::Arc<z42_abi::index_get::GuardedIndexGet>>,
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
            guarded_append: None,
            guarded_index_get: None,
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

/// The single native activation sequence:
/// `FrameService::push_frame` → invoke compiled machine code → `FrameService::pop_frame`.
/// `frame` must already be pinned at its execution address (`sync_native_regs` called).
#[inline]
pub(crate) unsafe fn enter_compiled(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    code: *const u8,
    func: FuncHandle,
    frame: &mut JitFrame,
) -> NativeOutcome {
    let jit_fn: JitFn = unsafe { core::mem::transmute(code) };
    let _ = unsafe { (rt.services.frame.push_frame)(ctx, func, &frame.native.regs) };
    let r = unsafe { jit_fn(&mut frame.native, ctx) };
    unsafe { (rt.services.frame.pop_frame)(ctx) };
    if r == 0 {
        NativeOutcome::Returned(frame.take_ret())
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
    frame: &mut JitFrame,
    site_idx: i32,
) -> NativeOutcome {
    let resume_fn: JitResumeFn = unsafe { core::mem::transmute(entry.ptr) };
    let _ = unsafe { (rt.services.frame.push_frame)(ctx, entry.func, &frame.native.regs) };
    let r = unsafe { resume_fn(&mut frame.native, ctx, site_idx) };
    unsafe { (rt.services.frame.pop_frame)(ctx) };
    if r == 0 {
        NativeOutcome::Returned(frame.take_ret())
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
    frame: &mut JitFrame,
) -> NativeOutcome {
    unsafe { enter_compiled(rt, ctx, entry.ptr, entry.func, frame) }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
