//! Type descriptor assembly and registry constraint validation.
mod declared_methods;
mod registry;
mod inheritance;
mod embedded_unions;
mod constraints;
pub(crate) use registry::{build_package_type_registry, link_private_bases};
pub(crate) use inheritance::{
    try_fixup_inheritance_after_publication, try_fixup_inheritance_with_erased_bases,
    unconverged_type_names,
};
#[cfg(test)]
pub(crate) use registry::build_type_registry;
#[cfg(test)]
pub(crate) use inheritance::try_fixup_inheritance;
pub(crate) use constraints::verify_constraints;

#[cfg(test)]
mod constraint_tests;
#[cfg(test)]
mod chain_tests;

/// Find the precise descriptor first. An imported instantiation can carry its
/// arguments separately while sharing the declaring package's definition.
pub(crate) fn resolve_base_instance(
    name: &str,
    resolve: impl Fn(&str) -> Option<std::sync::Arc<crate::object::TypeDesc>>,
) -> Option<(std::sync::Arc<crate::object::TypeDesc>, Box<[String]>)> {
    let definition = crate::zpkg::index::type_names::erased(name);
    let descriptor = resolve(name).or_else(|| {
        (name != definition).then(|| resolve(definition)).flatten()
    })?;
    let arguments = if descriptor.name == name && !descriptor.type_args().is_empty() {
        Box::default()
    } else {
        crate::object::type_args_from_name(name)
    };
    Some((descriptor, arguments))
}
/// Walk the base and interface chains of `derived` — `instance_args` bound at the top level
/// when it is an imported instantiation — until `target` is reached. `resolve` names a type
/// from the caller's registries; it is the only thing that can load. None means a miss
/// through an unpublished declaration. Never memoise it. The caller has already
/// answered `derived == target` and consulted its caches. Holds the current `Arc<TypeDesc>`
/// across iterations; ordinary base names borrow from the descriptor.
pub(crate) fn chain_reaches(
    derived: &str,
    target: &str,
    instance_args: &[String],
    resolve: &impl Fn(&str) -> Option<std::sync::Arc<crate::object::TypeDesc>>,
) -> Option<bool> {
    chain_reaches_from(resolve(derived)?.as_ref(), target, instance_args, resolve)
}

/// Guard a single base path across registries without limiting valid depth.
/// Sample at powers of two so even a cycle below the root terminates without
/// a visited table. Borrow the root for short chains to avoid extra Arc traffic.
pub(crate) struct BaseChainGuard<'a> {
    first: &'a crate::object::TypeDesc,
    checkpoint: Option<std::sync::Arc<crate::object::TypeDesc>>,
    depth: usize,
}

impl<'a> BaseChainGuard<'a> {
    pub(crate) fn new(first: &'a crate::object::TypeDesc) -> Self {
        Self { first, checkpoint: None, depth: 0 }
    }

    /// False means the walk has returned to a sampled declaration.
    pub(crate) fn advance(&mut self, next: &std::sync::Arc<crate::object::TypeDesc>) -> bool {
        if next.same_type(self.checkpoint.as_deref().unwrap_or(self.first)) {
            return false;
        }
        self.depth += 1;
        if self.depth >= 8 && self.depth.is_power_of_two() {
            self.checkpoint = Some(std::sync::Arc::clone(next));
        }
        true
    }
}

/// A transient receiver may have no registry entry. Borrow its descriptor for
/// the first step, then keep each resolved ancestor alive while examining it.
pub(crate) fn chain_reaches_from(
    first: &crate::object::TypeDesc,
    target: &str,
    mut instance_args: &[String],
    resolve: &impl Fn(&str) -> Option<std::sync::Arc<crate::object::TypeDesc>>,
) -> Option<bool> {
    let mut cur_td = first;
    let mut owner;
    let mut guard = BaseChainGuard::new(first);
    let mut complete = true;
    let mut inherited_args: Box<[String]> = Box::default();
    loop {
        let args = if !instance_args.is_empty() {
            instance_args
        } else if !inherited_args.is_empty() {
            &inherited_args
        } else {
            cur_td.type_args()
        };
        // An erased descriptor can represent a known constructed base.
        // Its exact name was checked on the preceding inheritance edge.
        if (args.is_empty() || cur_td.name.contains('<')) && crate::metadata::dispatch::isa::erased_either(&cur_td.name, target) {
            return Some(true);
        }
        let implements = match target.contains('<').then(|| cur_td.bound_interfaces(args)).flatten() {
            Some(mut names) => names.any(|name| name.as_ref() == target),
            None => cur_td.interfaces().iter().any(|i| interface_reaches(i, target, resolve, &mut complete)),
        };
        if implements {
            return Some(true);
        }
        let projected = cur_td.projected_base_name(args);
        let Some(base) = projected.as_deref().or_else(|| cur_td.nominal_base_name()) else {
            return complete.then_some(false);
        };
        if base == target || crate::metadata::dispatch::isa::erased_either(base, target) {
            return Some(true);
        }
        // Failure of a speculative closed-name lookup is fine if the definition exists.
        let (next, next_args) = resolve_base_instance(base, resolve)?;
        if !guard.advance(&next) { return None; }
        owner = next;
        cur_td = &owner;
        inherited_args = next_args;
        instance_args = &[];
    }
}

/// Whether `iface` is `target` or reaches it through its own base interfaces (BFS over each
/// interface's `interfaces()`), so an indirectly inherited interface (`class C : IB`,
/// `interface IB : IA` → `c is IA`) matches.
fn interface_reaches(
    iface: &str,
    target: &str,
    resolve: &impl Fn(&str) -> Option<std::sync::Arc<crate::object::TypeDesc>>,
    complete: &mut bool,
) -> bool {
    // Erased on either side — same rule as the class chain (see `erased_either`).
    if iface == target || crate::metadata::dispatch::isa::erased_either(iface, target) {
        return true;
    }
    let Some(root) = resolve(iface) else {
        *complete = false;
        return false;
    };
    // Interface graphs are small and shallow: a stack with a linear dedupe on descriptor
    // identity needs no string hashing and allocates nothing per hop.
    let mut seen: Vec<*const crate::object::TypeDesc> = Vec::new();
    let mut queue: Vec<std::sync::Arc<crate::object::TypeDesc>> = vec![root];
    while let Some(td) = queue.pop() {
        let key = std::sync::Arc::as_ptr(&td);
        if seen.iter().any(|s| *s == key) {
            continue;
        }
        seen.push(key);
        for base in td.interfaces() {
            if base.as_ref() == target || crate::metadata::dispatch::isa::erased_either(base, target) {
                return true;
            }
            if let Some(next) = resolve(base) {
                queue.push(next);
            } else {
                *complete = false;
            }
        }
    }
    false
}
