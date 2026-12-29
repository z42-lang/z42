//! Interpreter activation frame backed by the per-thread contiguous `RegSlab`, and RAII GC-root guard.

use core::ffi::c_void;

use z42_abi::types::{
    AbiCallArgs, AbiCallArgsKind, AbiOpaqueSpan, AbiValue, FuncHandle, ThreadHandle,
};
use z42_rs::engine::layout::NativeFrame;
pub(crate) use z42_rs::engine::reg_slab::RegSlabAccess;
use z42_rs::engine::reg_slab::RegSlabLease;
use z42_rs::engine::services::{AbiRegBuffer, FrameService};

/// Closure-pinned stack register capacity for small interpreter calls (matches `z42-jit`'s
/// `INLINE_JIT_REG_CAP`). Kept on the caller stack inside `with_regs_checked_fast` /
/// `with_call_args` rather than embedded in `InterpFrame`, so `InterpFrame` stays <= 160 B,
/// never self-borrows across moves, and still gives leaf calls zero-slab `alloca` `noalias` speed.
#[cfg(any(not(debug_assertions), test))]
pub(crate) const INLINE_INTERP_REG_CAP: usize = 24;
#[cfg(all(debug_assertions, not(test)))]
pub(crate) const INLINE_INTERP_REG_CAP: usize = 0;

/// Sentinel for [`InterpFrame::osr_threshold`] meaning not yet queried from Core.
pub(crate) const OSR_THRESHOLD_UNSET: u32 = u32::MAX;

/// One interpreter activation frame.
///
/// Small closure-scoped calls (`<= INLINE_INTERP_REG_CAP` slots) borrow a stack-pinned buffer in
/// the enclosing call helper (`RegSlabLease::unowned()`); wider or standalone frames lease
/// directly from the running thread's contiguous Core `RegSlab` via [`RegSlabLease`]. Because
/// register storage never points inside `Self`, `InterpFrame` avoids ~392 B of fixed struct bloat
/// and never requires post-move pointer re-pinning.
pub(crate) struct InterpFrame {
    pub(crate) native: NativeFrame,
    /// Bindings for `ref`/`out` parameter exit copy-out.
    pub(crate) ref_writebacks: Vec<z42_abi::types::AbiRefWriteback>,
    pub(crate) back_edge_count: u32,
    /// Cached per-frame OSR back-edge threshold (`u32::MAX` = unset, `0` = disabled/exhausted).
    pub(crate) osr_threshold: u32,
    /// Optional caller-inherited packed safepoint countdown (`(rem as u64) | ((init as u64) << 32)`).
    /// Non-zero skips per-call atomic `load_safepoint_batch` / `flush_safepoint_batch` on nested calls.
    pub(crate) inherited_sp: u64,
    lease: RegSlabLease,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<InterpFrame>() <= 160);

