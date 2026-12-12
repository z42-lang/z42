/// Virtual dispatch (`VCall`): the interpreter's **invoke** side.
///
/// unify-vcall-resolution : *what* to call is decided by
/// `exec::ops::vcall::resolve_frame_vcall` (shared with `jit/helpers/vcall.rs::jit_vcall`);
/// this file only keeps the interpreter-specific pieces — the receiver-kind
/// helpers (`primitive_class_name` / `value_synthetic_type_id`),
/// the mixed-mode divert to an already-compiled native method, and running the
/// resolved target on an interpreter frame.

use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;
use anyhow::Result;

use crate::exec::ops::vcall::resolve_frame_vcall;
use crate::metadata::dispatch::{FieldICEntry, VCallIC};
use crate::metadata::dispatch::vcall_ic_hit;
use crate::exec::ops::vcall::VCallTarget;
use super::{ExecOutcome, Frame};

/// runtime-jit-tiering Phase 1.5 (mixed-mode): receiver-aware analogue of
/// `exec_call::try_native_static_call`. Counts method `id` (its JIT id / `FnId`)
/// toward its tier-up; once it is JIT-compiled, invoke it natively (receiver in reg 0 via `new_method_args_from`) and marshal the
/// result. `None` → no JIT installed / cold / untranslatable → caller stays interp.
#[cfg(feature = "jit")]
fn try_native_method_call(
    ctx: &VmContext, frame: &mut Frame, dst: u32, id: usize,
    receiver: &Value, args: &[u32], method_type_args: &[String],
) -> Option<Result<Option<Value>>> {
    let tier = crate::exec::current_tier(ctx)?;
    if matches!(receiver, Value::Ref { .. })
        || args.iter().any(|&r| matches!(frame.regs.get(r as usize), Some(Value::Ref { .. }))) { return None; }
    tier.invoke(ctx, crate::exec::TierTarget::Site(id),
        crate::exec::args::CallArgs::Receiver { receiver: receiver.clone(), regs: &frame.regs, indices: args }, method_type_args)
        .map(|result| result.map(|outcome| super::exec_call::native_result_to_dst(frame, dst, outcome)))
}

#[cfg(not(feature = "jit"))]
#[inline]
fn try_native_method_call(
    _ctx: &VmContext, _frame: &mut Frame, _dst: u32, _id: usize,
    _receiver: &Value, _args: &[u32], _method_type_args: &[String],
) -> Option<Result<Option<Value>>> {
    None
}

#[cfg(not(debug_assertions))]
pub(crate) fn vcall(
    ctx: &VmContext, module: &Module, frame: &mut Frame,
    dst: u32, obj: u32, method: &str, args: &[u32],
    vcall_ic: Option<&VCallIC>,
    method_type_args: &[String],
) -> Result<Option<Value>> {
    let fwd_storage;
    let method_type_args: &[String] = if super::has_forwarded_mta(method_type_args) {
        fwd_storage = super::resolve_forwarded_mta(ctx, frame, method_type_args);
        &fwd_storage
    } else {
        method_type_args
    };

    let obj_val = frame.get(obj)?.clone();
    let reader_site = if args.is_empty() && method_type_args.is_empty() {
        vcall_ic.map(|ic| &ic.field_reader)
    } else {
        None
    };
    if let (Some(site), Value::Object(object)) = (reader_site, obj_val) {
        if let Some(loc) = site.reader_location(object.type_desc().id.0) {
            let object = object.borrow();
            if let Some(access) = object.access_at(loc) {
                #[cfg(test)]
                super::super::call_probe::field_hit();
                frame.set(dst, object.load_access(access));
                return Ok(None);
            }
        }
    }

    if let Some(id) = vcall_ic_hit(vcall_ic, &obj_val) {
        if let Some(func) = crate::metadata::dispatch::fn_by_id((ctx).funcs(), module, id as u32) {
            #[cfg(test)]
            super::super::call_probe::pic_hit();
            crate::exec::ops::vcall::assert_pic_target(ctx, module, &obj_val, method, func);
            return invoke(ctx, module, frame, dst, func, Some(id), &obj_val, args, method_type_args, reader_site);
        }
    }

    #[cfg(test)]
    super::super::call_probe::slow_lookup();
    let resolved = resolve_frame_vcall(ctx, module, &obj_val, method, args.len(), vcall_ic, frame.method_type_args, frame.get(0).ok())?;
    match resolved.target {
        VCallTarget::Immediate(v) => { frame.set(dst, v); Ok(None) }
        VCallTarget::StructValueEq => {
            let other = frame.get(args[0])?.clone();
            let eq = crate::exec::ops::object::struct_value_eq(ctx, &resolved.this, &other)?;
            frame.set(dst, Value::Bool(eq));
            Ok(None)
        }
        VCallTarget::Thrown(exc) => Ok(Some(exc)),
        VCallTarget::Local { func, id } => {
            let reader_site = reader_site.filter(|_| id.is_some() && vcall_ic_hit(vcall_ic, &obj_val) == id);
            invoke(ctx, module, frame, dst, func, id, &resolved.this, args, method_type_args, reader_site)
        }
    }
}

