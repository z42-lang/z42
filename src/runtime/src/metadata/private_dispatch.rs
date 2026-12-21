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

// Keep unlinked operations out of host resolution. In particular a private
// static, closure or call target must never alias a host slot of the same name.
pub(crate) fn check_body(module: &Module, row: usize) -> Result<(), String> {
    let linkage = module.private.as_ref().ok_or_else(|| "Missing collectible linkage".to_string())?;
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

fn check_function(module: &Module, func: &Function, pending: &mut Vec<usize>) -> Result<(), String> {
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
                VCall(site) if site.method_type_args.is_empty() && !site.method.contains('#') => {}
                Call(site) => {
                    let (row, callee) = module.function_row(&site.func)
                        .ok_or_else(|| format!("Unlinked private call {}", site.func))?;
                    if !callee.is_static || callee.param_count != site.args.len()
                        || declaration_owner_name(&callee.name).and_then(|n| module.type_registry.get(n))
                            .is_some_and(|td| td.cctor_func() == Some(callee.name.as_str()) || !td.type_params().is_empty())
                    {
                        return Err(format!("Unsupported private call {}", site.func));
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
        None => {
            direct = format!("{}.{method}", td.name);
            &direct
        }
    };
    let (row, func) = module.function_row(name).ok_or_else(|| format!("Missing private method {name}"))?;
    if td.cctor_func() == Some(name) || func.is_static || func.param_count != arity + 1 || func.name != name
        || declaration_owner_name(name) != Some(td.name.as_str())
    {
        return Err(format!("Unsupported private method {name}"));
    }
    check_body(module, row)?;
    Ok((row, func))
}