impl InterpFrame {
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn uses_slab(&self) -> bool {
        self.lease.uses_slab()
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn uses_inline(&self) -> bool {
        INLINE_INTERP_REG_CAP > 0 && !self.lease.uses_slab() && !self.lease.is_heap_backed()
    }

    #[inline(always)]
    pub(crate) fn from_raw_regs_unowned(ptr: *mut AbiValue, len: usize) -> Self {
        Self {
            native: NativeFrame {
                regs: AbiRegBuffer { ptr, len, cap: len },
                ret: AbiValue::NULL,
                has_ret: 0,
                _pad: [0; 3],
                frame_id: 0,
                method_type_args: AbiOpaqueSpan::EMPTY,
            },
            ref_writebacks: Vec::new(),
            back_edge_count: 0,
            osr_threshold: 0,
            inherited_sp: 0,
            lease: RegSlabLease::unowned(),
        }
    }

    #[inline(always)]
    fn from_pinned_stack(ptr: *mut AbiValue, len: usize, mta: AbiOpaqueSpan) -> Self {
        Self {
            native: NativeFrame {
                regs: AbiRegBuffer { ptr, len, cap: len },
                ret: AbiValue::NULL,
                has_ret: 0,
                _pad: [0; 3],
                frame_id: 0,
                method_type_args: mta,
            },
            ref_writebacks: Vec::new(),
            back_edge_count: 0,
            osr_threshold: OSR_THRESHOLD_UNSET,
            inherited_sp: 0,
            lease: RegSlabLease::unowned(),
        }
    }

    #[inline(always)]
    unsafe fn new_leased_fast(
        slab_ptr: *mut AbiRegBuffer,
        need: usize,
        frame_id: u32,
        mta: AbiOpaqueSpan,
        slow: impl FnOnce() -> Option<RegSlabAccess>,
    ) -> Self {
        let (regs, lease) = unsafe { RegSlabLease::acquire_fast(slab_ptr, need, slow) };
        Self {
            native: NativeFrame {
                regs,
                ret: AbiValue::NULL,
                has_ret: 0,
                _pad: [0; 3],
                frame_id,
                method_type_args: mta,
            },
            ref_writebacks: Vec::new(),
            back_edge_count: 0,
            osr_threshold: OSR_THRESHOLD_UNSET,
            inherited_sp: 0,
            lease,
        }
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn from_values(
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        args: &[AbiValue],
        max_reg: u32,
        mta: AbiOpaqueSpan,
    ) -> Self {
        Self::from_restored(slab_fn, args, max_reg, 0, mta)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn from_restored(
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        restored: &[AbiValue],
        max_reg: u32,
        frame_id: u32,
        mta: AbiOpaqueSpan,
    ) -> Self {
        unsafe {
            Self::from_restored_fast(
                core::ptr::null_mut(),
                slab_fn,
                restored,
                max_reg,
                frame_id,
                mta,
            )
        }
    }

    #[inline(always)]
    pub(crate) unsafe fn from_restored_fast(
        slab_ptr: *mut AbiRegBuffer,
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        restored: &[AbiValue],
        max_reg: u32,
        frame_id: u32,
        mta: AbiOpaqueSpan,
    ) -> Self {
        let need = restored.len().max(max_reg as usize);
        let frame = unsafe { Self::new_leased_fast(slab_ptr, need, frame_id, mta, slab_fn) };
        if need > 0 {
            let dst = frame.native.regs.ptr;
            unsafe {
                if !restored.is_empty() {
                    core::ptr::copy_nonoverlapping(restored.as_ptr(), dst, restored.len());
                }
                if !frame.lease.is_heap_backed() && restored.len() < need {
                    fill_null_slots(dst.add(restored.len()), need - restored.len());
                }
            }
        }
        frame
    }

    /// Construct the frame from caller registers and run `run`. Invalid register indices
    /// skip `run` and automatically unwind any leased slab slots via `Drop`.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn with_regs<T>(
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        receiver: Option<AbiValue>,
        caller_regs: &[AbiValue],
        indices: &[u32],
        max_reg: u32,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, String> {
        Self::with_regs_checked(slab_fn, receiver, caller_regs, indices, max_reg, mta, |f, _| {
            run(f)
        })
    }

    #[inline(always)]
    pub(crate) unsafe fn with_regs_fast<T>(
        slab_ptr: *mut AbiRegBuffer,
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        receiver: Option<AbiValue>,
        caller_regs: &[AbiValue],
        indices: &[u32],
        max_reg: u32,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, String> {
        unsafe {
            Self::with_regs_checked_fast(
                slab_ptr,
                slab_fn,
                receiver,
                caller_regs,
                indices,
                max_reg,
                mta,
                |f, _| run(f),
            )
        }
    }

    /// Like [`Self::with_regs`], and passes `has_ref_arg` (`true` iff any copied argument has
    /// `value_tag::REF`) so callers can skip scanning parameters for `ref`/`out` copy-in.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn with_regs_checked<T>(
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        receiver: Option<AbiValue>,
        caller_regs: &[AbiValue],
        indices: &[u32],
        max_reg: u32,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut Self, bool) -> T,
    ) -> Result<T, String> {
        unsafe {
            Self::with_regs_checked_fast(
                core::ptr::null_mut(),
                slab_fn,
                receiver,
                caller_regs,
                indices,
                max_reg,
                mta,
                run,
            )
        }
    }

    /// Fast frame setup: small frames (`<= INLINE_INTERP_REG_CAP`) use a closure-pinned stack
    /// buffer with zero `RegSlab` traffic and `alloca` `noalias`; wider frames lease from
    /// `RegSlabLease::acquire_fast`.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) unsafe fn with_regs_checked_fast<T>(
        slab_ptr: *mut AbiRegBuffer,
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        receiver: Option<AbiValue>,
        caller_regs: &[AbiValue],
        indices: &[u32],
        max_reg: u32,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut Self, bool) -> T,
    ) -> Result<T, String> {
        let offset = usize::from(receiver.is_some());
        let arg_count = indices.len() + offset;
        let need = arg_count.max(max_reg as usize);
        if INLINE_INTERP_REG_CAP > 0 && need <= INLINE_INTERP_REG_CAP {
            let mut stack_regs =
                [const { core::mem::MaybeUninit::<AbiValue>::uninit() }; INLINE_INTERP_REG_CAP];
            let dst = stack_regs.as_mut_ptr().cast::<AbiValue>();
            let mut has_ref = false;
            if need > 0 {
                if let Some(value) = receiver {
                    has_ref |= value.tag == z42_abi::types::value_tag::REF;
                    unsafe { dst.write(value) };
                }
                let clen = caller_regs.len();
                match indices {
                    [] => {}
                    &[i0] if (i0 as usize) < clen => {
                        let v0 = unsafe { *caller_regs.get_unchecked(i0 as usize) };
                        has_ref |= v0.tag == z42_abi::types::value_tag::REF;
                        unsafe { dst.add(offset).write(v0) };
                    }
                    &[i0, i1] if (i0 as usize) < clen && (i1 as usize) < clen => {
                        let v0 = unsafe { *caller_regs.get_unchecked(i0 as usize) };
                        let v1 = unsafe { *caller_regs.get_unchecked(i1 as usize) };
                        has_ref |= (v0.tag == z42_abi::types::value_tag::REF)
                            | (v1.tag == z42_abi::types::value_tag::REF);
                        unsafe {
                            dst.add(offset).write(v0);
                            dst.add(offset + 1).write(v1);
                        }
                    }
                    &[i0, i1, i2]
                        if (i0 as usize) < clen
                            && (i1 as usize) < clen
                            && (i2 as usize) < clen =>
                    {
                        let v0 = unsafe { *caller_regs.get_unchecked(i0 as usize) };
                        let v1 = unsafe { *caller_regs.get_unchecked(i1 as usize) };
                        let v2 = unsafe { *caller_regs.get_unchecked(i2 as usize) };
                        has_ref |= (v0.tag == z42_abi::types::value_tag::REF)
                            | (v1.tag == z42_abi::types::value_tag::REF)
                            | (v2.tag == z42_abi::types::value_tag::REF);
                        unsafe {
                            dst.add(offset).write(v0);
                            dst.add(offset + 1).write(v1);
                            dst.add(offset + 2).write(v2);
                        }
                    }
                    _ => {
                        for (i, &idx) in indices.iter().enumerate() {
                            let Some(&val) = caller_regs.get(idx as usize) else {
                                return Err(undefined_reg(idx));
                            };
                            has_ref |= val.tag == z42_abi::types::value_tag::REF;
                            unsafe { dst.add(i + offset).write(val) };
                        }
                    }
                }
                for i in arg_count..need {
                    unsafe { dst.add(i).write(AbiValue::NULL) };
                }
            }
            let ptr = if need == 0 { core::ptr::null_mut() } else { dst };
            let mut frame = Self::from_pinned_stack(ptr, need, mta);
            return Ok(run(&mut frame, has_ref));
        }
        unsafe {
            Self::with_regs_checked_slab(
                slab_ptr,
                slab_fn,
                receiver,
                caller_regs,
                indices,
                need,
                offset,
                arg_count,
                mta,
                run,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    unsafe fn with_regs_checked_slab<T>(
        slab_ptr: *mut AbiRegBuffer,
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        receiver: Option<AbiValue>,
        caller_regs: &[AbiValue],
        indices: &[u32],
        need: usize,
        offset: usize,
        arg_count: usize,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut Self, bool) -> T,
    ) -> Result<T, String> {
        let mut has_ref = receiver.is_some_and(|v| v.tag == z42_abi::types::value_tag::REF);
        let clen = caller_regs.len();
        for &idx in indices {
            if (idx as usize) >= clen {
                return Err(undefined_reg(idx));
            }
        }
        let mut frame = unsafe { Self::new_leased_fast(slab_ptr, need, 0, mta, slab_fn) };
        if need > 0 {
            let dst = frame.native.regs.ptr;
            if let Some(value) = receiver {
                unsafe { dst.write(value) };
            }
            for (i, &idx) in indices.iter().enumerate() {
                let val = unsafe { *caller_regs.get_unchecked(idx as usize) };
                has_ref |= val.tag == z42_abi::types::value_tag::REF;
                unsafe { dst.add(i + offset).write(val) };
            }
            if !frame.lease.is_heap_backed() && arg_count < need {
                unsafe { fill_null_slots(dst.add(arg_count), need - arg_count) };
            }
        }
        Ok(run(&mut frame, has_ref))
    }

    pub(crate) unsafe fn with_call_args<T>(
        slab_ptr: *mut AbiRegBuffer,
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        args: *const AbiCallArgs,
        max_reg: u32,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, String> {
        if args.is_null() {
            return unsafe {
                Self::with_values_fast(slab_ptr, slab_fn, &[], max_reg, mta, run)
            };
        }
        let a = unsafe { &*args };
        let values = if a.values_ptr.is_null() || a.values_len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(a.values_ptr, a.values_len) }
        };
        let indices = if a.indices_ptr.is_null() || a.indices_len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(a.indices_ptr, a.indices_len) }
        };
        match a.kind {
            AbiCallArgsKind::Values => unsafe {
                Self::with_values_fast(slab_ptr, slab_fn, values, max_reg, mta, run)
            },
            AbiCallArgsKind::Registers => unsafe {
                Self::with_regs_fast(slab_ptr, slab_fn, None, values, indices, max_reg, mta, run)
            },
            AbiCallArgsKind::Receiver => unsafe {
                Self::with_regs_fast(
                    slab_ptr,
                    slab_fn,
                    Some(a.receiver),
                    values,
                    indices,
                    max_reg,
                    mta,
                    run,
                )
            },
        }
    }

    #[inline(always)]
    unsafe fn with_values_fast<T>(
        slab_ptr: *mut AbiRegBuffer,
        slab_fn: impl FnOnce() -> Option<RegSlabAccess>,
        values: &[AbiValue],
        max_reg: u32,
        mta: AbiOpaqueSpan,
        run: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, String> {
        let need = values.len().max(max_reg as usize);
        if INLINE_INTERP_REG_CAP > 0 && need <= INLINE_INTERP_REG_CAP {
            let mut stack_regs =
                [const { core::mem::MaybeUninit::<AbiValue>::uninit() }; INLINE_INTERP_REG_CAP];
            let dst = stack_regs.as_mut_ptr().cast::<AbiValue>();
            if need > 0 {
                if !values.is_empty() {
                    unsafe { core::ptr::copy_nonoverlapping(values.as_ptr(), dst, values.len()) };
                }
                for i in values.len()..need {
                    unsafe { dst.add(i).write(AbiValue::NULL) };
                }
            }
            let ptr = if need == 0 { core::ptr::null_mut() } else { dst };
            let mut frame = Self::from_pinned_stack(ptr, need, mta);
            return Ok(run(&mut frame));
        }
        let mut frame =
            unsafe { Self::from_restored_fast(slab_ptr, slab_fn, values, max_reg, 0, mta) };
        Ok(run(&mut frame))
    }

    #[inline(always)]
    pub(crate) fn regs(&self) -> &[AbiValue] {
        let len = self.native.regs.len;
        if len == 0 {
            return &[];
        }
        debug_assert!(!self.native.regs.ptr.is_null());
        unsafe { core::slice::from_raw_parts(self.native.regs.ptr, len) }
    }

    #[inline(always)]
    pub(crate) fn recv0_ptr(&self) -> *const AbiValue {
        if self.native.regs.len == 0 {
            core::ptr::null()
        } else {
            self.native.regs.ptr
        }
    }

    #[inline(always)]
    pub(crate) fn get(&self, reg: u32) -> Result<AbiValue, String> {
        let idx = reg as usize;
        if idx < self.native.regs.len {
            debug_assert!(!self.native.regs.ptr.is_null());
            Ok(unsafe { *self.native.regs.ptr.add(idx) })
        } else {
            Err(undefined_reg(reg))
        }
    }

    #[inline(always)]
    pub(crate) fn set(&mut self, reg: u32, val: AbiValue) {
        let idx = reg as usize;
        if idx < self.native.regs.len {
            debug_assert!(!self.native.regs.ptr.is_null());
            unsafe { *self.native.regs.ptr.add(idx) = val };
        } else {
            self.set_grow(idx, val);
        }
    }

    /// Ensure `reg` is in bounds before invoking a direct-bound `*_frame` Core service.
    #[inline(always)]
    pub(crate) fn ensure_reg(&mut self, reg: u32) {
        let idx = reg as usize;
        if idx >= self.native.regs.len {
            self.grow_to(idx + 1);
        }
    }

    #[cold]
    #[inline(never)]
    fn set_grow(&mut self, idx: usize, val: AbiValue) {
        self.grow_to(idx + 1);
        unsafe { *self.native.regs.ptr.add(idx) = val };
    }

    #[cold]
    #[inline(never)]
    fn grow_to(&mut self, new_len: usize) {
        self.lease.grow_to(&mut self.native.regs, new_len);
    }
}

