//! Comparison fallback, exception unwinding (`catch_or_propagate`), and error formatting helpers.

use z42_abi::component::ComponentStatus;
use z42_abi::types::{
    value_tag, AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ModuleHandle, ThreadHandle,
};
use z42_rs::engine::scalar::{eval_cmp_primitive, CmpOp, ScalarError};

use crate::exec::instr::StepResult;
use crate::runtime::frame::InterpFrame;
use crate::runtime::{BaselineEngine, PreparedPlan};

use super::{fast_mem, run_ref_writebacks};

/// Evaluate comparison over two [`AbiValue`]s, falling back to Core `ObjectService` for
/// string/boxed/interface/struct equality.
#[inline(always)]
pub(crate) unsafe fn eval_cmp_val(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    frame: &mut InterpFrame,
    op: CmpOp,
    a: AbiValue,
    b: AbiValue,
    unsigned: bool,
) -> Result<bool, String> {
    match eval_cmp_primitive(op, a, b, unsigned) {
        Ok(res) => Ok(res),
        Err(ScalarError::FallbackToRuntime) => {
            unsafe { eval_eq_fallback_cold(engine, thread, module, frame, op, a, b) }
        }
        Err(_) => Err(format!(
            "cannot compare values of tags {} and {}",
            a.tag, b.tag
        )),
    }
}

#[cold]
#[inline(never)]
unsafe fn eval_eq_fallback_cold(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    frame: &mut InterpFrame,
    op: CmpOp,
    a: AbiValue,
    b: AbiValue,
) -> Result<bool, String> {
    if a.tag == value_tag::STR && b.tag == value_tag::STR {
        let eq = unsafe { fast_mem::try_str_eq(&engine.services.layout, a, b) }
            .unwrap_or_else(|| unsafe { (engine.services.object.str_eq)(a, b) } != 0);
        return Ok(if matches!(op, CmpOp::Ne) { !eq } else { eq });
    }
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (engine.services.object.type_op)(
            thread,
            module,
            z42_rs::engine::services::TypeOpKind::ValueEqFallback,
            core::ptr::null(),
            a,
            b,
            AbiStr::EMPTY,
            AbiOpaqueSpan::EMPTY,
            frame.native.method_type_args,
            frame.recv0_ptr(),
            &mut frame.native.frame_id,
            0,
            &mut out,
        )
    };
    if st != ComponentStatus::OK {
        return Err("value equality fallback failed".to_owned());
    }
    let eq = out.as_bool().unwrap_or(false);
    Ok(if matches!(op, CmpOp::Ne) { !eq } else { eq })
}

// ── Exception unwinding ─────────────────────────────────────────────────────

pub(crate) enum Unwind {
    Catch(usize),
    Propagate(AbiValue),
}

#[cold]
#[inline(never)]
pub(crate) unsafe fn callee_threw(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    frame: &mut InterpFrame,
    block_idx: usize,
    val: AbiValue,
) -> Result<Unwind, ()> {
    unsafe { (engine.services.frame.populate_stack_trace)(thread, module, val) };
    unsafe { catch_or_propagate(engine, thread, module, plan, frame, block_idx, val, 1) }
}

#[cold]
#[inline(never)]
pub(super) unsafe fn throw_here(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    frame: &mut InterpFrame,
    block_idx: usize,
    linear_offset: u32,
    val: AbiValue,
) -> Result<Unwind, ()> {
    unsafe { (engine.services.frame.record_throw)(thread, module, val, linear_offset) };
    let mut stored = val;
    let _ = unsafe { (engine.services.frame.take_exception)(thread, &mut stored) };
    unsafe { catch_or_propagate(engine, thread, module, plan, frame, block_idx, stored, 0) }
}

#[cold]
#[inline(never)]
pub(super) unsafe fn catch_or_propagate(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &PreparedPlan,
    frame: &mut InterpFrame,
    block_idx: usize,
    val: AbiValue,
    frames_unwound: u32,
) -> Result<Unwind, ()> {
    // Fatal VM errors (e.g. stack overflow) bypass all catch handlers.
    if unsafe { (engine.services.frame.is_fatal)(thread) } != 0 {
        if !unsafe { run_ref_writebacks(engine, thread, module, frame) } {
            return Err(());
        }
        return Ok(Unwind::Propagate(val));
    }

    let ir = unsafe { plan.ir() };
    let exceptions = unsafe { ir.exceptions() };
    if !exceptions.is_empty() {
        let mut pending_installed = false;
        for row in exceptions {
            let b = block_idx as u32;
            if b < row.try_start_block || b >= row.try_end_block {
                continue;
            }
            let matched = if row.catch_type.is_null() || row.catch_type.is_empty() {
                true
            } else {
                if !pending_installed {
                    unsafe { (engine.services.frame.set_exception)(thread, val) };
                    pending_installed = true;
                }
                unsafe {
                    (engine.services.frame.match_catch_type)(
                        thread,
                        module,
                        row.catch_type,
                        row.catch_key_ptr,
                        frame.native.method_type_args,
                        frame.recv0_ptr(),
                    ) != 0
                }
            };
            if matched {
                if !pending_installed {
                    unsafe { (engine.services.frame.set_exception)(thread, val) };
                }
                let mut caught = val;
                unsafe { (engine.services.frame.install_catch)(thread, frames_unwound, &mut caught) };
                if row.catch_block == u32::MAX {
                    unsafe { report_error(engine, thread, "undefined catch block") };
                    return Err(());
                }
                frame.set(row.catch_reg, caught);
                return Ok(Unwind::Catch(row.catch_block as usize));
            }
        }
        if pending_installed {
            let mut dummy = AbiValue::NULL;
            let _ = unsafe { (engine.services.frame.take_exception)(thread, &mut dummy) };
        }
    }

    if !unsafe { run_ref_writebacks(engine, thread, module, frame) } {
        return Err(());
    }
    Ok(Unwind::Propagate(val))
}

