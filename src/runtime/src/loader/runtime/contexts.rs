//! Reflection context operations keep registry guards inside Loader.
use super::{Arc, Module, NamedFunction, RuntimeLoader};
use crate::loader::contexts::{AssemblyId, ContextId, ContextLiveness, ContextLoadError, ContextState, PluginEndpoint, UnloadOutcome};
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

    /// Load into the context's private arena for reflection.
    pub(crate) fn load_context_program(
        &self,
        context: ContextId,
        path: &str,
    ) -> Result<AssemblyId, ContextLoadError> {
        if self.state.context_registry.lock().context_state(context) != Some(ContextState::Active) {
            return Err(ContextLoadError::Inactive);
        }
        let decoded = crate::loader::package::decode_program_file(
            self.state.vfs.as_ref(),
            path,
        )
        .map_err(ContextLoadError::Decode)?;
        let name = std::path::Path::new(path)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or(path);
        self.state.context_registry.lock().load_into(context, name, decoded.module)
    }

    pub(crate) fn unload_context(&self, context: ContextId) -> UnloadOutcome {
        self.state.context_registry.lock().unload(context)
    }

    /// Share only the SDK location, never the parent's program or plugin search roots.
    pub(crate) fn plugin_libraries(&self) -> Option<std::path::PathBuf> {
        self.search_dirs_snapshot().into_iter().find(|dir| {
            dir.join(crate::loader::prelude::PRELUDE_FILE).to_str()
                .is_some_and(|path| self.state.vfs.exists(path))
        })
    }

    pub(crate) fn attach_plugin(&self, id: ContextId, endpoint: PluginEndpoint) -> bool {
        self.state.context_registry.lock().attach_plugin(id, endpoint)
    }

    pub(crate) fn plugin(&self, id: ContextId) -> Option<PluginEndpoint> {
        self.state.context_registry.lock().plugin(id)
    }

    pub(crate) fn unloading_snapshot(&self, id: ContextId) -> Option<ContextLiveness> {
        let registry = self.state.context_registry.lock();
        (registry.context_state(id) == Some(ContextState::Unloading)).then(|| registry.liveness_snapshot())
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

    pub(crate) fn context_assemblies(&self, context: ContextId) -> Vec<AssemblyId> {
        self.state.context_registry.lock().context_assemblies(context)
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
        self.state.context_registry.lock().assembly_types(assembly)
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
