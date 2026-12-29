//! Declaration identity and slot selection. A caller's import authorizes a
//! contract, not every method of the concrete object supplied by the host.
use super::{Function, Module, declaration_owner_name, private_imports::{PrivateImports, SharedTarget}};
use crate::object::TypeDesc;
use crate::zpkg::{ir, index::type_names::builtin_keyword};

#[derive(Clone, Copy)]
pub(crate) struct Declaration<'a> {
    pub module: &'a Module,
    pub td: &'a TypeDesc,
    /// Closed scalar arguments from the incoming base edge, never the host registry.
    pub arguments: &'a str,
    pub import: Option<&'a SharedTarget>,
}

impl Declaration<'_> {
    pub fn substitute<'b>(&'b self, tag: &'b str) -> &'b str {
        self.td.type_params().iter().position(|p| p == tag)
            .and_then(|index| self.arguments.split(',').nth(index)).map(str::trim).unwrap_or(tag)
    }
}

/// A generic definition can share its layout for closed scalar arguments.
/// Generic statics would need storage keyed by the full instantiation.
fn base_arguments<'a>(name: &'a str, td: &TypeDesc) -> Option<&'a str> {
    if td.type_params().is_empty() { return (name == td.name).then_some(""); }
    let args = name.strip_prefix(&td.name)?.strip_prefix('<')?.strip_suffix('>')?;
    (td.cctor_func().is_none() && td.static_fields().is_empty()
        && args.split(',').count() == td.type_params().len()
        && args.split(',').all(|t| super::private_dispatch::scalar(t.trim()))).then_some(args)
}

/// Layout linking and dispatch must follow the same explicitly imported edge.
/// Callers check exact local declarations first. Never consult the host registry.
pub(super) fn imported_base<'a>(imports: &'a PrivateImports, name: &'a str) -> Option<Declaration<'a>> {
    let key = TypeDesc::erased_definition_name(name).unwrap_or(name);
    let target = imports.type_target(key)?;
    let module = &*target.module;
    let td = module.type_registry.get(key)?;
    let arguments = base_arguments(name, td)?;
    Some(Declaration { td, module, arguments, import: Some(target) })
}

/// Local cycles are bounded by the local declaration count. Imports
/// always point backwards in publication order, so reset only on crossing.
pub(crate) fn lineage<'a>(module: &'a Module, td: &TypeDesc) -> impl Iterator<Item = Declaration<'a>> {
    let first = module.type_registry.get(&td.name).map(|d| &**d)
        .filter(|decl| std::ptr::eq(*decl, td))
        .map(|td| (Declaration { module, td, arguments: "", import: None }, module.type_registry.len()));
    std::iter::successors(first, |(cur, remaining)| {
        let name = cur.td.base_name.as_deref()?;
        if matches!(name, "Std.Object" | "object") { return None; }
        if let Some(td) = cur.module.type_registry.get(name) {
            return (*remaining > 1 && td.type_params().is_empty())
                .then(|| (Declaration { td, arguments: "", ..*cur }, remaining - 1));
        }
        let parent = imported_base(&cur.module.private.as_ref()?.imports, name)?;
        Some((parent, parent.module.type_registry.len()))
    }).map(|(d, _)| d).take_while(|d| d.td.type_params().is_empty() || !d.arguments.is_empty())
}

/// Resolve a class only in the requesting module or its explicit imports.
/// Interfaces and constructed types have separate contract/argument checks.
pub(crate) fn class<'a>(module: &'a Module, name: &str) -> Option<&'a TypeDesc> {
    let scope = module.private.as_ref()?.imports.type_target(name).map_or(module, |t| &*t.module);
    let td = scope.type_registry.get(name)?;
    (td.class_flags & (ir::CLASS_FLAG_INTERFACE | ir::CLASS_FLAG_STRUCT) == 0
        && td.type_params().is_empty()).then_some(td)
}

#[inline]
pub(crate) fn needs_external_dispatch(caller: &Module, td: &TypeDesc, key: &str) -> bool {
    if caller.private.as_ref().is_none_or(|p| p.imports.is_empty()) { return false; }
    if !caller.type_registry.get(&td.name).is_some_and(|local| std::ptr::eq(&**local, td)) { return true; }
    slot(td, key).is_some_and(|name| caller.function_row(name).is_none())
}

pub(crate) fn assignable(actual: &Module, td: &TypeDesc, expected: &TypeDesc) -> bool {
    lineage(actual, td).any(|decl| std::ptr::eq(decl.td, expected))
}

pub(crate) fn valid_scalar_args(func: &Function, args: &[crate::object::Value], base: Option<Declaration<'_>>) -> bool {
    use crate::object::Value;
    func.param_types().len() == args.len() && func.param_types().iter().zip(args).skip(usize::from(!func.is_static)).all(|(ty, value)| {
        let ty = base.as_ref().map_or(&**ty, |decl| decl.substitute(ty));
        matches!((builtin_keyword(ty), value),
            (Some("string"), Value::Str(_) | Value::Null) | (Some("int" | "long"), Value::I64(_))
            | (Some("double"), Value::F64(_)) | (Some("bool"), Value::Bool(_)) | (Some("char"), Value::Char(_)))
    })
}

pub(crate) fn same_scalar(a: &str, b: &str) -> bool {
    (a == "void" && b == "void") || builtin_keyword(a).is_some_and(|k| builtin_keyword(b) == Some(k))
}

