//! Struct argument copies and boxed returns at erased delegate boundaries.
use anyhow::{anyhow, Result};
use std::sync::Arc;
use crate::zpkg::ir::METHOD_FLAG_SRET;
use crate::object::Value;
use crate::exec::ops::object::struct_leaf::as_struct_ref;
use crate::metadata::{Function, Module};
use crate::vm::VmContext;
use super::{args::CallArgs, outcome::ExecOutcome};

/// Explicit sret calls already pass their trailing slot. An erased caller passes
/// only the logical arguments and expects a value; other arities remain errors.
pub fn needs_boxed_return(function: &Function, argument_count: usize) -> bool {
    function.method_flags & METHOD_FLAG_SRET != 0 && argument_count == function.param_count
}

pub fn has_caller_return_slot(function: &Function, argument_count: usize) -> bool {
    function.method_flags & METHOD_FLAG_SRET == 0 && function.params_from == 0xFF
        && argument_count == function.param_count + 1
}

pub fn has_declared_boxed_argument(function: &Function, index: usize, value: &Value) -> bool {
    matches!(value, Value::BoxedStruct(_))
        && function.param_types().get(index).is_some_and(|name| name != "?")
}

pub fn invoke(
    ctx: &VmContext, module: &Module, function: &Function, id: usize,
    frame_id: u32, mut arguments: Vec<Value>,
) -> Result<ExecOutcome> {
    let caller_slot = if has_caller_return_slot(function, arguments.len()) {
        let value = arguments.pop().ok_or_else(|| anyhow!("indirect struct return: missing caller slot"))?;
        as_struct_ref(&value, "indirect caller return slot")?;
        Some(value)
    } else { None };
    // The caller's registers/closure keep original arguments rooted. New struct
    // copies and the return slot live in its arena across any callee collection.
    for (argument, declared_type) in arguments.iter_mut().zip(function.param_types().iter()) {
        if let Value::BoxedStruct(object) = *argument {
            let is_struct = ctx.loader().try_lookup_type(declared_type)
                .is_some_and(|ty| ty.struct_layout().is_some());
            if is_struct {
                *argument = crate::exec::ops::structs::unbox_struct(ctx, frame_id, &object)?;
            }
        }
    }
    let result_slot = if needs_boxed_return(function, arguments.len()) {
        let descriptor = ctx.loader().try_lookup_type(&function.ret_type)
            .ok_or_else(|| anyhow!("indirect struct return: unknown type `{}`", function.ret_type))?;
        let layout = descriptor.struct_layout()
            .ok_or_else(|| anyhow!("indirect struct return: `{}` has no struct layout", function.ret_type))?;
        let slot = ctx.exec().alloc_struct(
            frame_id, Some(Arc::clone(&descriptor)), descriptor.name.as_str().into(), layout);
        arguments.push(slot);
        Some(slot)
    } else { None };
    let outcome = invoke_prepared(ctx, module, function, id, &arguments)?;
    match (caller_slot, result_slot, outcome) {
        (Some(destination), _, ExecOutcome::Returned(value)) => {
            let value = value.unwrap_or(Value::Null);
            let _root = ctx.heap().pin_all([value]);
            let source = match value {
                Value::BoxedStruct(object) => crate::exec::ops::structs::unbox_struct(ctx, frame_id, &object)?,
                Value::StructRef { .. } => value,
                other => return Err(anyhow!("indirect struct return: expected struct result, got {other:?}")),
            };
            let (index, owner) = as_struct_ref(&destination, "indirect caller return slot")?;
            let size = ctx.exec().with_struct_slot(index, owner, |slot| slot.layout.size as u32)?;
            crate::exec::ops::structs::struct_copy_val(ctx, &destination, &source, size)?;
            Ok(ExecOutcome::Returned(None))
        }
        (_, Some(slot), ExecOutcome::Returned(_)) => {
            let (index, owner) = as_struct_ref(&slot, "indirect boxed return slot")?;
            let result = crate::exec::ops::structs::box_struct_slot(ctx, index, owner)?;
            Ok(ExecOutcome::Returned(Some(result)))
        }
        (_, _, outcome) => Ok(outcome),
    }
}

fn invoke_prepared(
    ctx: &VmContext, module: &Module, function: &Function, id: usize, arguments: &[Value],
) -> Result<ExecOutcome> {
    let native = crate::exec::current_tier(ctx).and_then(|tier| tier.invoke(
        ctx, crate::exec::engine::TierTarget::Site(id), CallArgs::Values(arguments), &[],
    ));
    match native {
        Some(result) => result,
        None => crate::exec::engine::invoke(ctx, module, function, arguments),
    }
}

/// Spawned callables have no arguments except a possible frozen environment.
/// Only unusual struct-return signatures need a mutable argument vector.
pub(crate) fn invoke_task(
    ctx: &VmContext, module: &Module, function: &Function, id: usize, frame_id: u32,
    environment: Option<Value>,
) -> Result<ExecOutcome> {
    let args = environment.as_slice();
    if needs_boxed_return(function, args.len()) || has_caller_return_slot(function, args.len()) {
        return invoke(ctx, module, function, id, frame_id, args.to_vec());
    }
    invoke_prepared(ctx, module, function, id, args)
}
