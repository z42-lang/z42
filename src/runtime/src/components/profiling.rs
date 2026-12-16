//! Lazy attachment of the optional pure C ABI profiler using the shared catalog.
use crate::components::abi::*;
use super::{backends::{select, BackendSource}, options::ComponentOptions};
use crate::vm::VmContext;
use anyhow::{ensure, Result};

#[derive(Default)]
pub(crate) struct ProfilingState {
    source: std::sync::OnceLock<BackendSource>,
}
impl ProfilingState {
    pub(crate) fn set_source(&self, source: BackendSource) -> Result<()> {
        self.source.set(source).map_err(|_| anyhow::anyhow!("profiler source is already configured"))
    }
}

pub(crate) fn prepare(ctx: &VmContext, hz: u32, trace: bool) -> Result<()> {
    let state = ctx.core().profiling();
    attach(ctx, state.source.get_or_init(Default::default), hz, trace)
}

pub(crate) fn attach(ctx: &VmContext, source: &BackendSource, hz: u32, trace: bool) -> Result<()> {
    let existing = ctx.core().components().get().filter(|c| c.ids().contains(&Z42_COMPONENT_ID_PROFILER));
    let components = if let Some(existing) = existing {
        ensure!(matches!(source, BackendSource::Auto), "profiler is configured through both explicit component selection and source selection");
        existing.clone()
    } else {
        let policy = ctx.loader().native_loading();
        select(ComponentOptions::default(), source, Z42_COMPONENT_ID_PROFILER, "profiler", policy)?
            .create(ctx.heap().heap_epoch(), policy)?
    };
    let interface = components.lease::<ProfilerApi>(Z42_COMPONENT_ID_PROFILER, ctx.core_arc())?
        .ok_or_else(|| anyhow::anyhow!("profiler component does not provide its profiling interface"))?;
    let code = components.code_lease(Z42_COMPONENT_ID_PROFILER)
        .ok_or_else(|| anyhow::anyhow!("profiler component has no code lease"))?;
    let api = *interface;
    drop(interface);
    super::profiler_abi::install(ctx, api, components, code, hz, trace)
}
