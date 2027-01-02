//! Calls into an already bound collectible assembly use its private plans.
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Module, declaration_owner_name, private_dispatch, private_imports::SharedTarget};
use crate::object::Value;
use crate::vm::VmContext;

fn rejected(ctx: &VmContext, module: &Module, class: &str, message: String) -> anyhow::Result<ExecOutcome> {
    let host = ctx.module().map_or(module, |m| m.as_ref());
    Ok(ExecOutcome::Thrown(crate::exec::exception::make_stdlib_exception(ctx, host, class, message)?))
}

pub(crate) fn invoke_virtual(
    ctx: &VmContext, caller: &Module, target: &SharedTarget, method: &str, args: &[Value],
) -> anyhow::Result<ExecOutcome> {
    let Some(Value::Object(obj)) = args.first() else { anyhow::bail!("Missing shared receiver") };
    let call = match target.bind_virtual(caller, obj.type_desc(), method) {
        Ok(call) => call,
        Err(message) => return rejected(ctx, &target.module, "Std.InvalidOperationException", message),
    };
    let target = call.owner;
    let row = call.row;
    let func = &target.module.functions[row];
    if let Err(message) = private_dispatch::check_body(&target.module, row) {
        return rejected(ctx, &target.module, "Std.InvalidOperationException", message);
    }
    if !private_dispatch::shared_signature(&target.module, func, args.len()) {
        return rejected(ctx, &target.module, "Std.InvalidOperationException", format!("Unsupported shared call {method}"));
    }
    // Slot binding already proved the receiver belongs to the implementation's
    // lineage. Do not look it up in the registry a second time.
    execute(ctx, target, row, args)
}

pub(crate) fn invoke(
    ctx: &VmContext, call: crate::metadata::private_binding::BoundCall<'_>,
    guard: &crate::metadata::private_imports::ReceiverGuard, args: &[Value],
) -> anyhow::Result<ExecOutcome> {
    let module = &call.owner.module;
    let func = call.function();
    if !func.is_static {
        if matches!(args.first(), Some(Value::Null)) {
            return rejected(ctx, module, "Std.NullReferenceException", format!("Null receiver for {}", func.name));
        }
        let valid = matches!(args.first(), Some(Value::Object(obj)) if guard.accepts(obj.type_desc().id, || {
            declaration_owner_name(&func.name).and_then(|n| module.type_registry.get(n))
                .is_some_and(|td| ctx.loader().private_assignable(td, obj.type_desc()))
        }));
        if !valid {
            return rejected(ctx, module, "Std.InvalidOperationException", format!("Invalid shared receiver for {}", func.name));
        }
    }
    execute(ctx, call.owner, call.row, args)
}

fn execute(
    ctx: &VmContext, target: &SharedTarget, row: usize, args: &[Value],
) -> anyhow::Result<ExecOutcome> {
    let module = &target.module;
    let func = &module.functions[row];
    let _pins = ctx.heap().pin_all(args.iter().copied());
    use crate::metadata::private_binding::{lineage, valid_scalar_args};
    if !valid_scalar_args(func, args, None) {
        let projected = match args.first() {
            Some(Value::Object(obj)) if !func.is_static => ctx.loader().private_receiver(obj.type_desc()),
            _ => None,
        };
        let valid = projected.as_ref().is_some_and(|receiver| {
            let Value::Object(obj) = args[0] else { return false };
            let owner = declaration_owner_name(&func.name);
            lineage(&receiver.module, obj.type_desc()).any(|base| {
                !base.arguments.is_empty() && std::ptr::eq(base.module, &**module)
                    && Some(base.td.name.as_str()) == owner && valid_scalar_args(func, args, Some(base))
            })
        });
        if !valid {
            return rejected(ctx, module, "Std.InvalidOperationException", format!("Invalid shared argument for {}", func.name));
        }
    }
    if func.is_static {
        let owner = declaration_owner_name(&func.name).ok_or_else(|| anyhow::anyhow!("Missing shared owner"))?;
        if let Err(exc) = ctx.initialization().ensure_private_init(module, owner) {
            return Ok(ExecOutcome::Thrown(exc));
        }
    }
    ctx.core().exec().engines.invoke_private(ctx, target.assembly, module, row, args)
}

/// Construction always publishes a heap instance with the defining type's
/// identity. An escape hint from the caller cannot describe a foreign body.
pub(crate) fn construct(
    ctx: &VmContext, caller: &Module, class: &str, ctor: &str, known: bool, call: &mut [Value],
) -> anyhow::Result<ExecOutcome> {
    use crate::object::{ReflectedTypeKey, TypeArgs};
    let (receiver, args) = call.split_first_mut()
        .ok_or_else(|| anyhow::anyhow!("Missing shared constructor receiver slot"))?;
    let private_dispatch::SharedConstructor { target, class: td, row } = private_dispatch::shared_constructor(caller, class, ctor, args.len(), known)
        .map_err(anyhow::Error::msg)?;
    let mut pins = ctx.exec().scoped_roots();
    for arg in args { pins.pin(*arg); }
    if let Err(exc) = ctx.initialization().ensure_private_construction(&target.module, td) {
        return Ok(ExecOutcome::Thrown(exc));
    }
    let obj = super::obj_new::alloc_default(ctx, td, TypeArgs::empty(), Some(ReflectedTypeKey::Definition(td.id)));
    if matches!(obj, Value::Null) {
        let host = ctx.module().map_or(caller, |m| m.as_ref());
        return Ok(ExecOutcome::Thrown(crate::exec::exception::make_oom_exception(
            ctx, host, format!("cannot allocate `{class}`: heap limit exceeded"),
        )));
    }
    if let Some(row) = row {
        pins.pin(obj);
        *receiver = obj;
        let _sync = ctx.exec().enter_no_suspend();
        match execute(ctx, target, row, call)? {
            ExecOutcome::Returned(_) => {}
            other => return Ok(other),
        }
    }
    Ok(ExecOutcome::Returned(Some(obj)))
}
