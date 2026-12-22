//! An import refers only to an already published assembly. Publication order
//! therefore makes the native module references acyclic. The managed handles
//! follow the same conditional marking rules as private reference fields.
use super::{Module, declaration_owner_name};
use crate::object::{Value, identity::AssemblyId};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;

#[derive(Debug)]
pub(crate) struct SharedTarget {
    pub assembly: AssemblyId,
    pub module: Arc<Module>,
}

impl SharedTarget {
    pub fn accepts(&self, name: &str, value: &Value) -> bool {
        let Value::Object(obj) = value else { return false };
        self.module.type_registry.get(name).is_some_and(|td| std::ptr::eq(&**td, obj.type_desc()))
    }
}

#[derive(Debug, Default)]
pub(crate) struct PrivateImports {
    pub package: Option<String>,
    pub declarations: FxHashSet<String>,
    pub targets: FxHashMap<String, SharedTarget>,
    pub handles: parking_lot::Mutex<Vec<(String, Value)>>,
    pub(crate) owners: FxHashMap<String, String>,
}

impl PrivateImports {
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

    pub fn validate(&self, module: &Module) -> anyhow::Result<()> {
        for name in self.owners.keys() {
            anyhow::ensure!(!module.type_registry.contains_key(name), "Conflicting private type {name}");
        }
        Ok(())
    }

    pub fn type_target(&self, name: &str) -> Option<&SharedTarget> {
        self.targets.get(self.owners.get(name)?)
    }

    pub fn target(&self, name: &str) -> Option<&SharedTarget> {
        if self.owners.is_empty() { return None; }
        self.type_target(declaration_owner_name(name)?)
    }
}
