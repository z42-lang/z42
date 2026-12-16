//! Interpreter activation frame, thread-local register pool, and RAII GC-root guard.

use core::ffi::c_void;
use core::mem::MaybeUninit;
use std::cell::RefCell;

use z42_abi::layout::NativeFrame;
use z42_abi::services::{AbiRegBuffer, FrameService};
use z42_abi::types::{AbiCallArgs, AbiCallArgsKind, AbiOpaqueSpan, AbiValue, FuncHandle, ThreadHandle};

const REG_POOL_CAP: usize = 32;

/// Small frames (<= 24 registers in release / crate unit tests) live inline on the Rust
/// stack with zero heap allocation and zero `thread_local!` (`__tls_get_addr@PLT`) pool traffic.
/// Debug builds of `z42` keep `0` inline slots so deep recursion tests stay small on 1 MiB stacks.
#[cfg(any(not(debug_assertions), test))]
const INLINE_REG_CAP: usize = 24;
#[cfg(all(debug_assertions, not(test)))]
const INLINE_REG_CAP: usize = 0;

thread_local! {
    static INTERP_REG_POOL: RefCell<Vec<Vec<AbiValue>>> = const { RefCell::new(Vec::new()) };
}

#[cold]
#[inline(never)]
fn acquire_reg_vec(need: usize) -> Vec<AbiValue> {
    let mut v = INTERP_REG_POOL.with(|pool| pool.borrow_mut().pop().unwrap_or_default());
    v.clear();
    if v.capacity() < need {
        v.reserve(need - v.capacity());
    }
    v
}

#[cold]
#[inline(never)]
fn recycle_reg_vec(mut v: Vec<AbiValue>) {
    v.clear();
    INTERP_REG_POOL.with(|pool| {
        let mut p = pool.borrow_mut();
        if p.len() < REG_POOL_CAP {
            p.push(v);
        }
    });
}

/// Sentinel for [`InterpFrame::osr_threshold`] meaning not yet queried from Core.
pub(crate) const OSR_THRESHOLD_UNSET: u32 = u32::MAX;

/// One interpreter activation frame.
///
/// Small frames store registers inline in `inline_regs` (zero TLS/heap traffic); larger
/// frames spill to `heap_regs` (sourced from `INTERP_REG_POOL`). [`FrameGuard::enter`]
/// binds `native.regs` to the pinned live storage so both Core's GC root scanner and
/// interpreter register reads/writes index `native.regs` directly without branching.
pub(crate) struct InterpFrame {
    pub(crate) native: NativeFrame,
    /// `(param_reg, ref_idx, ref_frame_id)` pairs for `ref`/`out` parameter exit copy-out.
    pub(crate) ref_writebacks: Vec<(u32, u32, u32)>,
    pub(crate) back_edge_count: u32,
    /// Cached per-frame OSR back-edge threshold (`u32::MAX` = unset, `0` = disabled/exhausted).
    pub(crate) osr_threshold: u32,
    inline_len: usize,
    inline_regs: [MaybeUninit<AbiValue>; INLINE_REG_CAP],
    heap_regs: Vec<AbiValue>,
}

impl Drop for InterpFrame {
    #[inline(always)]
    fn drop(&mut self) {
        if self.heap_regs.capacity() > 0 {
            let v = core::mem::take(&mut self.heap_regs);
            recycle_reg_vec(v);
        }
    }
}

impl InterpFrame {
    #[inline(always)]
    fn uses_inline(&self) -> bool {
        INLINE_REG_CAP > 0 && self.heap_regs.is_empty()
    }

    #[inline(always)]
    fn new_inline_uninit(len: usize, frame_id: u32, mta: AbiOpaqueSpan) -> Self {
        Self {
            native: NativeFrame {
                regs: AbiRegBuffer::EMPTY,
                ret: AbiValue::NULL,
                has_ret: 0,
                _pad: [0; 3],
                frame_id,
                method_type_args: mta,
            },
            ref_writebacks: Vec::new(),
            back_edge_count: 0,
            osr_threshold: OSR_THRESHOLD_UNSET,
            inline_len: len,
            inline_regs: [const { MaybeUninit::uninit() }; INLINE_REG_CAP],
            heap_regs: Vec::new(),
        }
    }

    #[inline(always)]
    fn finish_heap(mut regs: Vec<AbiValue>, need: usize, frame_id: u32, mta: AbiOpaqueSpan) -> Self {
        if regs.len() < need {
            regs.resize(need, AbiValue::NULL);
        }
        let buf = AbiRegBuffer {
            ptr: regs.as_mut_ptr(),
            len: regs.len(),
            cap: regs.capacity(),
        };
        Self {
            native: NativeFrame {
                regs: buf,
                ret: AbiValue::NULL,
                has_ret: 0,
                _pad: [0; 3],
                frame_id,
                method_type_args: mta,
            },
            ref_writebacks: Vec::new(),
            back_edge_count: 0,
            osr_threshold: OSR_THRESHOLD_UNSET,
            inline_len: 0,
            inline_regs: [const { MaybeUninit::uninit() }; INLINE_REG_CAP],
            heap_regs: regs,
        }
    }

