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
        && function.param_types().get(index).is_some_and(|name| &**name != "?")
}

pub fn invoke(
    ctx: &VmContext, module: &Module, function: &Function, id: usize,
    frame_id: u32, arguments: Vec<Value>,
) -> Result<ExecOutcome> {
    with_struct_scratch(ctx, || invoke_erased(ctx, module, function, id, frame_id, arguments))
}

/// Delegate argument copies and restored locals are allocated before the frame
/// stamps its arena base. Box a directly returned copy before reclaiming them.
pub(crate) fn with_struct_scratch(
    ctx: &VmContext, call: impl FnOnce() -> Result<ExecOutcome>,
) -> Result<ExecOutcome> {
    let mark = ctx.exec().struct_arena_mark();
    let result = call().and_then(|outcome| {
        match outcome {
            ExecOutcome::Returned(Some(Value::StructRef { idx, frame_id })) if idx as usize >= mark => {
                let boxed = crate::exec::ops::structs::box_struct_slot(ctx, idx, frame_id)?;
                Ok(ExecOutcome::Returned(Some(boxed)))
            }
            other => Ok(other),
        }
    });
    ctx.exec().truncate_struct_arena(mark);
    result
}

fn invoke_erased(
    ctx: &VmContext, module: &Module, function: &Function, id: usize,
    frame_id: u32, mut arguments: Vec<Value>,
) -> Result<ExecOutcome> {
    let caller_slot = if has_caller_return_slot(function, arguments.len()) {
        let value = arguments.pop().ok_or_else(|| anyhow!("indirect struct return: missing caller slot"))?;
        // A missing destination must not become valid when an argument is unboxed.
        let (idx, owner) = as_struct_ref(&value, "indirect caller return slot")?;
        ctx.exec().with_struct_slot(idx, owner, |_| ())?;
        Some(value)
    } else { None };
    // The caller's registers/closure keep original arguments rooted. New struct
    // copies and the return slot live in its arena across any callee collection.
    for (argument, declared_type) in arguments.iter_mut().zip(function.param_types().iter()) {
        if let Value::BoxedStruct(object) = *argument {
            let is_struct = ctx.loader().resolve_module_type(module, declared_type)
                .is_some_and(|ty| ty.struct_layout().is_some());
            if is_struct {
                *argument = crate::exec::ops::structs::unbox_struct(ctx, frame_id, &object)?;
            }
        }
    }
    if needs_boxed_return(function, arguments.len()) {
        return with_boxed_return(ctx, module, function, frame_id, "indirect struct return", |slot| {
            arguments.push(slot);
            invoke_prepared(ctx, module, function, id, &arguments)
        });
    }
    let outcome = invoke_prepared(ctx, module, function, id, &arguments)?;
    match (caller_slot, outcome) {
        (Some(destination), ExecOutcome::Returned(value)) => {
            let value = value.unwrap_or(Value::Null);
            copy_return(ctx, &destination, value, "indirect struct return")?;
            Ok(ExecOutcome::Returned(None))
        }
        (_, outcome) => Ok(outcome),
    }
}

/// Copy a completed value into an existing caller slot. Validate the destination
/// before allocating scratch so a stale handle cannot alias the new slot.
pub(crate) fn copy_return(ctx: &VmContext, destination: &Value, value: Value, boundary: &str) -> Result<()> {
    let (index, owner) = as_struct_ref(destination, boundary)?;
    let size = ctx.exec().with_struct_slot(index, owner, |slot| slot.layout.size as u32)?;
    let copy = |source: &Value| crate::exec::ops::structs::struct_copy_val(ctx, destination, source, size);
    match value {
        Value::StructRef { .. } => copy(&value),
        Value::BoxedStruct(object) => {
            let _root = ctx.heap().pin_all([value]);
            let mark = ctx.exec().struct_arena_mark();
            let result = crate::exec::ops::structs::unbox_struct(ctx, owner, &object)
                .and_then(|source| copy(&source));
            ctx.exec().truncate_struct_arena(mark);
            result
        }
        other => Err(anyhow!("{boundary}: expected struct result, got {other:?}")),
    }
}

/// Erased callers own a temporary trailing slot. Capture snapshots live struct
/// slots before suspension, so only synchronous success needs boxing here.
pub(crate) fn with_boxed_return(
    ctx: &VmContext, module: &Module, function: &Function, frame_id: u32, boundary: &str,
    call: impl FnOnce(Value) -> Result<ExecOutcome>,
) -> Result<ExecOutcome> {
    let name = &function.ret_type;
    let descriptor = ctx.loader().resolve_module_type(module, name)
        .ok_or_else(|| anyhow!("{boundary}: unknown type `{name}`"))?;
    let layout = descriptor.struct_layout()
        .ok_or_else(|| anyhow!("{boundary}: `{name}` has no struct layout"))?;
    let mark = ctx.exec().struct_arena_mark();
    let name = Arc::from(descriptor.name.as_str());
    let slot = ctx.exec().alloc_struct(frame_id, Some(descriptor), name, layout);
    let result = call(slot).and_then(|outcome| match outcome {
        ExecOutcome::Returned(value @ (None | Some(Value::StructRef { .. }))) => {
            let (index, owner) = as_struct_ref(&value.unwrap_or(slot), boundary)?;
            let boxed = crate::exec::ops::structs::box_struct_slot(ctx, index, owner)?;
            Ok(ExecOutcome::Returned(Some(boxed)))
        }
        other => Ok(other),
    });
    ctx.exec().truncate_struct_arena(mark);
    result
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
