//! Collectible method validation shared by reflection and private dispatch.
use super::{Function, Module, private_binding::{instance_method, lineage, slot}};
use crate::object::TypeDesc;
use crate::zpkg::{Instruction, Terminator, ir};

/// Link the standard yield operation without admitting general host calls.
/// Preserve the instruction position so live-register and debug maps agree.
pub(crate) fn link_yield(module: &mut Module, imports: &super::private_imports::PrivateImports) {
    const YIELD: &str = "Std.Threading.Task.Yield$0";
    if module.type_registry.contains_key("Std.Threading.Task") || imports.type_target("Std.Threading.Task").is_some()
        || module.function_row(YIELD).is_some() { return; }
    let is_yield = |op: &Instruction| matches!(op, Instruction::Call(site)
        if &*site.func == YIELD && site.args.is_empty() && site.method_type_args.is_empty());
    for function in &mut module.functions {
        if !function.body().blocks.iter().flat_map(|b| &b.instructions).any(is_yield) { continue; }
        for op in function.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
            if !is_yield(op) { continue; }
            let Instruction::Call(site) = op else { unreachable!() };
            *op = Instruction::Builtin(Box::new(ir::BuiltinInsn {
                dst: site.dst, name: "__async_yield".into(), args: Box::new([]),
            }));
        }
        function.prepare();
    }
}

/// Find the owner portion of a function name. The owner's arity suffix and
/// dots in its type arguments are part of the owner.
pub(crate) fn declaration_owner_name(qualified: &str) -> Option<&str> {
    let mut depth = 0;
    let mut separator = None;
    for (offset, ch) in qualified.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => depth -= 1,
            '.' if depth == 0 => separator = Some(offset),
            '$' if depth == 0 => {
                let suffix = &qualified[offset + 1..];
                let arity = suffix.trim_start_matches(|ch: char| ch.is_ascii_digit());
                if arity.is_empty() || arity.starts_with('$') { break; }
            }
            _ => {}
        }
    }
    separator.map(|offset| &qualified[..offset])
}


pub(crate) fn constructible(module: &Module, td: &TypeDesc) -> bool {
    if td.class_flags & ir::CLASS_FLAG_ABSTRACT != 0 { return false; }
    let mut child: Option<&TypeDesc> = None;
    for entry in lineage(module, td) {
        let decl = entry.td;
        if !decl.id.is_resolved() || super::statics::is_module_pseudo_type(&decl.name)
            || decl.class_flags & (ir::CLASS_FLAG_INTERFACE | ir::CLASS_FLAG_STRUCT
                | ir::CLASS_FLAG_DELEGATE | ir::CLASS_FLAG_HAS_INLINE_STRUCT) != 0
        {
            return false;
        }
        if let Some(child) = child {
            if decl.class_flags & ir::CLASS_FLAG_SEALED != 0
                || (child.own_constructors().is_empty() && !decl.own_constructors().is_empty())
            {
                return false;
            }
        }
        if matches!(decl.base_name.as_deref(), None | Some("Std.Object" | "object")) { return true; }
        child = Some(decl);
    }
    false
}

fn base_constructor(module: &Module, caller: &Function, callee: &Function) -> bool {
    let Some(td) = declaration_owner_name(&caller.name).and_then(|name| module.type_registry.get(name))
        else { return false };
    td.own_constructors().iter().any(|name| **name == caller.name)
        && lineage(module, td).nth(1).is_some_and(|base| {
            base.td.own_constructors().iter().any(|name| **name == callee.name)
                && (base.import.is_none() || callee.param_types().iter().skip(1)
                    .all(|ty| scalar(base.substitute(ty))))
        })
}

pub(super) fn scalar(ty: &str) -> bool {
    matches!(crate::zpkg::index::type_names::builtin_keyword(ty),
        Some("string" | "int" | "long" | "bool" | "double" | "char"))
}

fn shared_parameters(callee: &Function, argc: usize) -> bool {
    let start = usize::from(!callee.is_static);
    callee.visibility == 0 && callee.type_params().is_empty() && callee.param_count == argc
        && callee.param_types().len() == argc && argc >= start
        && callee.param_types()[start..].iter().all(|t| scalar(t))
}