#[inline(always)]
unsafe fn fill_null_slots(mut ptr: *mut AbiValue, mut count: usize) {
    while count >= 4 {
        unsafe {
            ptr.write(AbiValue::NULL);
            ptr.add(1).write(AbiValue::NULL);
            ptr.add(2).write(AbiValue::NULL);
            ptr.add(3).write(AbiValue::NULL);
            ptr = ptr.add(4);
        }
        count -= 4;
    }
    if count >= 2 {
        unsafe {
            ptr.write(AbiValue::NULL);
            ptr.add(1).write(AbiValue::NULL);
            ptr = ptr.add(2);
        }
        count -= 2;
    }
    if count == 1 {
        unsafe { ptr.write(AbiValue::NULL) };
    }
}

#[cold]
#[inline(never)]
fn undefined_reg(reg: u32) -> String {
    format!("undefined register %{reg}")
}

/// Sentinel matching Core's `frames::PC_UNSET`: top frame has no active call site PC.
pub(crate) const PC_UNSET: u32 = u32::MAX;

/// Stamp the running thread's top `VmFrame::pc` inline via `AbiFrameStack` (0 FFI calls).
#[inline(always)]
pub(crate) unsafe fn inline_set_top_pc(
    services: &crate::runtime::ServiceBundle,
    thread: ThreadHandle,
    pc: u32,
) {
    let fs = unsafe { services.frame_stack_ptr(thread) };
    if !fs.is_null() {
        let len = unsafe { (*fs).len };
        if len > 0 {
            unsafe { (*(*fs).ptr.add(len - 1)).pc = pc };
            return;
        }
    }
    unsafe { (services.frame.set_top_frame_pc)(thread, pc) };
}

