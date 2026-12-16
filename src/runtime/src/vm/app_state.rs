//! Application arguments and resolved settings shared by the VM's contexts.
use crate::corelib::io::ProgramArgs;
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use std::sync::Arc;
use crate::config::RuntimeConfig;
use crate::vm::VmContext;

#[derive(Default)]
pub(crate) struct Settings {
    pub(crate) runtime: Option<RuntimeConfig>,
    pub(crate) properties: Option<toml::Table>,
}

impl Settings {
    pub(crate) fn runtime(&self) -> &RuntimeConfig {
        match &self.runtime {
            Some(config) => config,
            None => crate::config::runtime_config(),
        }
    }

    pub(super) fn install(self, extensions: &mut super::VmExtensions) -> Result<()> {
        if self.runtime.is_some() || self.properties.is_some() {
            extensions.register(self)?;
        }
        Ok(())
    }
}

pub(crate) fn runtime_config(ctx: &VmContext) -> &RuntimeConfig {
    match ctx.ext::<Settings>() {
        Some(settings) => settings.runtime(),
        None => crate::config::runtime_config(),
    }
}

pub(crate) fn properties(ctx: &VmContext) -> Option<&toml::Table> {
    ctx.ext::<Settings>()?.properties.as_ref()
}

#[derive(Default)]
pub(crate) struct AppState {
    args: Mutex<Vec<String>>,
}

impl crate::corelib::io::ProgramArgs for AppState {
    fn program_args(&self) -> Vec<String> { self.args.lock().clone() }
}

pub(crate) fn state_for_vm() -> Arc<AppState> { Arc::new(AppState::default()) }

fn state(ctx: &VmContext) -> Result<&AppState> {
    ctx.ext::<Arc<AppState>>().map(Arc::as_ref)
        .ok_or_else(|| anyhow!("application arguments are not installed for this VM"))
}

/// Replace this VM application's arguments. Workers sharing its core observe the same data.
pub fn set_program_args(ctx: &VmContext, args: Vec<String>) -> Result<()> {
    *state(ctx)?.args.lock() = args;
    Ok(())
}

/// Take an owned snapshot of this VM application's arguments.
pub fn program_args(ctx: &VmContext) -> Result<Vec<String>> {
    Ok(ProgramArgs::program_args(state(ctx)?))
}

#[cfg(test)]
#[path = "app_state_tests.rs"]
mod app_state_tests;
