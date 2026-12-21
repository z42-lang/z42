//! Per-VM module linkage and link-time copy-on-write views of package data.
use super::Function;
use crate::object::Value;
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
    pub(crate) private: Option<Box<PrivateLinkage>>,
}

#[derive(Debug, Default)]
pub(crate) struct PrivateLinkage {
    fields: parking_lot::Mutex<FxHashMap<String, Value>>,
    pub(crate) checked: parking_lot::Mutex<rustc_hash::FxHashSet<usize>>,
}

impl PrivateLinkage {
    pub(crate) fn read(&self, name: &str) -> Option<Value> {
        self.fields.lock().get(name).copied()
    }

    pub(crate) fn write(&self, name: &str, value: Value) -> bool {
        let mut fields = self.fields.lock();
        let Some(slot) = fields.get_mut(name) else { return false };
        if std::mem::discriminant(slot) != std::mem::discriminant(&value) { return false; }
        *slot = value;
        true
    }
}
impl Module {
    // This storage is outside the traced heap. Only non-reference values
    // are admitted, including on writes. The module owns its lifetime.
    pub(crate) fn prepare_private_statics(&mut self) {
        let mut fields = FxHashMap::default();
        for td in self.type_registry.values() {
            if td.cctor_func().is_some() || !td.type_params().is_empty() { continue; }
            for field in td.static_fields() {
                let zero = crate::object::default_value_for(&field.type_tag);
                if matches!(zero, Value::I64(_) | Value::F64(_) | Value::Char(_) | Value::Bool(_)) {
                    fields.insert(format!("{}.{}", td.name, field.name), zero);
                }
            }
        }
        self.private = Some(Box::new(PrivateLinkage { fields: fields.into(), ..Default::default() }));
    }

    /// Local row only. An invalid index must never become an id in the lazy package range.
    #[inline]
    pub(crate) fn function_row(&self, name: &str) -> Option<(usize, &Function)> {
        let row = *self.func_index.get(name)?;
        Some((row, self.functions.get(row)?))
    }

    pub fn new(data: ModuleData, functions: Vec<Function>, type_registry: TypeRegistry) -> Self {
        Self {
            private: None,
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
            private: None,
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
            type_registry, ..
        } = self;
        (Arc::unwrap_or_clone(data), functions, type_registry)
    }
    /// Extract the parts published in this VM's registries without cloning the shared
    /// string pool out of `ModuleData`.
    pub(crate) fn into_registration_parts(self) -> (Arc<ModuleData>, Vec<Function>, TypeRegistry) {
        (self.data, self.functions, self.type_registry)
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
