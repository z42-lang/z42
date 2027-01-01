//! Reflection context operations keep registry guards inside Loader.
use super::{Arc, Module, NamedFunction, RuntimeLoader};
use crate::loader::contexts::{AssemblyId, ContextId, ContextLiveness, ContextLoadError, ContextState, UnloadOutcome};
use crate::object::TypeDesc;
use crate::object::tokens::TypeId;

impl RuntimeLoader<'_> {
    #[cfg(test)]
    pub(crate) fn load_reflection_fixture(&self, module: Module) -> AssemblyId {
        let context = self.create_collectible_context("fixture");
        self.state.context_registry.lock().load_into(context, "fixture", module).unwrap()
    }

    pub(crate) fn create_collectible_context(&self, name: &str) -> ContextId {
        self.state.context_registry.lock().create_collectible(name)
    }

    pub(crate) fn enable_automatic(&self, id: ContextId) {
        self.state.context_registry.lock().enable_automatic(id);
    }

    pub(crate) fn automatic_context(&self, id: ContextId) -> bool {
        self.state.context_registry.lock().automatic(id)
    }

    pub(crate) fn projection(&self, handle: &crate::object::NativeData) -> Option<crate::loader::contexts::Projection> {
        self.state.context_registry.lock().projection(handle)
    }

    pub(crate) fn load_context_program(
        &self, context: ContextId, path: &str, siblings: bool, fresh: bool,
        resolve: impl FnMut(&str, &str) -> anyhow::Result<Option<crate::loader::package::DependencySource>>,
    ) -> Result<AssemblyId, ContextLoadError> {
        if !self.context_active(context) {
            return Err(ContextLoadError::Inactive);
        }
        if context == ContextId::ROOT && crate::loader::compiled_stem(path).is_some() {
            let module = crate::loader::package::decode::Registration::from_file(self.state.vfs.as_ref(), path);
            let name = self.reload_module("Default.Load", Some(path), module)
                .map_err(|e| ContextLoadError::Conflict(format!("{path}: {e:#}")))?
                .ok_or_else(|| ContextLoadError::Conflict("Missing package name".into()))?;
            return self.package_assembly(context, &name)
                .ok_or_else(|| ContextLoadError::Conflict(format!("Package {name} was not registered")));
        }
        let (module, imports) = crate::loader::package::decode_private(self.state.vfs.as_ref(), path, siblings, resolve)
            .map_err(ContextLoadError::Decode)?;
        let name = std::path::Path::new(path)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or(path);
        self.state.context_registry.lock().load_linked(context, name, module, imports, fresh)
    }

    pub(crate) fn unload_context(&self, context: ContextId) -> UnloadOutcome {
        self.state.context_registry.lock().unload(context)
    }

    pub(crate) fn context_active(&self, id: ContextId) -> bool {
        self.state.context_registry.lock().context_state(id) == Some(ContextState::Active)
    }

    pub(crate) fn active_context_ids(&self) -> Vec<ContextId> {
        self.state.context_registry.lock().active_ids()
    }

    /// Admit a call and acquire the exact assembly under the same lock as unload.
    pub(crate) fn active_plugin_module(&self, assembly: AssemblyId) -> Option<Arc<Module>> {
        let registry = self.state.context_registry.lock();
        let owner = registry.assembly_context(assembly)?;
        if owner == ContextId::ROOT || registry.context_state(owner) != Some(ContextState::Active) {
            return None;
        }
        registry.assembly_module(assembly)
    }

    /// Diagnostic root walk. The caller holds the VM pause and copies only
    /// labels and values to a pause-local traversal.
    pub(crate) fn visit_private_statics(
        &self, mut visit: impl FnMut(ContextId, AssemblyId, bool, crate::metadata::PrivateReference<'_>, &crate::object::Value),
    ) {
        let registry = self.state.context_registry.lock();
        registry.visit_static_modules(|id, aid, active, module| {
            module.private.as_ref().unwrap().visit_references(&mut |name, v| visit(id, aid, active, name, v));
        });
    }

    pub(crate) fn retention_snapshot(&self, unloading: Option<ContextId>) -> Option<Arc<ContextLiveness>> {
        let registry = self.state.context_registry.lock();
        if unloading.is_some_and(|id| registry.context_state(id) != Some(ContextState::Unloading)) {
            return None;
        }
        Some(registry.liveness_snapshot())
    }

    pub(crate) fn context_diagnostics(&self, id: ContextId) -> String {
        self.state.context_registry.lock().diagnostics(id)
    }

    pub(crate) fn context_name(&self, context: ContextId) -> Option<String> {
        self.state.context_registry.lock().context_name(context)
    }

    pub(crate) fn context_is_collectible(&self, context: ContextId) -> Option<bool> {
        self.state.context_registry.lock().context_is_collectible(context)
    }

    /// Return every plan owner, including modules with no imported calls.
    pub(crate) fn clear_context_receivers(&self, context: ContextId) -> Option<Vec<AssemblyId>> {
        let (assemblies, receivers) = self.state.context_registry.lock().cache_cleanup(context)?;
        if let Some(modules) = receivers {
            for (_, module) in modules.iter() {
                module.private.as_ref().unwrap().imports.clear_receivers();
            }
        }
        Some(assemblies)
    }

    pub(crate) fn assembly_projections(
        &self, context: ContextId,
    ) -> Option<crate::loader::contexts::AssemblyProjections> {
        self.state.context_registry.lock().assembly_projections(context)
    }

    #[cfg(test)]
    pub(crate) fn context_assemblies(&self, context: ContextId) -> Vec<AssemblyId> {
        self.state.context_registry.lock().context_assemblies(context)
    }

    pub(crate) fn package_assembly(&self, context: ContextId, name: &str) -> Option<AssemblyId> {
        self.state.context_registry.lock().package_assembly(context, name)
    }

    pub(crate) fn assembly_name(&self, assembly: AssemblyId) -> Option<String> {
        self.state.context_registry.lock().assembly_name(assembly)
    }

    pub(crate) fn assembly_is_collectible(&self, assembly: AssemblyId) -> bool {
        assembly != AssemblyId::ROOT && self.state.context_registry.lock().assembly_is_collectible(assembly)
    }

    pub(crate) fn assembly_context(&self, assembly: AssemblyId) -> Option<ContextId> {
        self.state.context_registry.lock().assembly_context(assembly)
    }

    pub(crate) fn assembly_types(&self, assembly: AssemblyId) -> Vec<Arc<TypeDesc>> {
        let ids = {
            let registry = self.state.context_registry.lock();
            let Some(package) = registry.resident.get(&assembly) else { return registry.assembly_types(assembly); };
            package.types.clone()
        };
        // Wait for inheritance fixup and type publication without holding the registry lock.
        let _loaded = self.state.lazy_loader.read();
        let mut types: Vec<_> = ids.into_iter().filter_map(|id| self.metadata.types.get_arc(id)).collect();
        types.sort_by(|a, b| a.name.cmp(&b.name));
        types
    }

    pub(crate) fn resident_owner(&self, id: TypeId) -> Option<AssemblyId> {
        self.state.context_registry.lock().resident.iter()
            .find_map(|(&aid, package)| package.types.contains(&id).then_some(aid))
    }

    pub(crate) fn resident_manifest(&self, id: AssemblyId) -> Option<(String, String)> {
        self.state.context_registry.lock().resident.get(&id)
            .map(|p| (p.name.clone(), p.version.clone().unwrap_or_default()))
    }

    pub(crate) fn assembly_function_names(&self, assembly: AssemblyId) -> Vec<String> {
        self.state.context_registry.lock().assembly_function_names(assembly)
    }

    pub(crate) fn assembly_function_index(&self, assembly: AssemblyId, name: &str) -> Option<usize> {
        self.state.context_registry.lock().assembly_function_index(assembly, name)
    }

    pub(crate) fn reflection_type_by_id(&self, id: TypeId, assembly: AssemblyId) -> Option<(Arc<TypeDesc>, AssemblyId)> {
        self.state.context_registry.lock().reflection_type_by_id(id, assembly)
    }

    pub(crate) fn private_type_owner(&self, td: &TypeDesc) -> Option<(AssemblyId, Arc<Module>)> {
        let aid = td.assembly_id();
        if aid == AssemblyId::ROOT {
            return None;
        }
        Some((aid, self.assembly_module(aid)?))
    }

    /// Diagnostics only. A descriptor's display name cannot identify its declaration.
    pub(crate) fn declaration_label(&self, td: &TypeDesc) -> String {
        let id = self.private_type_owner(td).map(|(id, _)| id)
            .or_else(|| self.resident_owner(td.id)).unwrap_or(AssemblyId::ROOT);
        let context = self.assembly_context(id).unwrap_or(ContextId::ROOT);
        format!("{} [context={} {:?}, assembly={} {:?}]", td.name, context.0,
            self.context_name(context).unwrap_or_default(), id.0, self.assembly_name(id).unwrap_or_default())
    }

    pub(crate) fn private_receiver(&self, td: &TypeDesc) -> Option<crate::metadata::private_imports::SharedTarget> {
        let (assembly, module) = self.private_type_owner(td)?;
        Some(crate::metadata::private_imports::SharedTarget { assembly, module })
    }

    pub(crate) fn private_assignable(&self, expected: &TypeDesc, td: &TypeDesc) -> bool {
        std::ptr::eq(expected, td) || self.private_derived(expected, td).is_some()
    }

    pub(crate) fn private_derived(
        &self, expected: &TypeDesc, td: &TypeDesc,
    ) -> Option<crate::metadata::private_imports::SharedTarget> {
        self.private_receiver(td).filter(|actual| {
            crate::metadata::private_binding::assignable(&actual.module, td, expected)
        })
    }

    pub(crate) fn assembly_module(&self, assembly: AssemblyId) -> Option<Arc<Module>> {
        if assembly == AssemblyId::ROOT {
            return None;
        }
        self.state.context_registry.lock().assembly_module(assembly)
    }
}

