//! Immutable semantic-role bindings, validated before component instances exist.
use crate::components::abi::{ComponentId, ComponentInterface, JitCompilerApi};
use super::catalog::Factory;
use anyhow::{ensure, Result};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecutionRole {
    Baseline,
    Optimizing,
}

#[derive(Clone, Default)]
pub(super) struct ExecutionBindings {
    optimizing: Option<ComponentId>,
}
impl ExecutionBindings {
    pub(super) fn new(bindings: impl IntoIterator<Item = (ExecutionRole, ComponentId)>) -> Result<Self> {
        let mut result = Self::default();
        for (role, provider) in bindings {
            ensure!(role == ExecutionRole::Optimizing, "baseline execution is built into Core and cannot bind an external provider");
            ensure!(result.optimizing.is_none(), "ambiguous execution role {role:?}");
            result.optimizing = Some(provider);
        }
        Ok(result)
    }

    pub(super) fn provider(&self, role: ExecutionRole) -> Option<ComponentId> {
        match role {
            ExecutionRole::Baseline => None,
            ExecutionRole::Optimizing => self.optimizing,
        }
    }

    pub(super) fn validate(&self, factories: &[Arc<Factory>]) -> Result<()> {
        let Some(provider) = self.optimizing else { return Ok(()) };
        let factory = factories.iter().find(|f| f.id == provider)
            .ok_or_else(|| anyhow::anyhow!("execution provider {provider} is missing"))?;
        let spec = factory.interfaces.iter().find(|s| s.id == JitCompilerApi::ID)
            .ok_or_else(|| anyhow::anyhow!("execution provider {provider} has no JIT compiler interface"))?;
        ensure!(spec.version == JitCompilerApi::VERSION
            && spec.size as usize == std::mem::size_of::<JitCompilerApi>()
            && spec.alignment as usize == std::mem::align_of::<JitCompilerApi>(),
            "execution provider {provider} has an incompatible JIT compiler interface");
        Ok(())
    }
}