pub(crate) fn matches_signature(sig: &ir::IfaceMethodSig, f: &Function) -> bool {
    !sig.is_static && !f.is_static && f.visibility == 0 && f.type_params().is_empty()
        && f.param_count == sig.param_types.len() + 1 && f.param_types().len() == f.param_count
        && same_scalar(&sig.ret_type, &f.ret_type)
        && sig.param_types.iter().zip(&f.param_types()[1..]).all(|(a, b)| same_scalar(a, b))
}

fn compatible(base: BoundCall<'_>, selected: BoundCall<'_>, receiver: &Module, td: &TypeDesc) -> bool {
    let contract = base.function();
    let implementation = selected.function();
    if std::ptr::eq(contract, implementation) { return true; }
    if contract.method_flags & ir::METHOD_FLAG_SEALED != 0 { return false; }
    let projected = declaration_owner_name(&contract.name)
        .and_then(|n| base.owner.module.type_registry.get(n))
        .filter(|owner| !owner.type_params().is_empty())
        .and_then(|owner| lineage(receiver, td).find(|d| std::ptr::eq(d.td, &**owner)));
    let same = |a: &str, b: &str| {
        let a = projected.as_ref().map_or(a, |decl| decl.substitute(a));
        if same_scalar(a, b) { return true; }
        if std::ptr::eq(&*base.owner.module, &*selected.owner.module) { return a == b; }
        class(&base.owner.module, a).zip(class(&selected.owner.module, b))
            .is_some_and(|(x, y)| std::ptr::eq(x, y))
    };
    !implementation.is_static && implementation.type_params().is_empty()
        && contract.visibility == implementation.visibility
        && contract.param_count == implementation.param_count
        && implementation.param_types().len() == implementation.param_count
        && contract.param_types().len() == contract.param_count
        && same(&contract.ret_type, &implementation.ret_type)
        && contract.param_types().iter().zip(implementation.param_types()).skip(1).all(|(a, b)| same(a, b))
}

pub(crate) fn slot<'a>(td: &'a TypeDesc, key: &str) -> Option<&'a str> {
    td.vtable_index.get(key).and_then(|&i| td.vtable.get(i)).map(|(_, name)| name.as_str())
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BoundCall<'a> {
    pub owner: &'a SharedTarget,
    pub row: usize,
}

impl<'a> BoundCall<'a> {
    pub fn function(self) -> &'a Function { &self.owner.module.functions[self.row] }
}

/// Lookup only. A cast must validate the slot without executing its body.
pub(crate) fn instance_method<'a>(
    module: &'a Module, td: &TypeDesc, name: &str,
) -> Result<(Declaration<'a>, usize, &'a Function), String> {
    let owner = declaration_owner_name(name)
        .and_then(|n| lineage(module, td).find(|d| d.td.name == n))
        .ok_or_else(|| format!("Invalid private method owner {name}"))?;
    let (row, func) = owner.module.function_row(name).ok_or_else(|| format!("Missing private method {name}"))?;
    if func.is_static || func.name != name || owner.td.cctor_func() == Some(name)
        || owner.td.own_constructors().iter().any(|n| &**n == name)
    {
        return Err(format!("Unsupported private method {name}"));
    }
    Ok((owner, row, func))
}

impl SharedTarget {
    fn method(&self, td: &TypeDesc, name: &str) -> Option<BoundCall<'_>> {
        let (decl, row, _) = instance_method(&self.module, td, name).ok()?;
        Some(BoundCall { owner: decl.import.unwrap_or(self), row })
    }

    pub fn dispatch<'a>(&'a self, td: &TypeDesc, key: &str, contract: BoundCall<'a>) -> Result<BoundCall<'a>, String> {
        let declared = contract.function();
        if declared.method_flags & ir::METHOD_FLAG_VIRTUAL == 0 { return Ok(contract); }
        for decl in lineage(&self.module, td) {
            let owner = decl.import.unwrap_or(self);
            let selected = slot(decl.td, key).and_then(|name| owner.method(decl.td, name))
                .ok_or_else(|| format!("Missing collectible implementation {key}"))?;
            // A non-virtual member with the same spelling hides the base
            // member. It does not implement the virtual slot.
            if selected.function().method_flags & ir::METHOD_FLAG_VIRTUAL == 0 { continue; }
            if !compatible(contract, selected, &self.module, td) {
                return Err(format!("Incompatible collectible override {key}"));
            }
            return Ok(selected);
        }
        Err(format!("Missing collectible implementation {key}"))
    }

    pub fn bind_virtual<'a>(&'a self, caller: &'a Module, td: &TypeDesc, key: &str) -> Result<BoundCall<'a>, String> {
        let imports = &caller.private.as_ref().ok_or("Missing caller linkage")?.imports;
        let mut result: Option<BoundCall<'_>> = None;
        for decl in lineage(&self.module, td) {
            let Some(target) = imports.type_target(&decl.td.name) else { continue };
            if !std::ptr::eq(&*target.module, decl.module) { continue; }
            let Some(name) = slot(decl.td, key) else { continue };
            let contract = target.method(decl.td, name)
                .ok_or_else(|| format!("Invalid imported slot {key}"))?;
            let declared = contract.function();
            if !super::private_dispatch::shared_signature(&contract.owner.module, declared, declared.param_count) {
                return Err(format!("Unsupported shared declaration {name}"));
            }
            let selected = self.dispatch(td, key, contract)?;
            // VCall has no separate declaring-type token. Multiple imports
            // are safe only when they select the same implementation.
            if result.as_ref().is_some_and(|prev| !std::ptr::eq(prev.function(), selected.function())) {
                return Err(format!("Ambiguous shared declaration for {key}"));
            }
            result = Some(selected);
        }
        result.ok_or_else(|| format!("No bound declaration for {key}"))
    }
}