    /// Pin `native.regs` to this frame's live register storage (inline or heap).
    /// Must be called once `self` is at its final stack address before `enter_interp_frame`.
    #[inline(always)]
    pub(crate) fn sync_native_regs(&mut self) {
        if self.uses_inline() {
            self.native.regs = AbiRegBuffer {
                ptr: self.inline_regs.as_mut_ptr().cast::<AbiValue>(),
                len: self.inline_len,
                cap: INLINE_REG_CAP,
            };
        } else {
            self.native.regs = AbiRegBuffer {
                ptr: self.heap_regs.as_mut_ptr(),
                len: self.heap_regs.len(),
                cap: self.heap_regs.capacity(),
            };
        }
    }

    #[inline(always)]
    pub(crate) fn from_values(args: &[AbiValue], max_reg: u32, mta: AbiOpaqueSpan) -> Self {
        let need = args.len().max(max_reg as usize);
        if INLINE_REG_CAP > 0 && need <= INLINE_REG_CAP {
            let mut frame = Self::new_inline_uninit(need, 0, mta);
            for (slot, &val) in frame.inline_regs[..args.len()].iter_mut().zip(args) {
                slot.write(val);
            }
            for slot in &mut frame.inline_regs[args.len()..need] {
                slot.write(AbiValue::NULL);
            }
            return frame;
        }
        let mut regs = acquire_reg_vec(need);
        regs.extend_from_slice(args);
        Self::finish_heap(regs, need, 0, mta)
    }

    #[inline(always)]
    pub(crate) fn from_restored(
        restored: &[AbiValue],
        max_reg: u32,
        frame_id: u32,
        mta: AbiOpaqueSpan,
    ) -> Self {
        let need = restored.len().max(max_reg as usize);
        if INLINE_REG_CAP > 0 && need <= INLINE_REG_CAP {
            let mut frame = Self::new_inline_uninit(need, frame_id, mta);
            for (slot, &val) in frame.inline_regs[..restored.len()].iter_mut().zip(restored) {
                slot.write(val);
            }
            for slot in &mut frame.inline_regs[restored.len()..need] {
                slot.write(AbiValue::NULL);
            }
            return frame;
        }
        let mut regs = acquire_reg_vec(need);
        regs.extend_from_slice(restored);
        Self::finish_heap(regs, need, frame_id, mta)
    }

    #[inline(always)]
    pub(crate) fn from_regs(
        caller_regs: &[AbiValue],
        indices: &[u32],
        max_reg: u32,
        mta: AbiOpaqueSpan,
    ) -> Result<Self, String> {
        let need = indices.len().max(max_reg as usize);
        if INLINE_REG_CAP > 0 && need <= INLINE_REG_CAP {
            let mut frame = Self::new_inline_uninit(need, 0, mta);
            for (dst_i, &idx) in indices.iter().enumerate() {
                let Some(&val) = caller_regs.get(idx as usize) else {
                    return Err(undefined_reg(idx));
                };
                frame.inline_regs[dst_i].write(val);
            }
            for slot in &mut frame.inline_regs[indices.len()..need] {
                slot.write(AbiValue::NULL);
            }
            return Ok(frame);
        }
        let mut regs = acquire_reg_vec(need);
        for &idx in indices {
            let Some(&val) = caller_regs.get(idx as usize) else {
                recycle_reg_vec(regs);
                return Err(undefined_reg(idx));
            };
            regs.push(val);
        }
        Ok(Self::finish_heap(regs, need, 0, mta))
    }

    #[inline(always)]
    pub(crate) fn from_receiver_regs(
        receiver: AbiValue,
        caller_regs: &[AbiValue],
        indices: &[u32],
        max_reg: u32,
        mta: AbiOpaqueSpan,
    ) -> Result<Self, String> {
        let arg_count = indices.len() + 1;
        let need = arg_count.max(max_reg as usize);
        if INLINE_REG_CAP > 0 && need <= INLINE_REG_CAP {
            let mut frame = Self::new_inline_uninit(need, 0, mta);
            frame.inline_regs[0].write(receiver);
            for (i, &idx) in indices.iter().enumerate() {
                let Some(&val) = caller_regs.get(idx as usize) else {
                    return Err(undefined_reg(idx));
                };
                frame.inline_regs[i + 1].write(val);
            }
            for slot in &mut frame.inline_regs[arg_count..need] {
                slot.write(AbiValue::NULL);
            }
            return Ok(frame);
        }
        let mut regs = acquire_reg_vec(need);
        regs.push(receiver);
        for &idx in indices {
            let Some(&val) = caller_regs.get(idx as usize) else {
                recycle_reg_vec(regs);
                return Err(undefined_reg(idx));
            };
            regs.push(val);
        }
        Ok(Self::finish_heap(regs, need, 0, mta))
    }

