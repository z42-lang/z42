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

pub(crate) use z42_rs::engine::reg_slab::RegSlabAccess;
use z42_rs::engine::reg_slab::RegSlabLease;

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

/// Native activation-frame constructor namespace.
///
/// Small-to-medium frames (`<= INLINE_JIT_REG_CAP` registers) construct a zero-`Drop` stack-local
/// [`NativeFrame`] with zero slab-cursor traffic, zero `Vec` fields, and zero unwind landing pad.
/// Wider frames (`> INLINE_JIT_REG_CAP` registers) lazily query the thread's Core-owned contiguous
/// `RegSlab` (`VmLayout::vm_reg_slab_offset`) and release it via [`RegSlabLease`].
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
        let (regs, _guard) = RegSlabLease::acquire(slab, len);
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
        let (regs, _guard) = RegSlabLease::acquire(slab, len);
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

// ── FnEntry & FnCodeSlot ────────────────────────────────────────────────────

/// Shared atomic code-pointer cell and live direct-call IC patch list for a compiled [`FnEntry`].
pub(crate) struct FnCodeSlot {
    ptr: core::sync::atomic::AtomicPtr<u8>,
    tier: core::sync::atomic::AtomicU8,
    ic_patch: std::sync::Mutex<(u8, Vec<usize>, Option<crate::baseline::Tier0CodeHandle>)>,
}

impl FnCodeSlot {
    pub(crate) fn new(ptr: *const u8, initial_tier: u8) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            ptr: core::sync::atomic::AtomicPtr::new(ptr.cast_mut()),
            tier: core::sync::atomic::AtomicU8::new(initial_tier),
            ic_patch: std::sync::Mutex::new((initial_tier, Vec::new(), None)),
        })
    }

    pub(crate) fn new_tier0(
        ptr: *const u8,
        handle: crate::baseline::Tier0CodeHandle,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            ptr: core::sync::atomic::AtomicPtr::new(ptr.cast_mut()),
            tier: core::sync::atomic::AtomicU8::new(0),
            ic_patch: std::sync::Mutex::new((0, Vec::new(), Some(handle))),
        })
    }

    /// Take the owned [`Tier0CodeHandle`] (used if a concurrent `OnceLock::set` race drops a
    /// duplicate entry so its Tier 0 slab refcount is immediately returned to `Tier0CodePool`).
    pub(crate) fn take_tier0_handle(&self) -> Option<crate::baseline::Tier0CodeHandle> {
        let mut guard = match self.ic_patch.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        guard.2.take()
    }

    #[inline(always)]
    pub(crate) fn code_ptr(&self) -> *const u8 {
        self.ptr.load(core::sync::atomic::Ordering::Acquire)
    }

    #[inline(always)]
    pub(crate) fn tier(&self) -> u8 {
        self.tier.load(core::sync::atomic::Ordering::Acquire)
    }

    /// Publish `self`'s current code pointer into an inline IC slot (`JitDirectCallIc` /
    /// `JitVCallDirectIc`) and register `target` for live atomic patching if below Tier 2.
    ///
    /// Tier 0 pointers are intentionally not published into direct-call ICs so that every
    /// Tier 0 invocation passes through `call_entry` under `Tier0ExecGuard`, allowing safe
    /// slab reclamation as soon as Tier 2 replaces Tier 0. The IC slot is still registered
    /// so `upgrade_tier2` patches it immediately when Tier 2 finishes.
    pub(crate) fn bind_ic_code_ptr(&self, target: &core::sync::atomic::AtomicPtr<u8>) {
        use core::sync::atomic::Ordering;
        if self.tier() >= 2 {
            target.store(self.code_ptr().cast_mut(), Ordering::Release);
            return;
        }
        let mut guard = match self.ic_patch.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.0 >= 1 {
            let cur = self.ptr.load(Ordering::Relaxed);
            target.store(cur, Ordering::Release);
        }
        if guard.0 < 2 {
            let addr = core::ptr::from_ref(target) as usize;
            if !guard.1.contains(&addr) {
                guard.1.push(addr);
            }
        }
    }

    /// Atomically replace Tier 0 / Tier 1 code with Tier 2 `opt_level = "speed"` code, patch
    /// all registered inline direct-call IC slots, and return any retired [`Tier0CodeHandle`]
    /// so the caller can release it back to [`crate::baseline::Tier0CodePool`].
    pub(crate) unsafe fn upgrade_tier2(
        &self,
        new_ptr: *const u8,
    ) -> Option<crate::baseline::Tier0CodeHandle> {
        use core::sync::atomic::{AtomicPtr, Ordering};
        let mut guard = match self.ic_patch.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let patched = new_ptr.cast_mut();
        self.ptr.store(patched, Ordering::Release);
        self.tier.store(2, Ordering::Release);
        guard.0 = 2;
        for addr in guard.1.drain(..) {
            let slot = unsafe { &*(addr as *const AtomicPtr<u8>) };
            slot.store(patched, Ordering::Release);
        }
        guard.1 = Vec::new();
        guard.2.take()
    }
}

