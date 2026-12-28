//! Execution of assembly-local code on the caller's VM and heap.
use super::*;
use crate::metadata::{private_dispatch::check_body, private_binding::BoundCall, private_imports::SharedTarget};

fn invalid(message: impl Into<String>) -> BuiltinError {
    BuiltinError::InvalidOperation(message.into())
}

fn module(ctx: &VmContext, assembly: AssemblyId) -> Result<Arc<Module>, BuiltinError> {
    ctx.loader().assembly_module(assembly).ok_or_else(|| invalid("Missing collectible assembly"))
}

pub(super) fn run(
    ctx: &VmContext, assembly: AssemblyId, module: &Arc<Module>, row: usize, args: &[Value], allow_suspend: bool,
) -> Result<Value, BuiltinError> {
    let func = &module.functions[row];
    invoke::invoke_arity_check(&func.name, func.param_count, args.len()).map_err(BuiltinError::from_exception)?;
    for (tag, value) in func.param_types().iter().zip(args).skip(usize::from(!func.is_static)) {
        let Some(td) = crate::metadata::private_binding::class(module, tag) else { continue };
        if !matches!(value, Value::Null)
            && !matches!(value, Value::Object(obj) if ctx.loader().private_assignable(td, obj.type_desc()))
        {
            let actual = match value {
                Value::Object(obj) => ctx.loader().declaration_label(obj.type_desc()),
                _ => "non-object".to_owned(),
            };
            return Err(invalid(format!("Argument belongs to a different declaration of {tag}: expected {}, got {actual}",
                ctx.loader().declaration_label(td))));
        }
    }
    check_body(module, row).map_err(invalid)?;
    let _sync = (!allow_suspend).then(|| ctx.exec().enter_no_suspend());
    if let Some(owner) = declaration_owner_name(&func.name).filter(|_| func.is_static) {
        ctx.initialization().ensure_private_init(module, owner).map_err(BuiltinError::Thrown)?;
    }
    let outcome = ctx.core().exec().engines.invoke_private(ctx, assembly, module, row, args)
        .map_err(BuiltinError::from_exception)?;
    if allow_suspend && matches!(outcome, crate::exec::outcome::ExecOutcome::Suspended) {
        return Ok(Value::Null);
    }
    invoke::synchronous_result(ctx, outcome, &func.name)
}

pub(super) fn call(
    ctx: &VmContext, member: &Value, assembly: AssemblyId, declaration: &MethodDeclarationKey,
    args: &[Value], allow_suspend: bool,
) -> Result<Value, BuiltinError> {
    let mut pins = ctx.heap().pinned_roots();
    pins.pin(*member);
    let module = module(ctx, assembly)?;
    let name = declaration_name(ctx, declaration, assembly).ok_or_else(|| invalid("Missing declaration"))?;
    let (row, func) = module.function_row(&name).ok_or_else(|| invalid("Missing private method"))?;
    let owner = declaration_owner_name(&name).and_then(|n| module.type_registry.get(n));
    if owner.is_some_and(|td| td.cctor_func() == Some(func.name.as_str()) || (func.is_static && !td.type_params().is_empty())) {
        return Err(invalid("Unsupported collectible declaring type"));
    }
    if let Some(owner) = owner.filter(|_| !func.is_static) {
        let Some(Value::Object(receiver)) = args.first() else {
            return Err(invalid("Missing collectible receiver"));
        };
        let actual = receiver.type_desc();
        if std::ptr::eq(actual, &**owner) && !owner.type_params().is_empty() {
            return Err(invalid("Open generic receiver"));
        }
        if !std::ptr::eq(actual, &**owner) {
            let target = ctx.loader().private_derived(owner, actual)
                .ok_or_else(|| invalid(format!("Receiver belongs to a different declaration: expected {}, got {}",
                    ctx.loader().declaration_label(owner), ctx.loader().declaration_label(actual))))?;
            if !owner.type_params().is_empty() {
                use crate::metadata::private_binding::{lineage, valid_scalar_args};
                let base = lineage(&target.module, actual).find(|d| std::ptr::eq(d.td, &**owner))
                    .ok_or_else(|| invalid("Missing generic base"))?;
                let projected = projected_declaring_type(ctx, member).ok_or_else(|| invalid("Open generic receiver"))?;
                pins.pin(projected);
                let ty = make_type_object(ctx, target.module.type_registry[&actual.name].clone());
                pins.pin(ty);
                super::super::assemblyloadcontext::set_type_asm_id(&ty, target.assembly);
                if !type_query::type_is_assignable_from(ctx, &projected, &ty)
                    || !valid_scalar_args(func, args, Some(base))
                {
                    return Err(invalid("Incompatible generic receiver or arguments"));
                }
            }
            let slot = TypeDesc::derive_simple_method_name(&owner.name, &name);
            let owner = SharedTarget { assembly, module };
            let contract = BoundCall { owner: &owner, row };
            let call = target.dispatch(actual, slot, contract).map_err(invalid)?;
            return run(ctx, call.owner.assembly, &call.owner.module, call.row, args, allow_suspend);
        }
    }
    run(ctx, assembly, &module, row, args, allow_suspend)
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
        run(ctx, assembly, &module, row, &call, false)?;
    }
    Ok(obj)
}
