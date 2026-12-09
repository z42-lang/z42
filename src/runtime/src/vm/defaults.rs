//! Host-owned defaults and low-level context construction inputs.
use crate::vm::VmContext;
use crate::loader::fusion_inputs::FusionInputSource;
use std::sync::Arc;


#[cfg(test)]
#[path = "defaults_tests.rs"]
mod tests;

/// Construct a context with explicit engine bindings; high-level hosts attach
/// selected components only after loading and metadata preparation have succeeded.
pub(crate) fn construct(
    module: Option<crate::metadata::Module>,
    vfs: Arc<dyn crate::pal::fs::Vfs>,
    extensions: crate::vm::VmExtensions,
    engines: crate::exec::EngineRegistry,
    freeze: fn(crate::vm::VmExtensions) -> crate::vm::ExtensionState,
    host_sinks: crate::pal::console::HostSinks,
    config: crate::config::VmConfig,
    fusion: FusionInputSource,
) -> std::pin::Pin<Box<VmContext>> {
    let module = module.map(|mut module| {
        module.clear_link_state();
        Arc::new(module)
    });
    let ctx = with_config(
        module,
        vfs,
        freeze(extensions),
        config,
        crate::corelib::object_protocol(),
        engines,
        host_sinks,
        fusion,
    );
    ctx
}

pub(crate) fn with_config(
    module: Option<Arc<crate::metadata::Module>>,
    vfs: Arc<dyn crate::pal::fs::Vfs>,
    extensions: crate::vm::ExtensionState,
    config: crate::config::VmConfig,
    protocol: crate::object::ObjectProtocol<VmContext, crate::exec::builtin_abi::BuiltinError>,
    engines: crate::exec::EngineRegistry,
    host_sinks: crate::pal::console::HostSinks,
    fusion: FusionInputSource,
) -> std::pin::Pin<Box<VmContext>> {
    let sampler = crate::diagnostics::Sampling::with_config(
        config.sample_hz, config.trace_timeline, crate::components::api::prepare_profiler,
    );
    VmContext::with_runtime(
        module,
        vfs,
        crate::vm::RuntimeInputs {
            extensions,
            config,
            object_protocol: protocol,
            engines,
            builtins: super::composition::core_functions(),
            catalog: super::composition::core_catalog(),
            fusion,
            sampler,
            host_sinks,
        },
    )
}

#[cfg(any(test, feature = "jit-test-support"))]
#[doc(hidden)]
pub fn jit_test_context(config: crate::config::RuntimeConfig) -> std::pin::Pin<Box<VmContext>> {
    with_config(None, crate::pal::fs::default_vfs(), super::composition::freeze(Default::default()),
        config.vm_config(), crate::corelib::object_protocol(), crate::components::api::engine_registry(),
        Default::default(), FusionInputSource::Fixed(crate::loader::configured_fusion(&config)))
}
