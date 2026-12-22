//! The managed PluginInstance owns its receiver. No native handle roots it.
use super::{collectible, *};

pub(crate) fn start(
    ctx: &VmContext, handle: &Value, assembly: AssemblyId, class: &str,
) -> Result<Value, BuiltinError> {
    let invalid = BuiltinError::InvalidOperation;
    let module = ctx.loader().active_plugin_module(assembly)
        .ok_or_else(|| invalid("Expected an active collectible plugin assembly".into()))?;
    let td = module.type_registry.get(class)
        .ok_or_else(|| invalid(format!("Unknown plugin class {class}")))?;
    let method = format!("{class}.Invoke");
    let (row, function) = module.function_row(&method)
        .ok_or_else(|| invalid(format!("Missing plugin entry {method}")))?;
    let string = |tag: &str| matches!(tag, "string" | "Std.String");
    if td.visibility != 0 || function.is_static || function.visibility != 0
        || function.param_count != 2 || !function.type_params().is_empty()
        || !function.param_types().get(1).is_some_and(|tag| string(tag))
        || !string(&function.ret_type)
    {
        return Err(invalid("Expected a public plugin class with public string Invoke(string)".into()));
    }
    crate::metadata::private_dispatch::check_body(&module, row).map_err(BuiltinError::InvalidOperation)?;
    collectible::construct(ctx, handle, assembly, td.clone(), None, &[])
}

pub(crate) fn call(
    ctx: &VmContext, assembly: AssemblyId, receiver: &Value, input: &Value,
) -> Result<Value, BuiltinError> {
    let invalid = BuiltinError::InvalidOperation;
    let module = ctx.loader().active_plugin_module(assembly)
        .ok_or_else(|| invalid("Inactive plugin".into()))?;
    let Value::Object(obj) = receiver else { return Err(invalid("Missing plugin receiver".into())); };
    let td = obj.type_desc();
    if !module.type_registry.get(&td.name).is_some_and(|decl| std::ptr::eq(&**decl, td)) {
        return Err(invalid("Incorrect plugin receiver".into()));
    }
    let (row, _) = module.function_row(&format!("{}.Invoke", td.name))
        .ok_or_else(|| invalid("Missing plugin entry".into()))?;
    let mut pins = ctx.heap().pinned_roots();
    pins.pin(*receiver);
    match collectible::run(ctx, assembly, &module, row, &[*receiver, *input]) {
        Ok(value @ Value::Str(_)) => Ok(value),
        Ok(_) => Err(invalid("Plugin did not return a string".into())),
        Err(BuiltinError::Thrown(value)) => Err(invalid(crate::exec::exception::format_uncaught(&value, ctx, &module))),
        Err(error) => Err(error),
    }
}

/// Keep the closure and both managed strings live across reentrant code and GC.
pub(crate) fn resolve_dependency(
    ctx: &VmContext, callback: Value, requester: &str, file: &str,
) -> Result<Option<String>, BuiltinError> {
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
    let result = match env {
        Some(env) => invoke::invoke_function(ctx, target, &[env, source, name], &[]),
        None => invoke::invoke_function(ctx, target, &[source, name], &[]),
    }?;
    match result {
        Value::Null => Ok(None),
        Value::Str(path) => Ok(Some(path.to_string())),
        _ => Err(BuiltinError::Argument("Expected dependency path or null".into())),
    }
}