/// One compiled native function entry owned by [`JitRuntime`].
#[derive(Clone)]
pub(crate) struct FnEntry {
    pub code: std::sync::Arc<FnCodeSlot>,
    pub fn_id: u32,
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
    /// True if the function body directly invokes `__async_suspend`, `__await_task`, or `__sync_await`.
    pub has_async_builtin: bool,
    pub call_init_ready_ptr: *const AtomicU32,
    pub barrier_epoch_ptr: *const AtomicU32,
}

unsafe impl Send for FnEntry {}
unsafe impl Sync for FnEntry {}

impl FnEntry {
    pub(crate) fn rejected() -> Self {
        Self {
            code: FnCodeSlot::new(core::ptr::null(), 0),
            fn_id: u32::MAX,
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
            has_async_builtin: false,
            call_init_ready_ptr: core::ptr::null(),
            barrier_epoch_ptr: core::ptr::null(),
        }
    }

    #[inline(always)]
    pub(crate) fn code_ptr(&self) -> *const u8 {
        self.code.code_ptr()
    }

    #[inline(always)]
    pub(crate) fn tier(&self) -> u8 {
        self.code.tier()
    }

    #[inline]
    pub(crate) fn is_rejected(&self) -> bool {
        self.code_ptr().is_null()
    }
}

/// Fast-path metadata extracted once from lowered IR for both Tier 0 and Tier 1 entries.
pub(crate) struct IrFuncMeta {
    pub(crate) core_vcall: bool,
    pub(crate) has_async_builtin: bool,
    pub(crate) scalar_leaf: Option<ScalarIntLeaf>,
    pub(crate) field_expr: Option<z42_rs::engine::scalar::VCallFieldExpr>,
    pub(crate) guarded_append: Option<std::sync::Arc<z42_rs::engine::append::GuardedAppend>>,
    pub(crate) guarded_index_get:
        Option<std::sync::Arc<z42_rs::engine::index_get::GuardedIndexGet>>,
    pub(crate) guarded_field_get:
        Option<std::sync::Arc<z42_rs::engine::guarded_field::GuardedFieldGet>>,
    pub(crate) guarded_key_get: Option<std::sync::Arc<z42_rs::engine::guarded_key::GuardedKeyGet>>,
}