pub(crate) struct SharedConstructor<'a> {
    pub target: &'a super::private_imports::SharedTarget,
    pub class: &'a std::sync::Arc<TypeDesc>,
    pub row: Option<usize>,
}

/// A missing constructor is legal only if neither side declares one. Never
/// fall back to a same-named class or constructor in the host.
pub(crate) fn shared_constructor<'a>(
    caller: &'a Module, class: &str, ctor: &str, argc: usize, known: bool,
) -> Result<SharedConstructor<'a>, String> {
    let target = caller.private.as_ref().and_then(|p| p.imports.type_target(class))
        .ok_or_else(|| format!("Unlinked private allocation {class}"))?;
    let td = target.module.type_registry.get(class)
        .filter(|td| td.visibility == 0 && constructible(&target.module, td))
        .ok_or_else(|| format!("Unsupported shared class {class}"))?;
    if !known && argc == 0 && td.own_constructors().is_empty() {
        return Ok(SharedConstructor { target, class: td, row: None });
    }
    let (row, _) = target.module.function_row(ctor).filter(|(_, f)| {
        !f.is_static && f.name == ctor && declaration_owner_name(ctor) == Some(class)
            && td.own_constructors().iter().any(|name| &**name == ctor)
            && shared_parameters(f, argc + 1)
    }).ok_or_else(|| format!("Missing or incompatible shared constructor {ctor}"))?;
    Ok(SharedConstructor { target, class: td, row: Some(row) })
}

// The physical signature of an instance method includes its receiver.
// It is checked against the bound descriptor, never as a scalar argument.
pub(crate) fn shared_signature(module: &Module, callee: &Function, argc: usize) -> bool {
    let Some(td) = declaration_owner_name(&callee.name).and_then(|owner| module.type_registry.get(owner))
        else { return false };
    shared_parameters(callee, argc) && (scalar(&callee.ret_type) || callee.ret_type == "void")
        && td.visibility == 0 && td.type_params().is_empty()
        && td.cctor_func() != Some(callee.name.as_str())
        && !td.own_constructors().iter().any(|name| **name == callee.name)
}

// Keep unlinked operations out of host resolution. In particular a private
// static, closure or call target must never alias a host slot of the same name.
pub(crate) fn check_body(module: &Module, row: usize) -> Result<(), String> {
    let linkage = module.private.as_ref().ok_or_else(|| "Missing collectible linkage".to_string())?;
    if linkage.checked.lock().contains(&row) { return Ok(()); }
    let mut pending = vec![(module, row)];
    let mut seen = std::collections::HashSet::new();
    let mut validated = Vec::new();
    while let Some((owner, row)) = pending.pop() {
        if !seen.insert((std::ptr::from_ref(owner), row)) { continue; }
        check_function(owner, &owner.functions[row], &mut pending)?;
        validated.push((owner, row));
    }
    // Publish only after all reachable bodies, including imported callees,
    // have passed. Row numbers are meaningful only within their module.
    for (owner, row) in validated {
        owner.private.as_ref().unwrap().checked.lock().insert(row);
    }
    Ok(())
}

