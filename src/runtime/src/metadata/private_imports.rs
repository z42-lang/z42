//! An import refers only to an already published assembly. Publication order
//! therefore makes the native module references acyclic. The managed handles
//! follow the same conditional marking rules as private reference fields.
use super::{Module, declaration_owner_name, private_binding::BoundCall};
use crate::object::{Value, identity::AssemblyId};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub(crate) struct SharedTarget {
    pub assembly: AssemblyId,
    pub module: Arc<Module>,
}

#[derive(Debug, Default)]
pub(crate) struct PrivateImports {
    pub package: Option<String>,
    pub declarations: FxHashSet<String>,
    targets: FxHashMap<String, SharedTarget>,
    handles: parking_lot::Mutex<Vec<(String, Value)>>,
    // Only explicitly imported direct references belong here. A receiver
    // encountered at run time must never become a dependency of the caller.
    calls: FxHashMap<String, Option<BoundCall>>,
    pub(crate) owners: FxHashMap<String, String>,
}

impl PrivateImports {
    pub fn is_empty(&self) -> bool { self.targets.is_empty() }
    pub fn contains(&self, file: &str) -> bool { self.targets.contains_key(file) }
    pub fn targets(&self) -> impl Iterator<Item = &SharedTarget> { self.targets.values() }

    /// The native import and its managed retention edge are published together.
    pub fn bind(&mut self, file: String, target: SharedTarget, handle: Value) {
        let requester = self.package.as_deref().unwrap_or("<entry>");
        let label = format!("dependency {file} ({requester} -> assembly {})", target.assembly.0);
        self.handles.get_mut().push((label, handle));
        self.targets.insert(file, target);
    }

    pub fn needs_tracing(&self, marked: &dyn Fn(&Value) -> bool) -> bool {
        self.handles.lock().iter().any(|(_, value)| !marked(value))
    }

    pub fn visit_references(&self, visit: &mut dyn FnMut(&str, &Value)) {
        for (key, value) in self.handles.lock().iter() { visit(key, value); }
    }

    pub fn clear_references(&self) { self.handles.lock().clear(); }

    pub fn bind_symbols(&mut self, file: &str, symbols: Vec<String>) -> anyhow::Result<()> {
        let target = &self.targets[file];
        let declarations = &target.module.private.as_ref().unwrap().imports.declarations;
        for symbol in symbols {
            anyhow::ensure!(declarations.contains(&symbol), "Missing public type {symbol} in {file}");
            if let Some(previous) = self.owners.insert(symbol.clone(), file.to_owned()) {
                anyhow::ensure!(previous == file, "Ambiguous shared type {symbol}");
            }
        }
        Ok(())
    }

    pub fn link(&mut self, module: &Module) -> anyhow::Result<()> {
        for name in self.owners.keys() {
            anyhow::ensure!(!module.type_registry.contains_key(name), "Conflicting private type {name}");
        }
        if self.owners.is_empty() { return Ok(()); }
        for instruction in module.functions.iter().flat_map(|f| &f.blocks).flat_map(|b| &b.instructions) {
            let crate::zpkg::Instruction::Call(site) = instruction else { continue };
            let name: &str = &site.func;
            if self.calls.contains_key(name) { continue; }
            let Some(owner) = declaration_owner_name(name).and_then(|n| self.type_target(n)) else { continue };
            // Keep a missing declaration distinct from a local call. Body
            // validation reports it only if this reference is reachable.
            let call = owner.module.function_row(name).filter(|(_, f)| f.name == name)
                .map(|(row, _)| BoundCall { owner: owner.clone(), row });
            self.calls.insert(name.to_owned(), call);
        }
        Ok(())
    }

    pub fn type_target(&self, name: &str) -> Option<&SharedTarget> {
        self.targets.get(self.owners.get(name)?)
    }
}

impl Module {
    #[inline]
    pub(crate) fn private_call(&self, name: &str) -> Result<Option<&BoundCall>, String> {
        let Some(private) = &self.private else { return Ok(None) };
        match private.imports.calls.get(name) {
            Some(Some(call)) => Ok(Some(call)),
            Some(None) => Err(format!("Missing shared method {name}")),
            None => Ok(None),
        }
    }
}
