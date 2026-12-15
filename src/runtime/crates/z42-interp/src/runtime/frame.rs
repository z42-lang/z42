//! Interpreter activation frame, thread-local register pool, and RAII GC-root guard.

use core::ffi::c_void;
use std::cell::RefCell;

use z42_abi::layout::NativeFrame;
use z42_abi::services::{AbiRegBuffer, FrameService};
use z42_abi::types::{AbiCallArgs, AbiCallArgsKind, AbiOpaqueSpan, AbiValue, FuncHandle, ThreadHandle};

const REG_POOL_CAP: usize = 32;

thread_local! {
    static INTERP_REG_POOL: RefCell<Vec<Vec<AbiValue>>> = const { RefCell::new(Vec::new()) };
}

#[inline(always)]
fn acquire_reg_vec(need: usize) -> Vec<AbiValue> {
    let mut v = INTERP_REG_POOL.with(|pool| pool.borrow_mut().pop().unwrap_or_default());
    v.clear();
    if v.capacity() < need {
        v.reserve(need - v.capacity());
    }
    v
}

#[inline(always)]
fn recycle_reg_vec(mut v: Vec<AbiValue>) {
    v.clear();
    INTERP_REG_POOL.with(|pool| {
        let mut p = pool.borrow_mut();
        if p.len() < REG_POOL_CAP {
            p.push(v);
        }
    });
}

/// One interpreter activation frame.
///
/// Owns its register `Vec<AbiValue>` (sourced from `INTERP_REG_POOL` with zero FFI)
/// and mirrors the live `(ptr, len, cap)` header into `native.regs` so both Core's
/// GC root scanner (`VmFrame::new_abi`) and direct-bound `*_frame` services operate
/// on the exact register slice in place.
pub(crate) struct InterpFrame {
    pub(crate) native: NativeFrame,
    /// `(param_reg, ref_idx, ref_frame_id)` pairs for `ref`/`out` parameter exit copy-out.
    pub(crate) ref_writebacks: Vec<(u32, u32, u32)>,
    pub(crate) back_edge_count: u32,
    regs: Vec<AbiValue>,
}

impl Drop for InterpFrame {
    fn drop(&mut self) {
        let v = core::mem::take(&mut self.regs);
        if v.capacity() > 0 {
            recycle_reg_vec(v);
        }
    }
}

impl InterpFrame {
    #[inline(always)]
    fn finish_init(mut regs: Vec<AbiValue>, need: usize, frame_id: u32, mta: AbiOpaqueSpan) -> Self {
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
            regs,
        }
    }

    #[inline(always)]
    pub(crate) fn from_values(args: &[AbiValue], max_reg: u32, mta: AbiOpaqueSpan) -> Self {
        let need = args.len().max(max_reg as usize);
        let mut regs = acquire_reg_vec(need);
        regs.extend_from_slice(args);
        Self::finish_init(regs, need, 0, mta)
    }

    #[inline(always)]
    pub(crate) fn from_restored(
        restored: &[AbiValue],
        max_reg: u32,
        frame_id: u32,
        mta: AbiOpaqueSpan,
    ) -> Self {
        let need = restored.len().max(max_reg as usize);
        let mut regs = acquire_reg_vec(need);
        regs.extend_from_slice(restored);
        Self::finish_init(regs, need, frame_id, mta)
    }

    #[inline(always)]
    pub(crate) fn from_regs(
        caller_regs: &[AbiValue],
        indices: &[u32],
        max_reg: u32,
        mta: AbiOpaqueSpan,
    ) -> Result<Self, String> {
        let need = indices.len().max(max_reg as usize);
        let mut regs = acquire_reg_vec(need);
        for &idx in indices {
            let Some(&val) = caller_regs.get(idx as usize) else {
                recycle_reg_vec(regs);
                return Err(format!("undefined register %{idx}"));
            };
            regs.push(val);
        }
        Ok(Self::finish_init(regs, need, 0, mta))
    }

    #[inline(always)]
    pub(crate) fn from_receiver_regs(
        receiver: AbiValue,
        caller_regs: &[AbiValue],
        indices: &[u32],
        max_reg: u32,
        mta: AbiOpaqueSpan,
    ) -> Result<Self, String> {
        let need = (indices.len() + 1).max(max_reg as usize);
        let mut regs = acquire_reg_vec(need);
        regs.push(receiver);
        for &idx in indices {
            let Some(&val) = caller_regs.get(idx as usize) else {
                recycle_reg_vec(regs);
                return Err(format!("undefined register %{idx}"));
            };
            regs.push(val);
        }
        Ok(Self::finish_init(regs, need, 0, mta))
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
        &self.regs
    }

    #[inline(always)]
    pub(crate) fn recv0_ptr(&self) -> *const AbiValue {
        if self.regs.is_empty() {
            core::ptr::null()
        } else {
            self.regs.as_ptr()
        }
    }

    #[inline(always)]
    pub(crate) fn get(&self, reg: u32) -> Result<AbiValue, String> {
        let idx = reg as usize;
        if idx < self.regs.len() {
            Ok(self.regs[idx])
        } else {
            Err(undefined_reg(reg))
        }
    }

    #[inline(always)]
    pub(crate) fn set(&mut self, reg: u32, val: AbiValue) {
        let idx = reg as usize;
        if idx < self.regs.len() {
            self.regs[idx] = val;
        } else {
            self.set_grow(idx, val);
        }
    }

    /// Ensure `reg` is in bounds before invoking a direct-bound `*_frame` Core service.
    #[inline(always)]
    pub(crate) fn ensure_reg(&mut self, reg: u32) {
        let idx = reg as usize;
        if idx >= self.regs.len() {
            self.grow_to(idx + 1);
        }
    }

    #[cold]
    #[inline(never)]
    fn set_grow(&mut self, idx: usize, val: AbiValue) {
        self.grow_to(idx + 1);
        self.regs[idx] = val;
    }

    #[cold]
    #[inline(never)]
    fn grow_to(&mut self, new_len: usize) {
        self.regs.resize(new_len, AbiValue::NULL);
        self.native.regs = AbiRegBuffer {
            ptr: self.regs.as_mut_ptr(),
            len: self.regs.len(),
            cap: self.regs.capacity(),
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