impl IrFuncMeta {
    pub(crate) fn extract(ir: &z42_rs::engine::ir::IrFunction, osr_entry: Option<usize>) -> Self {
        let core_vcall = ir.method_flags & z42_rs::engine::ir::IR_METHOD_FLAG_VCALL_FORWARD != 0;
        let has_async_builtin = super::ref_args::ir_has_async_builtin(ir);
        let scalar_leaf = if osr_entry.is_none() {
            ScalarIntLeaf::from_vcall_ir(ir)
        } else {
            None
        };
        let field_expr = if osr_entry.is_none() && scalar_leaf.is_none() {
            z42_rs::engine::scalar::VCallFieldExpr::from_vcall_ir(ir)
        } else {
            None
        };
        let max_regs = ir.max_reg.saturating_add(1);
        let guarded_append = osr_entry
            .is_none()
            .then(|| z42_rs::engine::append::GuardedAppend::from_ir(ir, max_regs))
            .flatten()
            .map(std::sync::Arc::new);
        let guarded_index_get = osr_entry
            .is_none()
            .then(|| z42_rs::engine::index_get::GuardedIndexGet::from_ir(ir, max_regs))
            .flatten()
            .map(std::sync::Arc::new);
        let guarded_field_get = osr_entry
            .is_none()
            .then(|| z42_rs::engine::guarded_field::GuardedFieldGet::from_ir(ir, max_regs))
            .flatten()
            .map(std::sync::Arc::new);
        let guarded_key_get = osr_entry
            .is_none()
            .then(|| z42_rs::engine::guarded_key::GuardedKeyGet::from_ir(ir, max_regs))
            .flatten()
            .map(std::sync::Arc::new);
        Self {
            core_vcall,
            has_async_builtin,
            scalar_leaf,
            field_expr,
            guarded_append,
            guarded_index_get,
            guarded_field_get,
            guarded_key_get,
        }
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

/// Cold promotion of a returned `Value::Ref` straddling callee frame pop so the handle
/// survives `TransientArena` truncation and forwards `ref` params back to caller storage.
#[cold]
#[inline(never)]
pub(crate) unsafe fn promote_return_ref_straddling_pop(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    frame: *const NativeFrame,
    ret_val: AbiValue,
    pop: impl FnOnce(),
) -> Result<AbiValue, ()> {
    let idx = ret_val.payload as u32;
    let mut ref_fid = (ret_val.payload >> 32) as u32;
    let st = unsafe {
        super::ref_args::with_active_ref_writebacks(frame, |wbs| {
            let mut req = z42_rs::engine::services::AbiRefOpReq::new(
                z42_rs::engine::services::RefOpKind::StageReturn,
                &mut ref_fid,
            );
            req.slot_or_idx = idx;
            req.name = z42_abi::types::AbiStr {
                ptr: wbs.as_ptr().cast::<u8>(),
                len: wbs.len(),
            };
            (rt.services.structs.ref_op)(ctx, rt.module, &req, core::ptr::null_mut())
        })
    };
    pop();
    if st != z42_abi::component::ComponentStatus::OK {
        return Err(());
    }
    let mut promoted = AbiValue::NULL;
    let finish_req = z42_rs::engine::services::AbiRefOpReq::new(
        z42_rs::engine::services::RefOpKind::FinishReturn,
        core::ptr::null_mut(),
    );
    let st2 = unsafe { (rt.services.structs.ref_op)(ctx, rt.module, &finish_req, &mut promoted) };
    if st2 != z42_abi::component::ComponentStatus::OK {
        return Err(());
    }
    Ok(promoted)
}

/// The single native activation sequence:
/// inline `FrameStack` push → invoke compiled machine code → inline `FrameStack` pop.
/// `frame.regs` must already point at live contiguous register storage.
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
    if r == 0 && frame.has_ret != 0 && frame.ret.tag == z42_abi::types::value_tag::REF {
        let ret_val = frame.ret;
        return match unsafe {
            promote_return_ref_straddling_pop(rt, ctx, frame as *const NativeFrame, ret_val, || {
                inline_pop_frame(rt, ctx);
            })
        } {
            Ok(promoted) => NativeOutcome::Returned(Some(promoted)),
            Err(()) => NativeOutcome::InternalError,
        };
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
    let tier = entry.tier();
    if tier < 2 && entry.fn_id != u32::MAX {
        rt.note_tier2_hotness(ctx, entry.fn_id as usize, 1);
    }
    let _t0_guard = (tier == 0).then(|| rt.enter_tier0_exec());
    let n = entry.param_count.min(frame.regs.len);
    if !frame.regs.ptr.is_null() {
        for i in 0..n {
            if (unsafe { *frame.regs.ptr.add(i) }).tag == z42_abi::types::value_tag::REF {
                return unsafe { super::ref_args::call_entry_with_refs(rt, ctx, entry, frame) };
            }
        }
    }
    unsafe { enter_compiled(rt, ctx, entry.code_ptr(), entry.func, frame, true) }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
