//! Cold `ref` parameter CopyIn / WriteBack and active writeback tracking shared by `z42-jit` and `z42-aot`.
//!
//! Normal non-`ref` calls check `param_count` parameter tags inline in `call_entry` and
//! never enter this module. When a `Value::Ref` (`value_tag::REF`) parameter is present:
//! - functions containing explicit async builtins (`__async_suspend`, `__await_task`,
//!   `__sync_await`) delegate to Core's baseline engine;
//! - all other compiled functions dereference each `ref` parameter into `frame.regs` via
//!   `StructService::ref_op(RefOpKind::CopyIn)` before pushing the callee frame, expose the
//!   writeback list to `jit_capture_direct_suspend` via a LIFO thread-local stack while the
//!   native frame is active, and write back on `Returned` / `Threw`.

use std::cell::RefCell;

use z42_abi::component::ComponentStatus;
use z42_abi::types::{
    value_tag, AbiCallArgs, AbiCallArgsKind, AbiExecOutcome, AbiOpaqueSpan, AbiOutcomeKind,
    AbiRefWriteback, AbiStr, AbiValue, ThreadHandle,
};
use z42_rs::engine::ir::{IrAuxSite, IrFunction, IrInsn};
use z42_rs::engine::layout::NativeFrame;
use z42_rs::engine::services::RefOpKind;

use crate::engine::NativeEngineRuntime;
use crate::frame::{enter_compiled, FnEntry, NativeOutcome};

struct ActiveRefEntry {
    frame: *const NativeFrame,
    ptr: *const AbiRefWriteback,
    len: usize,
}

std::thread_local! {
    static ACTIVE_REF_FRAMES: RefCell<Vec<ActiveRefEntry>> = const { RefCell::new(Vec::new()) };
}

struct ActiveRefGuard;

impl ActiveRefGuard {
    fn push(frame: *const NativeFrame, slice: &[AbiRefWriteback]) -> Self {
        ACTIVE_REF_FRAMES.with(|cell| {
            cell.borrow_mut().push(ActiveRefEntry {
                frame,
                ptr: slice.as_ptr(),
                len: slice.len(),
            });
        });
        Self
    }
}

impl Drop for ActiveRefGuard {
    fn drop(&mut self) {
        ACTIVE_REF_FRAMES.with(|cell| {
            let _ = cell.borrow_mut().pop();
        });
    }
}

/// Inspect active `AbiRefWriteback` entries registered for `frame` during a colorless
/// direct-call suspension (`jit_capture_direct_suspend`).
///
/// # Safety
/// `frame` must be a pointer compared against currently active native frames on this thread.
pub unsafe fn with_active_ref_writebacks<T>(
    frame: *const NativeFrame,
    f: impl FnOnce(&[AbiRefWriteback]) -> T,
) -> T {
    ACTIVE_REF_FRAMES.with(|cell| {
        let stack = cell.borrow();
        for entry in stack.iter().rev() {
            if entry.frame == frame {
                let slice = if entry.len == 0 || entry.ptr.is_null() {
                    &[]
                } else {
                    // SAFETY: `ActiveRefGuard` guarantees `entry.ptr` stays live on the
                    // current thread's Rust call stack until `enter_compiled` returns.
                    unsafe { core::slice::from_raw_parts(entry.ptr, entry.len) }
                };
                return f(slice);
            }
        }
        f(&[])
    })
}

/// True if `ir` contains explicit async suspension builtins (`__async_suspend`,
/// `__await_task`, or `__sync_await`).
pub fn ir_has_async_builtin(ir: &IrFunction) -> bool {
    let insns = unsafe { ir.insns() };
    let aux_sites = unsafe { ir.aux_sites() };
    for ins in insns {
        if let IrInsn::Builtin { site, .. } = *ins {
            if let Some(IrAuxSite::Builtin { name, .. }) = aux_sites.get(site as usize) {
                let s = unsafe { name.as_str() };
                if matches!(s, "__async_suspend" | "__await_task" | "__sync_await") {
                    return true;
                }
            }
        }
    }
    false
}

/// True if any argument referenced by `args` carries `value_tag::REF`.
///
/// # Safety
/// Non-null pointers inside `args` must reference valid slices for their reported lengths.
#[inline]
pub unsafe fn call_args_has_ref(args: &AbiCallArgs) -> bool {
    let values = if args.values_ptr.is_null() || args.values_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(args.values_ptr, args.values_len) }
    };
    match args.kind {
        AbiCallArgsKind::Values => values.iter().any(|v| v.tag == value_tag::REF),
        AbiCallArgsKind::Registers => {
            let indices = if args.indices_ptr.is_null() || args.indices_len == 0 {
                &[]
            } else {
                unsafe { core::slice::from_raw_parts(args.indices_ptr, args.indices_len) }
            };
            indices
                .iter()
                .any(|&r| values.get(r as usize).is_some_and(|v| v.tag == value_tag::REF))
        }
        AbiCallArgsKind::Receiver => {
            if args.receiver.tag == value_tag::REF {
                return true;
            }
            let indices = if args.indices_ptr.is_null() || args.indices_len == 0 {
                &[]
            } else {
                unsafe { core::slice::from_raw_parts(args.indices_ptr, args.indices_len) }
            };
            indices
                .iter()
                .any(|&r| values.get(r as usize).is_some_and(|v| v.tag == value_tag::REF))
        }
    }
}

