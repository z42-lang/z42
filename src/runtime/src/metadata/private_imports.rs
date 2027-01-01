//! An import refers only to an already published assembly. Publication order
//! therefore makes the native module references acyclic. The managed handles
//! follow the same conditional marking rules as private reference fields.
use super::{Module, declaration_owner_name, private_binding::BoundCall};
use crate::object::{Value, identity::AssemblyId};
use rustc_hash::{FxHashMap, FxHashSet};
use crate::object::tokens::TypeId;
use std::sync::{Arc, atomic::{AtomicU32, Ordering}};

#[derive(Debug, Clone)]
pub(crate) struct SharedTarget {
    pub assembly: AssemblyId,
    pub module: Arc<Module>,
}

#[derive(Debug, Default)]
pub(crate) struct PrivateImports {
    pub package: Option<String>,
    pub version: Option<String>,
    /// Entry and merged packages in link order. No paths or managed references.
    pub contents: Vec<String>,
    pub declarations: FxHashSet<String>,
    files: FxHashMap<String, usize>,
    targets: Vec<SharedTarget>,
    handles: parking_lot::Mutex<Vec<(String, Value)>>,
    // Only explicitly imported direct references belong here. A receiver
    // encountered at run time must never become a dependency of the caller.
    calls: FxHashMap<String, Option<LinkedMethod>>,
    owners: FxHashMap<String, usize>,
}

#[derive(Debug)]
struct LinkedMethod {
    dependency: usize,
    row: usize,
    receiver: ReceiverGuard,
}

/// A direct member has one immutable declaring type. Cache only the last
/// proven TypeId, never a module, descriptor address or GC pointer. IDs are
/// never recycled, and there is no other data to publish with the number.
#[derive(Debug)]
pub(crate) struct ReceiverGuard(AtomicU32);

impl ReceiverGuard {
    fn new() -> Self { Self(AtomicU32::new(TypeId::UNRESOLVED.0)) }

    pub fn accepts(&self, id: TypeId, validate: impl FnOnce() -> bool) -> bool {
        if !id.is_resolved() { return false; }
        if self.0.load(Ordering::Relaxed) == id.0 { return true; }
        if !validate() { return false; }
        self.0.store(id.0, Ordering::Relaxed);
        true
    }
}

impl PrivateImports {
    pub(crate) fn same_binding(&self, other: &Self) -> bool {
        self.version == other.version && self.contents == other.contents && self.files == other.files
            && self.targets().map(|t| t.assembly).eq(other.targets().map(|t| t.assembly))
    }

    pub fn is_empty(&self) -> bool { self.targets.is_empty() }
    pub fn contains(&self, file: &str) -> bool { self.files.contains_key(file) }
    pub fn targets(&self) -> impl Iterator<Item = &SharedTarget> { self.targets.iter() }

    /// The native import and its managed retention edge are published together.
    pub fn bind(&mut self, file: String, target: SharedTarget, handle: Value) {
        self.handles.get_mut().push((file.clone(), handle));
        self.files.insert(file, self.targets.len());
        self.targets.push(target);
    }

    pub fn needs_tracing(&self, marked: &dyn Fn(&Value) -> bool) -> bool {
        self.handles.lock().iter().any(|(_, value)| !marked(value))
    }

    pub fn visit_references(&self, visit: &mut dyn FnMut(super::PrivateReference<'_>, &Value)) {
        for ((file, value), target) in self.handles.lock().iter().zip(&self.targets) {
            visit(super::PrivateReference::Dependency(file, target.assembly), value);
        }
    }

    pub fn clear_receivers(&self) {
        for call in self.calls.values().flatten() {
            call.receiver.0.store(TypeId::UNRESOLVED.0, Ordering::Relaxed);
        }
    }

    pub fn clear_references(&self) { self.handles.lock().clear(); }

    pub fn bind_symbols(&mut self, file: &str, symbols: Vec<String>) -> anyhow::Result<()> {
        let index = self.files[file];
        let target = &self.targets[index];
        let declarations = &target.module.private.as_ref().unwrap().imports.declarations;
        for symbol in symbols {
            anyhow::ensure!(declarations.contains(&symbol), "Missing public type {symbol} in {file}");
            if let Some(previous) = self.owners.insert(symbol.clone(), index) {
                anyhow::ensure!(previous == index, "Ambiguous shared type {symbol}");
            }
        }
        Ok(())
    }

    pub fn link(&mut self, module: &Module) -> anyhow::Result<()> {
        for name in self.owners.keys() {
            anyhow::ensure!(!module.type_registry.contains_key(name), "Conflicting private type {name}");
        }
        if self.owners.is_empty() { return Ok(()); }
        for instruction in module.functions.iter().flat_map(|f| &f.body().blocks).flat_map(|b| &b.instructions) {
            let crate::zpkg::Instruction::Call(site) = instruction else { continue };
            let name: &str = &site.func;
            if self.calls.contains_key(name) { continue; }
            let Some(&dependency) = declaration_owner_name(name).and_then(|n| self.owners.get(n)) else { continue };
            let owner = &self.targets[dependency];
            // Keep a missing declaration distinct from a local call. Body
            // validation reports it only if this reference is reachable.
            let call = owner.module.function_row(name).filter(|(_, f)| f.name == name)
                .map(|(row, _)| LinkedMethod { dependency, row, receiver: ReceiverGuard::new() });
            self.calls.insert(name.to_owned(), call);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fixture_direct_call(&mut self, file: &str, name: &str) {
        self.calls.insert(name.into(), Some(LinkedMethod {
            dependency: self.files[file], row: 0, receiver: ReceiverGuard::new(),
        }));
    }

    #[cfg(test)]
    pub fn fixture_symbol(&mut self, file: &str, name: &str) {
        self.owners.insert(name.to_owned(), self.files[file]);
    }

    pub fn type_target(&self, name: &str) -> Option<&SharedTarget> {
        self.targets.get(*self.owners.get(name)?)
    }
}

impl Module {
    #[inline]
    pub(crate) fn private_call(&self, name: &str) -> Result<Option<(BoundCall<'_>, &ReceiverGuard)>, String> {
        let Some(private) = &self.private else { return Ok(None) };
        match private.imports.calls.get(name) {
            Some(Some(call)) => Ok(Some((BoundCall {
                owner: &private.imports.targets[call.dependency], row: call.row,
            }, &call.receiver))),
            Some(None) => Err(format!("Missing shared method {name}")),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
#[path = "private_imports_tests.rs"]
mod tests;