/// RAII guard that stamps the running thread's top `VmFrame::pc` for the duration of a
/// call/barrier and resets it to [`PC_UNSET`] on every exit path.
pub(crate) struct TopPcGuard<'a> {
    services: &'a crate::runtime::ServiceBundle,
    thread: ThreadHandle,
}

impl<'a> TopPcGuard<'a> {
    #[inline(always)]
    pub(crate) unsafe fn new(
        services: &'a crate::runtime::ServiceBundle,
        thread: ThreadHandle,
        pc: u32,
    ) -> Self {
        unsafe { inline_set_top_pc(services, thread, pc) };
        Self { services, thread }
    }
}

impl Drop for TopPcGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        unsafe { inline_set_top_pc(self.services, self.thread, PC_UNSET) };
    }
}

pub(crate) struct FrameGuard {
    pop_frame: unsafe extern "C" fn(ThreadHandle),
    debugger_leave: unsafe extern "C" fn(ThreadHandle, usize),
    frame_stack: *mut z42_rs::engine::services::AbiFrameStack,
    thread: ThreadHandle,
    dbg_depth: usize,
    pub(crate) dbg_active: bool,
    stamped_caller_pc: bool,
}

impl FrameGuard {
    /// Stamp optional `caller_pc` (`u32::MAX` to skip), push `frame` onto Core's call stack,
    /// run the native stack-overflow check, and probe debugger state in a single C ABI call.
    ///
    /// # Safety
    /// `frame` must remain pinned at its current stack address until the returned
    /// `FrameGuard` drops.
    #[inline(always)]
    pub(crate) unsafe fn enter(
        frame_svc: &FrameService,
        frame_stack: *mut z42_rs::engine::services::AbiFrameStack,
        thread: ThreadHandle,
        func: FuncHandle,
        frame: &mut InterpFrame,
        caller_pc: u32,
    ) -> Result<Self, ()> {
        let regs_buf_ptr = (&frame.native.regs) as *const AbiRegBuffer;
        let mut dbg_depth: usize = 0;
        let rc = unsafe {
            (frame_svc.enter_interp_frame)(thread, func, regs_buf_ptr, caller_pc, &mut dbg_depth)
        };
        if rc == 3 {
            return Err(());
        }
        let guard = Self {
            pop_frame: frame_svc.pop_frame,
            debugger_leave: frame_svc.debugger_leave,
            frame_stack,
            thread,
            dbg_depth,
            dbg_active: rc == 1,
            stamped_caller_pc: caller_pc != PC_UNSET,
        };
        if rc == 2 {
            // Frame was pushed before stack-guard failed; dropping `guard` pops it.
            return Err(());
        }
        Ok(guard)
    }

