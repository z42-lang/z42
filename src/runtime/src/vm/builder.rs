//! Assemble the host's captured inputs into one primary VM. Workers reuse its Core.
use super::{composition, ExtensionState, RuntimeInputs, VmContext, VmExtensions, VmObjectProtocol};
use crate::config::VmConfig;
use crate::exec::EngineRegistry;
use crate::metadata::Module;
use crate::pal::{console::HostSinks, fs::Vfs};
use std::{pin::Pin, sync::Arc};

#[cfg(test)]
#[path = "builder_tests.rs"]
mod tests;

pub(crate) struct VmBuilder {
    pub(crate) module: Option<Module>,
    pub(crate) vfs: Arc<dyn Vfs>,
    pub(crate) extensions: VmExtensions,
    pub(crate) engines: EngineRegistry,
    pub(crate) host_sinks: HostSinks,
    pub(crate) config: VmConfig,
}

impl VmBuilder {
    /// Bare contexts have no subsequent program component attachment phase.
    pub(super) fn bare(vfs: Arc<dyn Vfs>, config: VmConfig) -> Self {
        Self {
            module: None,
            vfs,
            extensions: VmExtensions::new(),
            engines: crate::components::api::engine_registry(),
            host_sinks: Default::default(),
            config,
        }
    }

    pub(super) fn build(self) -> Pin<Box<VmContext>> {
        self.build_with(composition::freeze, crate::corelib::object_protocol())
    }

    pub(crate) fn build_with(
        self,
        freeze: impl FnOnce(VmExtensions) -> ExtensionState,
        object_protocol: VmObjectProtocol,
    ) -> Pin<Box<VmContext>> {
        let module = self.module.map(|mut module| {
            module.clear_link_state();
            Arc::new(module)
        });
        let extensions = freeze(self.extensions);
        let sampler = crate::diagnostics::Sampling::with_config(
            self.config.sample_hz, self.config.trace_timeline, crate::components::api::prepare_profiler,
        );
        VmContext::with_runtime(
            module,
            self.vfs,
            RuntimeInputs {
                extensions,
                config: self.config,
                object_protocol,
                engines: self.engines,
                builtins: composition::core_functions(),
                catalog: composition::core_catalog(),
                sampler,
                host_sinks: self.host_sinks,
            },
        )
    }
}

#[cfg(any(test, feature = "jit-test-support"))]
#[doc(hidden)]
pub fn jit_test_context(config: crate::config::RuntimeConfig) -> Pin<Box<VmContext>> {
    let mut builder = VmBuilder::bare(crate::pal::fs::default_vfs(), config.vm_config());
    // Component attachment reads the per-VM settings after construction.
    super::app_state::Settings { runtime: Some(config), properties: None }
        .install(&mut builder.extensions)
        .expect("fresh test VM has no settings");
    builder.build()
}
