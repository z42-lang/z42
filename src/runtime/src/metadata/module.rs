//! Per-VM module linkage and link-time copy-on-write views of package data.
use super::Function;
use crate::zpkg::image::{ModuleData, PackageImage};
use crate::{zpkg::ir, object::TypeDesc};
use rustc_hash::FxHashMap;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
type TypeRegistry = FxHashMap<String, Arc<TypeDesc>>;
#[derive(Debug)]
pub struct Module {
    data: Arc<ModuleData>,
    pub functions: Vec<Function>,
    pub type_registry: TypeRegistry,
}
impl Module {
    /// Local row only. An invalid index must never become an id in the lazy package range.
    #[inline]
    pub(crate) fn function_row(&self, name: &str) -> Option<(usize, &Function)> {
        let row = *self.func_index.get(name)?;
        Some((row, self.functions.get(row)?))
    }

    pub fn new(data: ModuleData, functions: Vec<Function>, type_registry: TypeRegistry) -> Self {
        Self {
            data: Arc::new(data),
            functions,
            type_registry,
        }
    }
    pub(crate) fn from_ir(module: ir::Module) -> Self {
        Self::new(
            ModuleData {
                name: module.name,
                string_pool: module.string_pool,
                classes: module.classes,
                func_index: module.func_index,
            },
            module.functions.into_iter().map(Function::new).collect(),
            Default::default(),
        )
    }
    pub(crate) fn from_image(image: Arc<PackageImage>) -> Self {
        Self {
            data: image.data(),
            functions: image
                .definitions()
                .iter()
                .cloned()
                .map(Function::from_definition)
                .collect(),
            type_registry: Default::default(),
        }
    }
    /// Capture definitions only. The image never retains this module's type registry or caches.
    pub fn image(&self) -> Arc<PackageImage> {
        PackageImage::snapshot(
            self.data.clone(),
            self.functions
                .iter()
                .map(Function::shared_definition)
                .collect(),
        )
    }
    pub(crate) fn into_parts(self) -> (ModuleData, Vec<Function>, TypeRegistry) {
        let Self {
            data,
            functions,
            type_registry,
        } = self;
        (Arc::unwrap_or_clone(data), functions, type_registry)
    }
    /// Extract the parts published in this VM's registries. The shared image
    /// retains its own string indices, classes and function-name index.
    pub(crate) fn into_registration_parts(self) -> (Vec<String>, Vec<Function>, TypeRegistry) {
        let strings = match Arc::try_unwrap(self.data) {
            Ok(data) => data.string_pool,
            Err(data) => data.string_pool.clone(),
        };
        (strings, self.functions, self.type_registry)
    }
    pub(crate) fn clear_link_state(&mut self) {
        for function in &mut self.functions {
            function.clear_link_state();
        }
    }
}
impl Deref for Module {
    type Target = ModuleData;
    fn deref(&self) -> &ModuleData {
        &self.data
    }
}
impl DerefMut for Module {
    fn deref_mut(&mut self) -> &mut ModuleData {
        Arc::make_mut(&mut self.data)
    }
}