fn check_function<'a>(module: &'a Module, func: &Function, pending: &mut Vec<(&'a Module, usize)>) -> Result<(), String> {
    use Instruction::*;
    let ir = func.body();
    if ir.blocks.is_empty() || !ir.type_params().is_empty()
        || ir.method_flags & (ir::METHOD_FLAG_ABSTRACT | ir::METHOD_FLAG_SRET) != 0
    {
        return Err(format!("Unsupported collectible method {}", ir.name));
    }
    for block in &ir.blocks {
        for op in &block.instructions {
            match op {
                StaticGet(site) if module.private.as_ref().and_then(|p| p.read(&site.field)).is_some()
                    || is_host_stdlib_symbol(module, &site.field) => {}
                StaticSet(site) if module.private.as_ref().and_then(|p| p.read(&site.field)).is_some() => {}
                IsInstance(site) if super::private_binding::class(module, &site.class_name).is_some()
                    || is_host_stdlib_symbol(module, &site.class_name) => {}
                AsCast(site) if super::private_binding::class(module, &site.class_name).is_some()
                    || is_host_stdlib_symbol(module, &site.class_name) => {}
                VCall(site) if site.method_type_args.is_empty() => {
                    if let Some((interface, member)) = site.method.rsplit_once('#') {
                        if !is_host_stdlib_symbol(module, interface) {
                            check_interface_slot(module, interface, member, site.args.len())?;
                        }
                    }
                }
                ObjNew(site) if is_host_stdlib_symbol(module, &site.class_name) => {}
                ObjNew(site) if site.type_args.is_empty() => {
                    let ctor = shared_constructor(module, &site.class_name, &site.ctor_name,
                        site.args.len(), site.ctor_known)?;
                    if let Some(row) = ctor.row { pending.push((&ctor.target.module, row)); }
                }
                Builtin(site) if &*site.name == "__async_yield" && site.args.is_empty() => {}
                Builtin(site) if &*site.name == "__async_suspend" && site.args.len() == 1 => {}
                Builtin(site) if is_allowed_native_mem_builtin(&site.name, site.args.len()) => {}
                Call(site) => {
                    if let Some((call, _)) = module.private_call(&site.func)? {
                        let target = call.owner;
                        let callee = call.function();
                        let base_ctor = !callee.is_static && site.args.first() == Some(&0)
                            && base_constructor(module, func, callee)
                            && callee.visibility == 0 && callee.type_params().is_empty()
                            && callee.param_count == site.args.len()
                            && callee.param_types().len() == callee.param_count;
                        if !site.method_type_args.is_empty() || callee.name != *site.func
                            || !(base_ctor || shared_signature(&target.module, callee, site.args.len()))
                        {
                            return Err(format!("Unsupported shared call {}", site.func));
                        }
                        pending.push((&target.module, call.row));
                        continue;
                    }
                    if let Some((row, callee)) = module.function_row(&site.func) {
                        let base_ctor = !callee.is_static && site.args.first() == Some(&0)
                            && site.method_type_args.is_empty() && base_constructor(module, func, callee);
                        if (!callee.is_static && !base_ctor) || callee.param_count != site.args.len()
                            || declaration_owner_name(&callee.name).and_then(|n| module.type_registry.get(n))
                                .is_some_and(|td| td.cctor_func() == Some(callee.name.as_str()) || !td.type_params().is_empty())
                        {
                            return Err(format!("Unsupported private call {}", site.func));
                        }
                        pending.push((module, row));
                        continue;
                    }
                    if is_host_stdlib_symbol(module, &site.func) {
                        continue;
                    }
                    return Err(format!("Unlinked private call {}", site.func));
                }
                ArrayNew(site) if is_allowed_private_array_elem(&site.element_type) => {}
                ArrayNewLit(site) if is_allowed_private_array_elem(&site.element_type) => {}
                ConstStr { .. } | ConstI32 { .. } | ConstI64 { .. } | ConstF64 { .. }
                | ConstBool { .. } | ConstChar { .. } | ConstNull { .. } | Copy { .. }
                | Add { .. } | Sub { .. } | Mul { .. } | Div { .. } | Rem { .. }
                | And { .. } | Or { .. } | Not { .. } | Neg { .. } | BitAnd { .. }
                | BitOr { .. } | BitXor { .. } | BitNot { .. } | Shl { .. } | Shr { .. }
                | Eq { .. } | Ne { .. } | Lt { .. } | Le { .. } | Gt { .. } | Ge { .. }
                | Convert { .. } | StrConcat { .. } | ToStr { .. }
                | LoadLocalAddr { .. } | LoadElemAddr { .. } | LoadFieldAddr(_)
                | StructCopy { .. } | StructCopyDynamic { .. }
                | FieldGet(_) | FieldSet(_)
                | ArrayGet { .. } | ArraySet { .. } | ArrayLen { .. } => {}
                _ => return Err(format!("{} needs unsupported collectible linkage: {op:?}", func.name)),
            }
        }
        if !matches!(block.terminator, Terminator::Ret { .. } | Terminator::Br { .. }
            | Terminator::BrCond { .. } | Terminator::Throw { .. })
        {
            return Err("Unsupported collectible control flow".into());
        }
    }
    Ok(())
}