#[cfg(not(debug_assertions))]
#[allow(clippy::too_many_arguments)]
fn invoke(
    ctx: &VmContext, module: &Module, frame: &mut Frame, dst: u32,
    func: &Function, id: Option<usize>,
    this: &Value, args: &[u32], method_type_args: &[String], reader_site: Option<&FieldICEntry>,
) -> Result<Option<Value>> {
    if method_type_args.is_empty() {
        if args.is_empty() {
            if let Some(value) = crate::exec::forward::try_field_read_cached(ctx, func, this, reader_site) {
                frame.set(dst, value);
                return Ok(None);
            }
        }
        if let Some(res) = super::exec_call::try_fold(ctx, module, frame, dst, func, Some(*this), args) {
            return res;
        }
    }
    if let Some(id) = id {
        if let Some(res) = try_native_method_call(ctx, frame, dst, id, this, args, method_type_args) {
            return res;
        }
    }
    let outcome = super::exec_function_from_receiver_regs(
        ctx, module, func, this, &frame.regs, args, method_type_args)?;
    finish(frame, dst, outcome)
}

#[cfg(debug_assertions)]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn vcall_with_forwarded_mta(
    ctx: &VmContext, module: &Module, frame: &mut Frame,
    dst: u32, obj: u32, method: &str, args: &[u32],
    vcall_ic: Option<&VCallIC>, method_type_args: &[String],
) -> Result<Option<Value>> {
    let fwd_storage = super::resolve_forwarded_mta(ctx, frame, method_type_args);
    vcall_debug_inner(ctx, module, frame, dst, obj, method, args, vcall_ic, &fwd_storage)
}

#[cfg(debug_assertions)]
#[inline(never)]
fn try_vcall_field_reader(reader_site: Option<&FieldICEntry>, obj_val: &Value) -> Option<Value> {
    if let (Some(site), Value::Object(object)) = (reader_site, obj_val) {
        if let Some(loc) = site.reader_location(object.type_desc().id.0) {
            let object = object.borrow();
            if let Some(access) = object.access_at(loc) {
                return Some(object.load_access(access));
            }
        }
    }
    None
}

#[cfg(debug_assertions)]
pub(crate) fn vcall(
    ctx: &VmContext, module: &Module, frame: &mut Frame,
    dst: u32, obj: u32, method: &str, args: &[u32],
    vcall_ic: Option<&VCallIC>,
    method_type_args: &[String],
) -> Result<Option<Value>> {
    if super::has_forwarded_mta(method_type_args) {
        return vcall_with_forwarded_mta(ctx, module, frame, dst, obj, method, args, vcall_ic, method_type_args);
    }
    vcall_debug_inner(ctx, module, frame, dst, obj, method, args, vcall_ic, method_type_args)
}

