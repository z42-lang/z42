//! Synchronous execution of assembly-local code on the caller's VM and heap.
use super::*;
use crate::metadata::{private_dispatch::check_body, private_binding::BoundCall, private_imports::SharedTarget};

fn invalid(message: impl Into<String>) -> BuiltinError {
    BuiltinError::InvalidOperation(message.into())
}

fn module(ctx: &VmContext, assembly: AssemblyId) -> Result<Arc<Module>, BuiltinError> {
    ctx.loader().assembly_module(assembly).ok_or_else(|| invalid("Missing collectible assembly"))
}

pub(super) fn run(
    ctx: &VmContext, assembly: AssemblyId, module: &Arc<Module>, row: usize, args: &[Value],
) -> Result<Value, BuiltinError> {
    let func = &module.functions[row];
    invoke::invoke_arity_check(&func.name, func.param_count, args.len()).map_err(BuiltinError::from_exception)?;
    for (tag, value) in func.param_types().iter().zip(args).skip(usize::from(!func.is_static)) {
        let Some(td) = crate::metadata::private_binding::class(module, tag) else { continue };
        if !matches!(value, Value::Null)
            && !matches!(value, Value::Object(obj) if ctx.loader().private_assignable(td, obj.type_desc()))
        {
            return Err(invalid(format!("Argument belongs to a different declaration of {tag}")));
        }
    }
    check_body(module, row).map_err(invalid)?;
    let _sync = ctx.exec().enter_no_suspend();
    if let Some(owner) = declaration_owner_name(&func.name).filter(|_| func.is_static) {
        ctx.initialization().ensure_private_init(module, owner).map_err(BuiltinError::Thrown)?;
    }
    let outcome = ctx.core().exec().engines.invoke_private(ctx, assembly, module, row, args)
        .map_err(BuiltinError::from_exception)?;
    invoke::synchronous_result(ctx, outcome, &func.name)
}

pub(super) fn call(
    ctx: &VmContext, member: &Value, assembly: AssemblyId, declaration: &MethodDeclarationKey,
    args: &[Value],
) -> Result<Value, BuiltinError> {
    let mut pins = ctx.heap().pinned_roots();
    pins.pin(*member);
    let module = module(ctx, assembly)?;
    let name = declaration_name(ctx, declaration, assembly).ok_or_else(|| invalid("Missing declaration"))?;
    let (row, func) = module.function_row(&name).ok_or_else(|| invalid("Missing private method"))?;
    let owner = declaration_owner_name(&name).and_then(|n| module.type_registry.get(n));
    if owner.is_some_and(|td| td.cctor_func() == Some(func.name.as_str()) || !td.type_params().is_empty()) {
        return Err(invalid("Unsupported collectible declaring type"));
    }
    if let Some(owner) = owner.filter(|_| !func.is_static) {
        let Some(Value::Object(receiver)) = args.first() else {
            return Err(invalid("Missing collectible receiver"));
        };
        let actual = receiver.type_desc();
        if !ctx.loader().private_assignable(owner, actual) {
            return Err(invalid("Receiver belongs to a different declaration"));
        }
        if !std::ptr::eq(actual, &**owner) && func.method_flags & crate::zpkg::ir::METHOD_FLAG_VIRTUAL != 0 {
            let target = ctx.loader().private_receiver(actual).ok_or_else(|| invalid("Missing receiver assembly"))?;
            let slot = TypeDesc::derive_simple_method_name(&owner.name, &name);
            let contract = BoundCall { owner: SharedTarget { assembly, module }, row };
            let call = target.dispatch(actual, slot, contract).map_err(invalid)?;
            return run(ctx, call.owner.assembly, &call.owner.module, call.row, args);
        }
    }
    run(ctx, assembly, &module, row, args)
}

pub(super) fn construct(
    ctx: &VmContext, handle: &Value, assembly: AssemblyId, td: Arc<TypeDesc>,
    constructor: Option<&MethodDeclarationKey>, args: &[Value],
) -> Result<Value, BuiltinError> {
    let mut pins = ctx.heap().pinned_roots();
    pins.pin(*handle);
    let module = module(ctx, assembly)?;
    if !crate::metadata::private_dispatch::constructible(&module, &td) {
        return Err(invalid(format!("Unsupported collectible class {}", td.name)));
    }
    let ctors = td.own_constructors();
    let selected = if let Some(key) = constructor {
        let name = declaration_name(ctx, key, assembly).ok_or_else(|| invalid("Missing constructor"))?;
        ctors.iter().find(|n| ***n == *name)
    } else {
        ctors.iter().find(|n| module.function_row(n).is_some_and(|(_, f)| f.param_count == 1))
    };
    let row = match selected {
        Some(name) => {
            let (row, f) = module.function_row(name).ok_or_else(|| invalid("Missing constructor body"))?;
            if f.is_static || f.visibility != 0 { return Err(invalid("Expected a public instance constructor")); }
            Some(row)
        }
        None if ctors.is_empty() && constructor.is_none() => None,
        None => return Err(invalid("No matching collectible constructor")),
    };
    ctx.initialization().ensure_private_construction(&module, &td).map_err(BuiltinError::Thrown)?;
    let key = ReflectedTypeKey::Definition(td.id);
    let obj = crate::exec::ops::obj_new::alloc_default(ctx, &td, crate::object::TypeArgs::empty(), Some(key));
    if matches!(obj, Value::Null) { return Err(invalid("Private instance allocation failed")); }
    pins.pin(obj);
    if let Some(row) = row {
        let mut call = Vec::with_capacity(args.len() + 1);
        call.push(obj);
        call.extend_from_slice(args);
        run(ctx, assembly, &module, row, &call)?;
    }
    Ok(obj)
}