    pub(crate) unsafe fn from_call_args(
        args: *const AbiCallArgs,
        max_reg: u32,
        mta: AbiOpaqueSpan,
    ) -> Result<Self, String> {
        if args.is_null() {
            return Ok(Self::from_values(&[], max_reg, mta));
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
            AbiCallArgsKind::Values => Ok(Self::from_values(values, max_reg, mta)),
            AbiCallArgsKind::Registers => Self::from_regs(values, indices, max_reg, mta),
            AbiCallArgsKind::Receiver => {
                Self::from_receiver_regs(a.receiver, values, indices, max_reg, mta)
            }
        }
    }

    #[inline(always)]
    pub(crate) fn regs(&self) -> &[AbiValue] {
        debug_assert!(
            self.inline_len == 0 || self.native.regs.len == self.inline_len,
            "InterpFrame::sync_native_regs must be called before regs()"
        );
        let len = self.native.regs.len;
        if len == 0 {
            return &[];
        }
        debug_assert!(!self.native.regs.ptr.is_null());
        unsafe { core::slice::from_raw_parts(self.native.regs.ptr, len) }
    }

    #[inline(always)]
    pub(crate) fn recv0_ptr(&self) -> *const AbiValue {
        debug_assert!(
            self.inline_len == 0 || self.native.regs.len == self.inline_len,
            "InterpFrame::sync_native_regs must be called before recv0_ptr()"
        );
        if self.native.regs.len == 0 {
            core::ptr::null()
        } else {
            self.native.regs.ptr
        }
    }

    #[inline(always)]
    pub(crate) fn get(&self, reg: u32) -> Result<AbiValue, String> {
        debug_assert!(
            self.inline_len == 0 || self.native.regs.len == self.inline_len,
            "InterpFrame::sync_native_regs must be called before get()"
        );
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
        debug_assert!(
            self.inline_len == 0 || self.native.regs.len == self.inline_len,
            "InterpFrame::sync_native_regs must be called before set()"
        );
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
        debug_assert!(
            self.inline_len == 0 || self.native.regs.len == self.inline_len,
            "InterpFrame::sync_native_regs must be called before ensure_reg()"
        );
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
        if self.uses_inline() {
            if new_len <= INLINE_REG_CAP {
                for slot in &mut self.inline_regs[self.inline_len..new_len] {
                    slot.write(AbiValue::NULL);
                }
                self.inline_len = new_len;
                self.native.regs = AbiRegBuffer {
                    ptr: self.inline_regs.as_mut_ptr().cast::<AbiValue>(),
                    len: new_len,
                    cap: INLINE_REG_CAP,
                };
                return;
            }
            let mut v = acquire_reg_vec(new_len);
            let live = unsafe {
                core::slice::from_raw_parts(
                    self.inline_regs.as_ptr().cast::<AbiValue>(),
                    self.inline_len,
                )
            };
            v.extend_from_slice(live);
            v.resize(new_len, AbiValue::NULL);
            self.inline_len = 0;
            self.heap_regs = v;
        } else {
            self.heap_regs.resize(new_len, AbiValue::NULL);
        }
        self.native.regs = AbiRegBuffer {
            ptr: self.heap_regs.as_mut_ptr(),
            len: self.heap_regs.len(),
            cap: self.heap_regs.capacity(),
        };
    }
}

#[cold]
#[inline(never)]
fn undefined_reg(reg: u32) -> String {
    format!("undefined register %{reg}")
}

/// RAII guard enrolling `frame.native.regs` as a Core GC root + stack-trace row
/// and popping it before `frame` drops and recycles its register buffer.
/// Also carries optional debugger activation state returned by `enter_interp_frame`.
pub(crate) struct FrameGuard {
    pop_frame: unsafe extern "C" fn(ThreadHandle),
    debugger_leave: unsafe extern "C" fn(ThreadHandle, usize),
    thread: ThreadHandle,
    dbg_depth: usize,
    pub(crate) dbg_active: bool,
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
        thread: ThreadHandle,
        func: FuncHandle,
        frame: &mut InterpFrame,
        caller_pc: u32,
    ) -> Result<Self, ()> {
        frame.sync_native_regs();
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
            thread,
            dbg_depth,
            dbg_active: rc == 1,
        };
        if rc == 2 {
            // Frame was pushed before stack-guard failed; dropping `guard` pops it.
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
        unsafe { (self.pop_frame)(self.thread) };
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
