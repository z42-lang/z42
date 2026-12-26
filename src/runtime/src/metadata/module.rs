//! Per-VM module linkage and link-time copy-on-write views of package data.
use super::{Function, statics::CctorRegistry};
use crate::object::identity::AssemblyId;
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
    pub(crate) mmap_meta: Option<Arc<crate::zpkg::reader::MmapZpkgMeta>>,
}

#[derive(Debug, Default)]
pub(crate) struct PrivateLinkage {
    pub(crate) imports: super::private_imports::PrivateImports,
    pub(crate) initializers: Option<(AssemblyId, Box<CctorRegistry>)>,
    fields: parking_lot::Mutex<FxHashMap<String, Value>>,
    references: rustc_hash::FxHashSet<String>,
    pub(crate) checked: parking_lot::Mutex<rustc_hash::FxHashSet<usize>>,
}

pub(crate) enum PrivateReference<'a> {
    Field(&'a str),
    Dependency(&'a str, AssemblyId),
}

impl PrivateLinkage {
    pub(crate) fn read(&self, name: &str) -> Option<Value> {
        self.fields.lock().get(name).copied()
    }

    pub(crate) fn write(&self, name: &str, value: Value) -> bool {
        let mut fields = self.fields.lock();
        let Some(slot) = fields.get_mut(name) else { return false };
        if self.references.contains(name) {
            // Frame-local byrefs and unboxed registers cannot outlive this call.
            if !matches!(value, Value::Null | Value::Object(_) | Value::BoxedStruct(_)
                | Value::Array(_) | Value::Str(_) | Value::InterfaceRef(_) | Value::Closure(_)) {
                return false;
            }
            crate::gc::satb::record_overwrite(slot);
        } else if std::mem::discriminant(slot) != std::mem::discriminant(&value) {
            return false;
        }
        *slot = value;
        true
    }

    pub(crate) fn has_references(&self) -> bool { !self.references.is_empty() || !self.imports.is_empty() }

    /// A previously marked target already has its entire transitive closure
    /// traced. Its slot cannot dangle, even if this owner is reclaimed.
    pub(crate) fn needs_tracing(&self, marked: &dyn Fn(&Value) -> bool) -> bool {
        let fields = self.fields.lock();
        self.references.iter().any(|name| !marked(&fields[name]))
            || self.imports.needs_tracing(marked)
    }

    pub(crate) fn visit_references(&self, visit: &mut dyn FnMut(PrivateReference<'_>, &Value)) {
        let fields = self.fields.lock();
        self.imports.visit_references(visit);
        for name in &self.references {
            let value = &fields[name];
            if !matches!(value, Value::Null) { visit(PrivateReference::Field(name), value); }
        }
    }

    /// Marking is over. Never expose white targets between incremental sweep slices.
    pub(crate) fn clear_references(&self) {
        let mut fields = self.fields.lock();
        self.imports.clear_references();
        for name in &self.references {
            *fields.get_mut(name).unwrap() = Value::Null;
        }
    }
}
impl Module {
    pub(crate) fn prepare_private_statics(&mut self, assembly: AssemblyId) {
        let mut initializers = None;
        let mut references = rustc_hash::FxHashSet::default();
        let mut fields = FxHashMap::default();
        for td in self.type_registry.values() {
            if super::statics::is_module_pseudo_type(&td.name) { continue; }
            // Specialized descriptors retain the definition's type parameters
            // for reflection. Only complete, concrete arguments own storage.
            if !td.type_params().is_empty() && (td.type_args().len() != td.type_params().len()
                || !td.type_args_handle().is_concrete())
            {
                continue;
            }
            if let Some(func) = td.cctor_func() {
                let (_, registry) = initializers.get_or_insert_with(|| (assembly, Box::<CctorRegistry>::default()));
                registry.register(&td.name, func);
            }
            for field in td.static_fields() {
                let zero = crate::object::default_value_for(&field.type_tag);
                let name = format!("{}.{}", td.name, field.name);
                if matches!(zero, Value::Null) {
                    let tag: &str = &field.type_tag;
                    if !matches!(tag, "object" | "Std.Object" | "string" | "Std.String")
                        && !tag.ends_with("[]")
                        && !self.type_registry.get(tag).is_some_and(|ty| ty.class_flags & ir::CLASS_FLAG_STRUCT == 0)
                    {
                        continue;
                    }
                    references.insert(name.clone());
                }
                fields.insert(name, zero);
            }
        }
        self.private = Some(Box::new(PrivateLinkage { initializers, fields: fields.into(), references, ..Default::default() }));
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
            mmap_meta: None,
        }
    }
    #[inline]
    pub fn mmap_meta(&self) -> Option<&Arc<crate::zpkg::reader::MmapZpkgMeta>> {
        self.mmap_meta.as_ref()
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
            mmap_meta: None,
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
