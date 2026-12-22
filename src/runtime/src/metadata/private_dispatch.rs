//! Collectible method validation shared by reflection and private dispatch.
use super::{Function, Module};
use crate::object::TypeDesc;
use crate::zpkg::{Instruction, Terminator, ir};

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

/// Start with the actual descriptor, never with a same-named declaration
/// from another assembly. Only follow base links resolved in this module.
pub(crate) fn lineage<'a>(module: &'a Module, td: &'a TypeDesc) -> impl Iterator<Item = &'a TypeDesc> {
    let first = module.type_registry.get(&td.name).map(|d| &**d)
        .filter(|decl| std::ptr::eq(*decl, td));
    std::iter::successors(first, move |current| {
        let name = current.base_name.as_deref()?;
        // A private registry omits Std.Object, so even merged local links can carry base_unmerged.
        if matches!(name, "Std.Object" | "object") { return None; }
        module.type_registry.get(name).map(|d| &**d)
    }).take(module.type_registry.len()).take_while(|decl| decl.type_params().is_empty())
}

pub(crate) fn constructible(module: &Module, td: &TypeDesc) -> bool {
    if td.class_flags & ir::CLASS_FLAG_ABSTRACT != 0 { return false; }
    let mut child: Option<&TypeDesc> = None;
    for decl in lineage(module, td) {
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
            base.own_constructors().iter().any(|name| **name == callee.name)
        })
}

fn scalar(ty: &str) -> bool {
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
    if func.blocks.is_empty() || !func.type_params().is_empty()
        || func.method_flags & (ir::METHOD_FLAG_ABSTRACT | ir::METHOD_FLAG_SRET) != 0
    {
        return Err(format!("Unsupported collectible method {}", func.name));
    }
    for block in &func.blocks {
        for op in &block.instructions {
            match op {
                StaticGet(site) if module.private.as_ref().and_then(|p| p.read(&site.field)).is_some() => {}
                StaticSet(site) if module.private.as_ref().and_then(|p| p.read(&site.field)).is_some() => {}
                VCall(site) if site.method_type_args.is_empty() => {
                    if let Some((interface, member)) = site.method.rsplit_once('#') {
                        check_interface_slot(module, interface, member, site.args.len())?;
                    }
                }
                ObjNew(site) if site.type_args.is_empty() => {
                    let ctor = shared_constructor(module, &site.class_name, &site.ctor_name,
                        site.args.len(), site.ctor_known)?;
                    if let Some(row) = ctor.row { pending.push((&ctor.target.module, row)); }
                }
                Call(site) => {
                    if let Some(target) = module.private.as_ref().and_then(|p| p.imports.target(&site.func)) {
                        let (row, callee) = target.module.function_row(&site.func)
                            .ok_or_else(|| format!("Missing shared method {}", site.func))?;
                        if !site.method_type_args.is_empty() || callee.name != *site.func
                            || !shared_signature(&target.module, callee, site.args.len())
                        {
                            return Err(format!("Unsupported shared call {}", site.func));
                        }
                        pending.push((&target.module, row));
                        continue;
                    }
                    let (row, callee) = module.function_row(&site.func)
                        .ok_or_else(|| format!("Unlinked private call {}", site.func))?;
                    let base_ctor = !callee.is_static && site.args.first() == Some(&0)
                        && site.method_type_args.is_empty() && base_constructor(module, func, callee);
                    if (!callee.is_static && !base_ctor) || callee.param_count != site.args.len()
                        || declaration_owner_name(&callee.name).and_then(|n| module.type_registry.get(n))
                            .is_some_and(|td| td.cctor_func() == Some(callee.name.as_str()) || !td.type_params().is_empty())
                    {
                        return Err(format!("Unsupported private call {}", site.func));
                    }
                    pending.push((module, row));
                }
                ConstStr { .. } | ConstI32 { .. } | ConstI64 { .. } | ConstF64 { .. }
                | ConstBool { .. } | ConstChar { .. } | ConstNull { .. } | Copy { .. }
                | Add { .. } | Sub { .. } | Mul { .. } | Div { .. } | Rem { .. }
                | And { .. } | Or { .. } | Not { .. } | Neg { .. } | BitAnd { .. }
                | BitOr { .. } | BitXor { .. } | BitNot { .. } | Shl { .. } | Shr { .. }
                | Eq { .. } | Ne { .. } | Lt { .. } | Le { .. } | Gt { .. } | Ge { .. }
                | Convert { .. } | StrConcat { .. } | FieldGet(_) | FieldSet(_)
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
    if !module.type_registry.get(&td.name).is_some_and(|decl| std::ptr::eq(&**decl, td))
        || !td.type_params().is_empty()
    {
        return Err(format!("Invalid collectible receiver for {method}"));
    }
    let direct;
    let name = match td.vtable_index.get(method).and_then(|&slot| td.vtable.get(slot)) {
        Some((_, target)) => target.as_str(),
        None if method.contains('#') => return Err(format!("Missing private interface slot {method}")),
        None => {
            direct = format!("{}.{method}", td.name);
            &direct
        }
    };
    let (row, func) = module.function_row(name).ok_or_else(|| format!("Missing private method {name}"))?;
    let owner = declaration_owner_name(name)
        .and_then(|n| lineage(module, td).find(|d| d.name == n))
        .ok_or_else(|| format!("Invalid private method owner {name}"))?;
    if owner.cctor_func() == Some(name) || func.is_static || func.param_count != arity + 1 || func.name != name
        || owner.own_constructors().iter().any(|key| &**key == name)
    {
        return Err(format!("Unsupported private method {name}"));
    }
    check_body(module, row)?;
    Ok((row, func))
}