/// A single member walk keeps its assembly alive without holding the registry lock.
/// Only ROOT is allowed to load packages. A reclaimed assembly is an empty scope.
pub(crate) struct ReflectionScope<'a> {
    loader: RuntimeLoader<'a>,
    assembly: AssemblyId,
    module: Option<Arc<Module>>,
}

impl<'a> RuntimeLoader<'a> {
    pub(crate) fn reflection_scope(self, assembly: AssemblyId) -> ReflectionScope<'a> {
        let module = self.assembly_module(assembly);
        ReflectionScope { loader: self, assembly, module }
    }

    /// Look up a `PROT_READ` `mmap` `ZpkgTypeDef` pointer for either `ROOT` or a
    /// collectible ALC assembly. Collectible reflection objects retain their owning
    /// `ContextId` via `NativeData::{TypeHandle,TypeShape,MemberAssembly,MemberProjection}`
    /// (`ContextLiveness::retained_context`), so their `Module` / `MmapZpkgMeta` cannot be
    /// reclaimed while any reflection object holding `$native_ptr` is reachable.
    pub(crate) fn find_type_meta_ptr(self, assembly: AssemblyId, full_name: &str) -> Option<*const crate::zpkg::reader::ZpkgTypeDef> {
        if assembly == AssemblyId::ROOT {
            if let Some(p) = self.metadata.module.as_ref().and_then(|m| m.mmap_meta()).and_then(|meta| meta.type_ptr_of(full_name)) {
                return Some(p);
            }
            return self.state.lazy_loader.read().as_ref().and_then(|l| l.find_type_meta_ptr(full_name));
        }
        self.assembly_module(assembly)?.mmap_meta()?.type_ptr_of(full_name)
    }

    pub(crate) fn find_field_meta_ptr(
        self,
        assembly: AssemblyId,
        full_name: &str,
        slot: usize,
        is_static: bool,
    ) -> Option<*const crate::zpkg::reader::ZpkgFieldDef> {
        if assembly == AssemblyId::ROOT {
            if let Some(p) = self.metadata.module.as_ref().and_then(|m| m.mmap_meta()).and_then(|meta| meta.field_ptr_of(full_name, slot, is_static)) {
                return Some(p);
            }
            return self.state.lazy_loader.read().as_ref().and_then(|l| l.find_field_meta_ptr(full_name, slot, is_static));
        }
        self.assembly_module(assembly)?.mmap_meta()?.field_ptr_of(full_name, slot, is_static)
    }

    pub(crate) fn find_method_meta_ptr(self, assembly: AssemblyId, qualified_name: &str) -> Option<*const crate::zpkg::reader::ZpkgMethodDef> {
        if assembly == AssemblyId::ROOT {
            if let Some(p) = self.metadata.module.as_ref().and_then(|m| m.mmap_meta()).and_then(|meta| meta.method_ptr_of(qualified_name)) {
                return Some(p);
            }
            return self.state.lazy_loader.read().as_ref().and_then(|l| l.find_method_meta_ptr(qualified_name));
        }
        self.assembly_module(assembly)?.mmap_meta()?.method_ptr_of(qualified_name)
    }
}

impl ReflectionScope<'_> {
    pub(crate) fn assembly(&self) -> AssemblyId { self.assembly }

    pub(crate) fn resolve_type(&self, name: &str) -> Option<Arc<TypeDesc>> {
        if self.assembly == AssemblyId::ROOT {
            return self.loader.resolve_type(name);
        }
        self.module.as_ref()?.type_registry.get(name).cloned()
    }

    pub(crate) fn resolve_function(&self, name: &str) -> Option<NamedFunction<'_>> {
        if self.assembly == AssemblyId::ROOT {
            return self.loader.resolve_function(name);
        }
        let module = self.module.as_ref()?;
        let (row, func) = module.function_row(name)?;
        Some(NamedFunction::Assembly(row, func))
    }
}
