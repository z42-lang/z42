use super::*;

/// Keep the closure and both managed strings live across reentrant code and GC.
pub(crate) fn resolve_dependency(
    ctx: &VmContext, callback: Value, requester: &str, file: &str,
) -> Result<Value, BuiltinError> {
    let (id, env) = match callback {
        Value::FuncRef(id) => (id, None),
        Value::Closure(c) => {
            let data = crate::object::closure_data_of(&c);
            (data.fn_id, Some(Value::Array(data.env)))
        }
        _ => return Err(BuiltinError::Argument("Expected dependency resolver".into())),
    };
    let target = ctx.core().runtime().callable_fn(id)
        .ok_or_else(|| BuiltinError::InvalidOperation("Unknown dependency resolver".into()))?;
    let mut pins = ctx.heap().pinned_roots();
    let source = Value::Str(requester.into());
    pins.pin(source);
    let name = Value::Str(file.into());
    pins.pin(name);
    let _sync = ctx.exec().enter_no_suspend();
    match env {
        Some(env) => invoke::invoke_function(ctx, target, &[env, source, name], &[]),
        None => invoke::invoke_function(ctx, target, &[source, name], &[]),
    }
}