#[cfg(debug_assertions)]
#[allow(clippy::too_many_arguments)]
fn vcall_debug_inner(
    ctx: &VmContext, module: &Module, frame: &mut Frame,
    dst: u32, obj: u32, method: &str, args: &[u32],
    vcall_ic: Option<&VCallIC>,
    method_type_args: &[String],
) -> Result<Option<Value>> {
    let obj_val = frame.get(obj)?.clone();
    let reader_site = if args.is_empty() && method_type_args.is_empty() {
        vcall_ic.map(|ic| &ic.field_reader)
    } else {
        None
    };
    if let Some(val) = try_vcall_field_reader(reader_site, &obj_val) {
        #[cfg(test)]
        super::super::call_probe::field_hit();
        frame.set(dst, val);
        return Ok(None);
    }
    if let Some(id) = vcall_ic_hit(vcall_ic, &obj_val) {
        if let Some(func) = crate::metadata::dispatch::fn_by_id((ctx).funcs(), module, id as u32) {
            #[cfg(test)]
            super::super::call_probe::pic_hit();
            crate::exec::ops::vcall::assert_pic_target(ctx, module, &obj_val, method, func);
            return invoke_debug(ctx, module, frame, dst, func, Some(id), &obj_val, args, method_type_args, reader_site);
        }
    }
    vcall_miss_debug(ctx, module, frame, dst, &obj_val, method, args, vcall_ic, method_type_args, reader_site)
}

#[cfg(debug_assertions)]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn vcall_miss_debug(
    ctx: &VmContext, module: &Module, frame: &mut Frame,
    dst: u32, obj_val: &Value, method: &str, args: &[u32],
    vcall_ic: Option<&VCallIC>, method_type_args: &[String], reader_site: Option<&FieldICEntry>,
) -> Result<Option<Value>> {
    #[cfg(test)]
    super::super::call_probe::slow_lookup();
    let resolved = resolve_frame_vcall(ctx, module, obj_val, method, args.len(), vcall_ic, frame.method_type_args, frame.get(0).ok())?;
    match resolved.target {
        VCallTarget::Immediate(v) => { frame.set(dst, v); Ok(None) }
        VCallTarget::StructValueEq => {
            let other = frame.get(args[0])?.clone();
            let eq = crate::exec::ops::object::struct_value_eq(ctx, &resolved.this, &other)?;
            frame.set(dst, Value::Bool(eq));
            Ok(None)
        }
        VCallTarget::Thrown(exc) => Ok(Some(exc)),
        VCallTarget::Local { func, id } => {
            let reader_site = reader_site.filter(|_| id.is_some() && vcall_ic_hit(vcall_ic, obj_val) == id);
            invoke_debug(ctx, module, frame, dst, func, id, &resolved.this, args, method_type_args, reader_site)
        }
    }
}

#[cfg(debug_assertions)]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn try_invoke_fast_debug(
    ctx: &VmContext, module: &Module, frame: &mut Frame, dst: u32,
    func: &Function, id: Option<usize>,
    this: &Value, args: &[u32], method_type_args: &[String], reader_site: Option<&FieldICEntry>,
) -> Option<Result<Option<Value>>> {
    if method_type_args.is_empty() {
        if args.is_empty() {
            if let Some(value) = crate::exec::forward::try_field_read_cached(ctx, func, this, reader_site) {
                frame.set(dst, value);
                return Some(Ok(None));
            }
        }
        if let Some(res) = super::exec_call::try_fold(ctx, module, frame, dst, func, Some(*this), args) {
            return Some(res);
        }
    }
    if let Some(id) = id {
        if let Some(res) = try_native_method_call(ctx, frame, dst, id, this, args, method_type_args) {
            return Some(res);
        }
    }
    None
}

#[cfg(debug_assertions)]
#[allow(clippy::too_many_arguments)]
fn invoke_debug(
    ctx: &VmContext, module: &Module, frame: &mut Frame, dst: u32,
    func: &Function, id: Option<usize>,
    this: &Value, args: &[u32], method_type_args: &[String], reader_site: Option<&FieldICEntry>,
) -> Result<Option<Value>> {
    if let Some(res) = try_invoke_fast_debug(ctx, module, frame, dst, func, id, this, args, method_type_args, reader_site) {
        return res;
    }
    let outcome = super::exec_function_from_receiver_regs(
        ctx, module, func, this, &frame.regs, args, method_type_args)?;
    finish(frame, dst, outcome)
}

#[inline]
fn finish(frame: &mut Frame, dst: u32, outcome: ExecOutcome) -> Result<Option<Value>> {
    match outcome {
        ExecOutcome::Returned(ret) => { frame.set(dst, ret.unwrap_or(Value::Null)); Ok(None) }
        ExecOutcome::Suspended => {
            if !matches!(frame.regs.get(dst as usize), Some(Value::StructRef { .. })) {
                frame.set(dst, Value::Null);
            }
            Ok(None)
        }
        ExecOutcome::Thrown(val) => Ok(Some(val)),
    }
}
