//! Bind the backend's metadata view to the current module.
pub(crate) use z42_jit::client::engine::JitVm;
use crate::metadata::{Function, Module};
use crate::object::TypeDesc;
use std::sync::Arc;

impl JitVm for Module {
    type Function = Function;
    type Type = Arc<TypeDesc>;

    #[inline]
    fn functions(&self) -> &[Function] {
        &self.functions
    }

    #[inline]
    fn string_pool(&self) -> &[String] {
        &self.string_pool
    }

    #[inline]
    fn module_name(&self) -> &str {
        &self.name
    }

    #[inline]
    fn type_lookup(&self, class_name: &str) -> Option<&Arc<TypeDesc>> {
        self.type_registry.get(class_name)
    }
}

#[cfg(test)]
#[path = "vm_interface_tests.rs"]
mod vm_interface_tests;