#[cold]
#[inline(never)]
pub(crate) unsafe fn report_error(engine: &BaselineEngine, thread: ThreadHandle, msg: &str) {
    unsafe { (engine.services.frame.report_internal_error)(thread, AbiStr::from_str(msg)) };
}

#[cold]
#[inline(never)]
pub(crate) unsafe fn locate_error(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    func: FuncHandle,
    block_idx: usize,
    instr_idx: usize,
    msg: &str,
) {
    unsafe {
        (engine.services.frame.locate_error)(
            thread,
            func,
            block_idx as u32,
            instr_idx as u32,
            AbiStr::from_str(msg),
        );
    }
}

/// Take pending exception from Core (`ComponentStatus::THROWN`) or return `InternalError` if fatal.
#[cold]
#[inline(never)]
pub(crate) unsafe fn take_exception_or_fatal(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    func: FuncHandle,
    block_idx: usize,
    instr_idx: usize,
    status: ComponentStatus,
) -> StepResult {
    if status == ComponentStatus::SUSPENDED {
        return StepResult::Suspended;
    }
    if status == ComponentStatus::ERROR || unsafe { (engine.services.frame.is_fatal)(thread) } != 0 {
        return StepResult::InternalError;
    }
    let mut exc = AbiValue::NULL;
    if unsafe { (engine.services.frame.take_exception)(thread, &mut exc) } != 0 {
        return StepResult::Thrown(exc);
    }
    unsafe {
        locate_error(
            engine,
            thread,
            func,
            block_idx,
            instr_idx,
            &format!("service call failed with status {}", status.0),
        );
    }
    StepResult::InternalError
}

/// Helper for direct-bound `*_frame` calls returning `0 = ok, 1 = exception/error, 2 = suspended`.
#[cold]
#[inline(never)]
pub(crate) unsafe fn frame_call_failed(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    func: FuncHandle,
    block_idx: usize,
    instr_idx: usize,
    rc: u8,
) -> StepResult {
    if rc == 2 {
        return StepResult::Suspended;
    }
    if rc == 4 || unsafe { (engine.services.frame.is_fatal)(thread) } != 0 {
        return StepResult::InternalError;
    }
    let mut exc = AbiValue::NULL;
    if unsafe { (engine.services.frame.take_exception)(thread, &mut exc) } != 0 {
        return StepResult::Thrown(exc);
    }
    unsafe {
        locate_error(
            engine,
            thread,
            func,
            block_idx,
            instr_idx,
            "native frame service failed without pending exception",
        );
    }
    StepResult::InternalError
}

/// Helper to surface a pure `ScalarError` (like `DivByZero`, `InvalidCast`, `NullUnbox`)
/// through Core's exception machinery or fatal location error.
#[cold]
#[inline(never)]
pub(crate) unsafe fn raise_scalar_error(
    engine: &BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    block_idx: usize,
    instr_idx: usize,
    err: ScalarError,
    is_rem: bool,
) -> StepResult {
    match err {
        ScalarError::DivByZero => {
            unsafe { (engine.services.frame.raise_divide_by_zero)(thread, module, u8::from(is_rem)) };
            let mut exc = AbiValue::NULL;
            if unsafe { (engine.services.frame.take_exception)(thread, &mut exc) } != 0 {
                StepResult::Thrown(exc)
            } else {
                StepResult::InternalError
            }
        }
        _ => {
            let msg = match err {
                ScalarError::TypeMismatch => "type mismatch in arithmetic",
                ScalarError::InvalidCast => "invalid scalar cast",
                ScalarError::NullUnbox => "cannot unbox null value",
                ScalarError::InvalidUnicodeScalar => "invalid Unicode scalar value",
                ScalarError::UnknownTargetTag => "unknown conversion target tag",
                ScalarError::FallbackToRuntime | ScalarError::DivByZero => "scalar error",
            };
            unsafe { locate_error(engine, thread, func, block_idx, instr_idx, msg) };
            StepResult::InternalError
        }
    }
}