    /// Zero-FFI nested frame push for pure bytecode execution (`Program::execute`, where
    /// debugger hooks are guaranteed inactive). Checks `sp >= stack_limit`, stamps
    /// `caller_pc`, and pushes directly onto `AbiFrameStack` when `0 < len < cap`; falls
    /// back to `enter_interp_frame` on bottom frames, capacity growth, or stack overflow.
    #[inline(always)]
    pub(crate) unsafe fn enter_nested(
        services: &crate::runtime::ServiceBundle,
        thread: ThreadHandle,
        func: FuncHandle,
        frame: &mut InterpFrame,
        caller_pc: u32,
    ) -> Result<Self, ()> {
        let frame_stack = unsafe { services.frame_stack_ptr(thread) };
        unsafe {
            Self::enter_nested_raw(
                services.frame.enter_interp_frame,
                services.frame.pop_frame,
                services.frame.debugger_leave,
                frame_stack,
                services.layout.vm_stack_limit_offset,
                thread,
                func,
                frame,
                caller_pc,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) unsafe fn enter_nested_raw(
        enter_interp_frame: unsafe extern "C" fn(
            ThreadHandle,
            FuncHandle,
            *const AbiRegBuffer,
            u32,
            *mut usize,
        ) -> u8,
        pop_frame: unsafe extern "C" fn(ThreadHandle),
        debugger_leave: unsafe extern "C" fn(ThreadHandle, usize),
        frame_stack: *mut z42_rs::engine::services::AbiFrameStack,
        limit_off: i32,
        thread: ThreadHandle,
        func: FuncHandle,
        frame: &mut InterpFrame,
        caller_pc: u32,
    ) -> Result<Self, ()> {
        if !frame_stack.is_null() && limit_off >= 0 {
            let probe = 0u8;
            let sp = core::hint::black_box(&probe) as *const u8 as usize;
            let limit =
                unsafe { *thread.cast::<u8>().offset(limit_off as isize).cast::<usize>() };
            let h = unsafe { &mut *frame_stack };
            let len = h.len;
            if sp >= limit && len > 0 && len < h.cap {
                let regs_buf_ptr = (&frame.native.regs) as *const AbiRegBuffer;
                let stamped = caller_pc != PC_UNSET;
                if stamped {
                    unsafe { (*h.ptr.add(len - 1)).pc = caller_pc };
                }
                let tagged_regs = regs_buf_ptr
                    .cast::<c_void>()
                    .map_addr(|a| a | z42_rs::engine::services::ABI_FRAME_REGS_TAG);
                unsafe {
                    h.ptr.add(len).write(z42_rs::engine::services::AbiVmFrame {
                        func,
                        regs: tagged_regs,
                        pc: PC_UNSET,
                        arena_seq: h.arena_seq,
                        stack_obj_base: h.stack_obj_base,
                        stack_arr_base: h.stack_arr_base,
                        struct_base: h.struct_base,
                        transient_base: h.transient_base,
                    });
                }
                let new_len = len + 1;
                h.len = new_len;
                h.depth
                    .store(new_len, core::sync::atomic::Ordering::Relaxed);
                return Ok(Self {
                    pop_frame,
                    debugger_leave,
                    frame_stack,
                    thread,
                    dbg_depth: 0,
                    dbg_active: false,
                    stamped_caller_pc: stamped,
                });
            }
        }
        unsafe {
            Self::enter_nested_cold(
                enter_interp_frame,
                pop_frame,
                debugger_leave,
                frame_stack,
                thread,
                func,
                frame,
                caller_pc,
            )
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn enter_nested_cold(
        enter_interp_frame: unsafe extern "C" fn(
            ThreadHandle,
            FuncHandle,
            *const AbiRegBuffer,
            u32,
            *mut usize,
        ) -> u8,
        pop_frame: unsafe extern "C" fn(ThreadHandle),
        debugger_leave: unsafe extern "C" fn(ThreadHandle, usize),
        frame_stack: *mut z42_rs::engine::services::AbiFrameStack,
        thread: ThreadHandle,
        func: FuncHandle,
        frame: &mut InterpFrame,
        caller_pc: u32,
    ) -> Result<Self, ()> {
        let regs_buf_ptr = (&frame.native.regs) as *const AbiRegBuffer;
        let mut dbg_depth: usize = 0;
        let rc = unsafe { enter_interp_frame(thread, func, regs_buf_ptr, caller_pc, &mut dbg_depth) };
        if rc == 3 {
            return Err(());
        }
        let guard = Self {
            pop_frame,
            debugger_leave,
            frame_stack,
            thread,
            dbg_depth,
            dbg_active: rc == 1,
            stamped_caller_pc: caller_pc != PC_UNSET,
        };
        if rc == 2 {
            return Err(());
        }
        Ok(guard)
    }
}

impl Drop for FrameGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if self.dbg_active {
            unsafe { (self.debugger_leave)(self.thread, self.dbg_depth) };
        }
        if !self.frame_stack.is_null() {
            let h = unsafe { &mut *self.frame_stack };
            let len = h.len;
            if len > 1 {
                let new_len = len - 1;
                let top = unsafe { &*h.ptr.add(new_len) };
                if h.arena_seq == top.arena_seq {
                    h.len = new_len;
                    if self.stamped_caller_pc {
                        unsafe { (*h.ptr.add(new_len - 1)).pc = PC_UNSET };
                    }
                    h.depth
                        .store(new_len, core::sync::atomic::Ordering::Relaxed);
                    return;
                }
            }
        }
        unsafe { (self.pop_frame)(self.thread) };
        if self.stamped_caller_pc && !self.frame_stack.is_null() {
            let h = unsafe { &mut *self.frame_stack };
            if h.len > 0 {
                unsafe { (*h.ptr.add(h.len - 1)).pc = PC_UNSET };
            }
        }
    }
}

/// RAII guard freeing a substituted generic `method_type_args` buffer allocated by Core.
pub(crate) struct BoundMtaGuard {
    drop_fn: unsafe extern "C" fn(*mut c_void),
    handle: *mut c_void,
}

impl BoundMtaGuard {
    #[inline(always)]
    pub(crate) fn new(drop_fn: unsafe extern "C" fn(*mut c_void), handle: *mut c_void) -> Self {
        Self { drop_fn, handle }
    }
}

impl Drop for BoundMtaGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.drop_fn)(self.handle) };
        }
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
