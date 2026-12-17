//! Native JIT frame, compiled entry descriptors, thread-local register pool, and `enter_compiled`.

use std::cell::RefCell;
use std::mem::ManuallyDrop;
use std::sync::atomic::AtomicU32;

use z42_abi::layout::NativeFrame;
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

// ── Thread-local register pool ──────────────────────────────────────────────
// Keeps JIT→JIT call frame allocation 100% in-crate (zero FFI calls for acquire/recycle).
// Buffers are cleared to `AbiValue::NULL` before reuse; while active on the call stack,
// `&frame.0.regs` is enrolled in Core's `VmFrame` so Core's GC scans every live register.

const MAX_POOLED_REGS: usize = 32;
const MAX_POOLED_CAP: usize = 1024;

thread_local! {
    static JIT_REG_POOL: RefCell<Vec<Vec<AbiValue>>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn acquire_regs(len: usize) -> Vec<AbiValue> {
    let mut v = JIT_REG_POOL.with(|pool| pool.borrow_mut().pop()).unwrap_or_default();
    v.clear();
    v.resize(len, AbiValue::NULL);
    v
}

#[inline]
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

/// Owned native activation frame wrapping [`NativeFrame`] (`#[repr(transparent)]`).
#[repr(transparent)]
pub(crate) struct JitFrame(pub(crate) NativeFrame);

impl JitFrame {
    /// Allocate and initialize a native frame from contiguous values.
    pub(crate) fn from_values(max_reg: usize, values: &[AbiValue]) -> Self {
        let mut vec = acquire_regs(max_reg + 1);
        let copy_len = values.len().min(vec.len());
        vec[..copy_len].copy_from_slice(&values[..copy_len]);
        Self::from_vec(vec)
    }

    /// Allocate and initialize a native frame from an [`AbiCallArgs`] view.
    pub(crate) unsafe fn prepare(max_reg: usize, args: &AbiCallArgs) -> Result<Self, String> {
        let mut vec = acquire_regs(max_reg + 1);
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

        match args.kind {
            AbiCallArgsKind::Values => {
                let n = values.len().min(vec.len());
                vec[..n].copy_from_slice(&values[..n]);
            }
            AbiCallArgsKind::Registers => {
                for (dst_idx, &src_reg) in indices.iter().enumerate() {
                    let Some(&val) = values.get(src_reg as usize) else {
                        recycle_regs_vec(vec);
                        return Err(format!("undefined register %{src_reg}"));
                    };
                    if let Some(slot) = vec.get_mut(dst_idx) {
                        *slot = val;
                    }
                }
            }
            AbiCallArgsKind::Receiver => {
                if let Some(slot) = vec.get_mut(0) {
                    *slot = args.receiver;
                }
                for (i, &src_reg) in indices.iter().enumerate() {
                    let Some(&val) = values.get(src_reg as usize) else {
                        recycle_regs_vec(vec);
                        return Err(format!("undefined register %{src_reg}"));
                    };
                    if let Some(slot) = vec.get_mut(i + 1) {
                        *slot = val;
                    }
                }
            }
        }
        Ok(Self::from_vec(vec))
    }

    #[inline]
    fn from_vec(vec: Vec<AbiValue>) -> Self {
        let mut md = ManuallyDrop::new(vec);
        Self(NativeFrame {
            regs: AbiRegBuffer {
                ptr: md.as_mut_ptr(),
                len: md.len(),
                cap: md.capacity(),
            },
            ret: AbiValue::NULL,
            has_ret: 0,
            _pad: [0; 3],
            frame_id: 0,
            method_type_args: AbiOpaqueSpan::EMPTY,
        })
    }

    #[inline]
    pub(crate) fn take_ret(&self) -> Option<AbiValue> {
        if self.0.has_ret != 0 {
            Some(self.0.ret)
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn recycle(mut self) {
        let buf = self.0.regs;
        self.0.regs = AbiRegBuffer::EMPTY;
        if !buf.ptr.is_null() || buf.cap != 0 {
            // SAFETY: allocated by `acquire_regs` (`Vec<AbiValue>`).
            let vec = unsafe { Vec::from_raw_parts(buf.ptr, buf.len, buf.cap) };
            recycle_regs_vec(vec);
        }
    }
}

impl Drop for JitFrame {
    fn drop(&mut self) {
        let buf = self.0.regs;
        self.0.regs = AbiRegBuffer::EMPTY;
        if !buf.ptr.is_null() || buf.cap != 0 {
            let vec = unsafe { Vec::from_raw_parts(buf.ptr, buf.len, buf.cap) };
            recycle_regs_vec(vec);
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
/// `FrameService::push_frame` → invoke compiled machine code → `FrameService::pop_frame` → recycle.
pub(crate) unsafe fn enter_compiled(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    code: *const u8,
    func: FuncHandle,
    mut frame: JitFrame,
) -> NativeOutcome {
    let jit_fn: JitFn = unsafe { core::mem::transmute(code) };
    let _ = unsafe { (rt.services.frame.push_frame)(ctx, func, &frame.0.regs) };
    let r = unsafe { jit_fn(&mut frame.0, ctx) };
    unsafe { (rt.services.frame.pop_frame)(ctx) };
    let outcome = if r == 0 {
        NativeOutcome::Returned(frame.take_ret())
    } else if r == JIT_STATUS_SUSPEND {
        NativeOutcome::Suspended
    } else if r == JIT_STATUS_INTERNAL_ERROR {
        NativeOutcome::InternalError
    } else {
        NativeOutcome::Threw
    };
    frame.recycle();
    outcome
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
pub(crate) unsafe fn enter_compiled_resume(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    entry: &ResumeEntry,
    mut frame: JitFrame,
    site_idx: i32,
) -> NativeOutcome {
    let resume_fn: JitResumeFn = unsafe { core::mem::transmute(entry.ptr) };
    let _ = unsafe { (rt.services.frame.push_frame)(ctx, entry.func, &frame.0.regs) };
    let r = unsafe { resume_fn(&mut frame.0, ctx, site_idx) };
    unsafe { (rt.services.frame.pop_frame)(ctx) };
    let outcome = if r == 0 {
        NativeOutcome::Returned(frame.take_ret())
    } else if r == JIT_STATUS_SUSPEND {
        NativeOutcome::Suspended
    } else if r == JIT_STATUS_INTERNAL_ERROR {
        NativeOutcome::InternalError
    } else {
        NativeOutcome::Threw
    };
    frame.recycle();
    outcome
}

#[inline]
pub(crate) unsafe fn call_entry(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    entry: &FnEntry,
    frame: JitFrame,
) -> NativeOutcome {
    unsafe { enter_compiled(rt, ctx, entry.ptr, entry.func, frame) }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
