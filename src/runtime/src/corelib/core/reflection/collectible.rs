//! Synchronous execution of assembly-local code on the caller's VM and heap.
use super::*;
use crate::zpkg::{Instruction, Terminator, ir};

fn invalid(message: impl Into<String>) -> BuiltinError {
    BuiltinError::InvalidOperation(message.into())
}

fn module(ctx: &VmContext, assembly: AssemblyId) -> Result<Arc<Module>, BuiltinError> {
    ctx.loader().assembly_module(assembly).ok_or_else(|| invalid("Missing collectible assembly"))
}

// Keep unlinked operations out of host resolution. In particular a private
// static, closure or call target must never alias a host slot of the same name.
pub(super) fn check_body(module: &Module, row: usize) -> Result<(), BuiltinError> {
    let linkage = module.private.as_ref().ok_or_else(|| invalid("Missing collectible linkage"))?;
    if linkage.checked.lock().contains(&row) { return Ok(()); }
    let mut pending = vec![row];
    let mut seen = std::collections::HashSet::new();
    while let Some(row) = pending.pop() {
        if !seen.insert(row) { continue; }
        check_function(module, &module.functions[row], &mut pending)?;
    }
    linkage.checked.lock().extend(seen);
    Ok(())
}

fn check_function(module: &Module, func: &Function, pending: &mut Vec<usize>) -> Result<(), BuiltinError> {
    use Instruction::*;
    if func.blocks.is_empty() || !func.type_params().is_empty()
        || func.method_flags & (ir::METHOD_FLAG_ABSTRACT | ir::METHOD_FLAG_SRET) != 0
    {
        return Err(invalid(format!("Unsupported collectible method {}", func.name)));
    }
    for block in &func.blocks {
        for op in &block.instructions {
            match op {
                StaticGet(site) if module.private.as_ref().and_then(|p| p.read(&site.field)).is_some() => {}
                StaticSet(site) if module.private.as_ref().and_then(|p| p.read(&site.field)).is_some() => {}
                VCall(site) if site.method.as_ref() == "ToString" && site.args.is_empty() && site.method_type_args.is_empty() => {}
                Call(site) => {
                    let (row, callee) = module.function_row(&site.func)
                        .ok_or_else(|| invalid(format!("Unlinked private call {}", site.func)))?;
                    if !callee.is_static || callee.param_count != site.args.len()
                        || declaration_owner_name(&callee.name).and_then(|n| module.type_registry.get(n))
                            .is_some_and(|td| td.cctor_func().is_some() || !td.type_params().is_empty())
                    {
                        return Err(invalid(format!("Unsupported private call {}", site.func)));
                    }
                    pending.push(row);
                }
                ConstStr { .. } | ConstI32 { .. } | ConstI64 { .. } | ConstF64 { .. }
                | ConstBool { .. } | ConstChar { .. } | ConstNull { .. } | Copy { .. }
                | Add { .. } | Sub { .. } | Mul { .. } | Div { .. } | Rem { .. }
                | And { .. } | Or { .. } | Not { .. } | Neg { .. } | BitAnd { .. }
                | BitOr { .. } | BitXor { .. } | BitNot { .. } | Shl { .. } | Shr { .. }
                | Eq { .. } | Ne { .. } | Lt { .. } | Le { .. } | Gt { .. } | Ge { .. }
                | Convert { .. } | StrConcat { .. } | FieldGet(_) | FieldSet(_)
                | ArrayGet { .. } | ArraySet { .. } | ArrayLen { .. } => {}
                _ => return Err(invalid(format!("{} needs unsupported collectible linkage: {op:?}", func.name))),
            }
        }
        if !matches!(block.terminator, Terminator::Ret { .. } | Terminator::Br { .. }
            | Terminator::BrCond { .. } | Terminator::Throw { .. })
        {
            return Err(invalid("Unsupported collectible control flow"));
        }
    }
    Ok(())
}

pub(super) fn run(
    ctx: &VmContext, assembly: AssemblyId, module: &Arc<Module>, row: usize, args: &[Value],
) -> Result<Value, BuiltinError> {
    let func = &module.functions[row];
    invoke::invoke_arity_check(&func.name, func.param_count, args.len()).map_err(BuiltinError::from_exception)?;
    check_body(module, row)?;
    let _sync = ctx.exec().enter_no_suspend();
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
    if owner.is_some_and(|td| td.cctor_func().is_some() || !td.type_params().is_empty()) {
        return Err(invalid("Unsupported collectible declaring type"));
    }
    if owner.is_some() && !func.is_static {
        let Some(Value::Object(receiver)) = args.first() else {
            return Err(invalid("Missing collectible receiver"));
        };
        if !owner.is_some_and(|td| std::ptr::eq(&**td, receiver.type_desc())) {
            return Err(invalid("Receiver belongs to a different declaration"));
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
    if !module.type_registry.get(&td.name).is_some_and(|decl| Arc::ptr_eq(decl, &td))
        || !td.id.is_resolved() || !td.type_params().is_empty() || td.cctor_func().is_some()
        || td.base_name.as_deref().is_some_and(|base| base != STD_OBJECT && base != "object")
        || td.class_flags & (ir::CLASS_FLAG_ABSTRACT | ir::CLASS_FLAG_INTERFACE
            | ir::CLASS_FLAG_STRUCT | ir::CLASS_FLAG_DELEGATE | ir::CLASS_FLAG_HAS_INLINE_STRUCT) != 0
    {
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
    let key = ReflectedTypeKey::Definition(td.id);
    let obj = invoke::alloc_default(ctx, &td, crate::object::TypeArgs::empty(), Some(key));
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