/// True if any register index in `args_ptr[0..argc]` holds `value_tag::REF` in `regs`.
///
/// # Safety
/// When `argc > 0` and `!args_ptr.is_null()`, `args_ptr` must reference `argc` valid `u32` indices.
#[inline]
pub unsafe fn reg_indices_have_ref(
    regs: &[AbiValue],
    args_ptr: *const u32,
    argc: usize,
) -> bool {
    if args_ptr.is_null() || argc == 0 {
        return false;
    }
    let indices = unsafe { core::slice::from_raw_parts(args_ptr, argc) };
    indices
        .iter()
        .any(|&r| regs.get(r as usize).is_some_and(|v| v.tag == value_tag::REF))
}

/// Delegate an explicit-async function call carrying `ref` arguments to Core's baseline engine.
///
/// # Safety
/// `ctx` must be a live Core `VmContext`, and `entry` / `args` must be valid on `ctx`.
#[cold]
#[inline(never)]
pub unsafe fn invoke_baseline_with_refs<R: NativeEngineRuntime>(
    rt: &R,
    ctx: ThreadHandle,
    entry: &FnEntry,
    args: &AbiCallArgs,
    mta: AbiOpaqueSpan,
) -> NativeOutcome {
    let svc = rt.services();
    let mut out = AbiExecOutcome::VOID;
    let st = unsafe {
        (svc.dispatch.invoke_baseline)(ctx, rt.module(), entry.func, args, mta, &mut out)
    };
    if st != ComponentStatus::OK {
        return NativeOutcome::InternalError;
    }
    match out.kind {
        AbiOutcomeKind::ReturnedVoid => NativeOutcome::Returned(None),
        AbiOutcomeKind::ReturnedValue => NativeOutcome::Returned(Some(out.value)),
        AbiOutcomeKind::Suspended => NativeOutcome::Suspended,
        AbiOutcomeKind::Thrown => {
            unsafe { (svc.frame.set_exception)(ctx, out.value) };
            NativeOutcome::Threw
        }
        AbiOutcomeKind::InternalError => NativeOutcome::InternalError,
    }
}

struct InlineWritebacks {
    inline: [AbiRefWriteback; 4],
    inline_len: usize,
    overflow: Vec<AbiRefWriteback>,
}

impl InlineWritebacks {
    fn new() -> Self {
        Self {
            inline: [AbiRefWriteback {
                reg: 0,
                idx: 0,
                frame_id: 0,
            }; 4],
            inline_len: 0,
            overflow: Vec::new(),
        }
    }

    fn push(&mut self, wb: AbiRefWriteback) {
        if self.overflow.is_empty() {
            if self.inline_len < self.inline.len() {
                self.inline[self.inline_len] = wb;
                self.inline_len += 1;
                return;
            }
            self.overflow.reserve(8);
            self.overflow.extend_from_slice(&self.inline);
        }
        self.overflow.push(wb);
    }

    fn as_slice(&self) -> &[AbiRefWriteback] {
        if self.overflow.is_empty() {
            &self.inline[..self.inline_len]
        } else {
            &self.overflow
        }
    }
}

/// Cold activation path for compiled functions receiving at least one `Value::Ref` argument.
///
/// # Safety
/// `ctx` must be a live Core `VmContext`, and `entry` / `frame` must be valid on `ctx`.
#[cold]
#[inline(never)]
pub unsafe fn call_entry_with_refs<R: NativeEngineRuntime>(
    rt: &R,
    ctx: ThreadHandle,
    entry: &FnEntry,
    frame: &mut NativeFrame,
) -> NativeOutcome {
    let svc = rt.services();
    let module = rt.module();
    let n = entry.param_count.min(frame.regs.len);
    let mut wbs = InlineWritebacks::new();
    for i in 0..n {
        let v = unsafe { *frame.regs.ptr.add(i) };
        if v.tag == value_tag::REF {
            let idx = v.payload as u32;
            let mut ref_fid = (v.payload >> 32) as u32;
            let mut deref_val = AbiValue::NULL;
            let st = unsafe {
                (svc.structs.ref_op)(
                    ctx,
                    module,
                    RefOpKind::CopyIn,
                    &mut ref_fid,
                    AbiValue::NULL,
                    AbiValue::NULL,
                    idx,
                    AbiStr::EMPTY,
                    &mut deref_val,
                )
            };
            if st != ComponentStatus::OK {
                return NativeOutcome::InternalError;
            }
            unsafe { *frame.regs.ptr.add(i) = deref_val };
            wbs.push(AbiRefWriteback {
                reg: i as u32,
                idx,
                frame_id: ref_fid,
            });
        }
    }

    let outcome = {
        let _active = ActiveRefGuard::push(frame as *const NativeFrame, wbs.as_slice());
        unsafe { enter_compiled(svc, ctx, entry.code_ptr(), entry.func, frame, true) }
    };

    if matches!(outcome, NativeOutcome::Returned(_) | NativeOutcome::Threw) {
        for &AbiRefWriteback {
            reg,
            idx,
            frame_id: mut ref_fid,
        } in wbs.as_slice()
        {
            let final_val = if (reg as usize) < frame.regs.len && !frame.regs.ptr.is_null() {
                unsafe { *frame.regs.ptr.add(reg as usize) }
            } else {
                AbiValue::NULL
            };
            let st = unsafe {
                (svc.structs.ref_op)(
                    ctx,
                    module,
                    RefOpKind::WriteBack,
                    &mut ref_fid,
                    final_val,
                    AbiValue::NULL,
                    idx,
                    AbiStr::EMPTY,
                    core::ptr::null_mut(),
                )
            };
            if st != ComponentStatus::OK {
                return NativeOutcome::InternalError;
            }
        }
    }
    outcome
}
