//! Application policy supplied by the facade, without retaining a VM or managed values.
use std::{path::PathBuf, sync::Arc};
use crate::{pal::fs::Vfs, vm::VmContext};
use crate::exec::builtin_abi::BuiltinError;

pub(crate) type RunIsolated = fn(&str, Option<&str>, Option<PathBuf>, &Arc<dyn Vfs>) -> anyhow::Result<()>;

pub(crate) type WithPlugin = fn(
    &str, Option<PathBuf>, &Arc<dyn Vfs>, &mut dyn FnMut(&VmContext) -> anyhow::Result<()>,
) -> anyhow::Result<()>;

#[derive(Clone, Copy)]
pub(crate) struct Services {
    pub(crate) with_plugin: WithPlugin,
    pub(crate) run_isolated: RunIsolated,
    pub(crate) report_on_exit: fn(&VmContext),
    pub(crate) interp_available: fn(&VmContext) -> bool,
    pub(crate) jit_available: fn(&VmContext) -> bool,
}

impl Services {
    /// Reporting must precede destructor-free process termination.
    pub(crate) fn exit(self, ctx: &VmContext, code: i32) -> ! {
        (self.report_on_exit)(ctx);
        std::process::exit(code)
    }
}

pub(crate) fn state(ctx: &VmContext) -> Result<&Services, BuiltinError> {
    super::resource_registry::state(ctx)
}

#[cfg(test)]
#[path = "application_tests.rs"]
mod tests;