/// Resolve the declaration locally once, when checking the calling body.
/// Generic arguments stay in the dispatch key even when the contract is
/// described by its generic definition.
fn check_interface_slot(module: &Module, interface: &str, member: &str, arity: usize) -> Result<(), String> {
    let args = crate::object::type_args_from_name(interface);
    let definition = TypeDesc::erased_definition_name(interface).unwrap_or(interface);
    let valid = module.type_registry.get(definition).is_some_and(|td| {
        td.class_flags & ir::CLASS_FLAG_INTERFACE != 0
            && td.type_params().len() == args.len()
            // Exact slot keys use short nominal names (e.g. Worker). Open
            // calls use an erased key or a caller-dependent marker instead.
            && !crate::zpkg::index::type_param_markers::has_markers(interface)
            && td.iface_methods().iter().any(|sig| {
                !sig.is_static && sig.name == member && sig.param_types.len() == arity
            })
    });
    if !valid {
        return Err(format!("Unlinked private interface slot {interface}#{member}"));
    }
    Ok(())
}

/// No host table fallback. A method spelling alone cannot establish ownership.
pub(crate) fn instance_target<'m>(
    module: &'m Module, td: &TypeDesc, method: &str, arity: usize,
) -> Result<(usize, &'m Function), String> {
    let direct;
    let name = match slot(td, method) {
        Some(target) => target,
        None if method.contains('#') => return Err(format!("Missing private interface slot {method}")),
        None => {
            direct = format!("{}.{method}", td.name);
            &direct
        }
    };
    let (owner, row, func) = instance_method(module, td, name)?;
    if owner.import.is_some() || func.param_count != arity + 1 {
        return Err(format!("Unsupported private method {name}"));
    }
    check_body(module, row)?;
    Ok((row, func))
}

/// Off-heap `extern` field / `Ptr<T>` / `NativeMarshal` handle primitives never
/// resolve host symbols or leak host object references, so collectible ALC code
/// may execute them directly (including via per-assembly Cranelift JIT).
fn is_allowed_native_mem_builtin(name: &str, argc: usize) -> bool {
    match name {
        "__native_read_i8" | "__native_read_u8" | "__native_read_i16" | "__native_read_u16"
        | "__native_read_i32" | "__native_read_u32" | "__native_read_i64" | "__native_read_u64"
        | "__native_read_f32" | "__native_read_f64" | "__native_read_bool" | "__native_read_char" => {
            argc == 2
        }
        "__native_write_i8" | "__native_write_u8" | "__native_write_i16" | "__native_write_u16"
        | "__native_write_i32" | "__native_write_u32" | "__native_write_i64" | "__native_write_u64"
        | "__native_write_f32" | "__native_write_f64" | "__native_write_bool" | "__native_write_char"
        | "__native_read_struct_into" | "__native_write_struct" => argc == 3,
        "__native_marshal_get_handle" | "__native_marshal_has_handle"
        | "__pin_root" | "__pin_addr" | "__pin_release" => argc == 1,
        "__native_marshal_set_handle" => argc == 2,
        _ => false,
    }
}

/// Collectible ALC arrays with empty or primitive element tags never resolve
/// host class descriptors and cannot alias host types across contexts.
fn is_allowed_private_array_elem(elem: &str) -> bool {
    elem.is_empty() || scalar(elem)
}

/// Shared framework (`Std.*`) symbols resolve against the resident `Default`
/// load context (mirroring .NET's `System.*` fallback) as long as the collectible
/// module or its explicit imports do not declare a shadowing symbol.
pub(crate) fn is_host_stdlib_symbol(module: &Module, symbol: &str) -> bool {
    if !symbol.starts_with("Std.") {
        return false;
    }
    let owner = declaration_owner_name(symbol).unwrap_or(symbol);
    let erased = TypeDesc::erased_definition_name(owner).unwrap_or(owner);
    if module.type_registry.contains_key(owner)
        || module.type_registry.contains_key(erased)
        || module.function_row(symbol).is_some()
    {
        return false;
    }
    if let Some(private) = &module.private {
        if private.imports.type_target(owner).is_some()
            || private.imports.type_target(erased).is_some()
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
#[path = "private_dispatch_tests.rs"]
mod tests;
