//! Immutable semantic-role bindings, validated before component instances exist.
use crate::components::abi::{ComponentId, ComponentInterface, ExecutionApi, JitCompilerApi};
use super::catalog::Factory;
use anyhow::{ensure, Result};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecutionRole {
    Baseline,
    Optimizing,
}
impl ExecutionRole {
    fn index(self) -> usize {
        match self { Self::Baseline => 0, Self::Optimizing => 1 }
    }
}

#[derive(Clone, Default)]
pub(super) struct ExecutionBindings {
    providers: [Option<ComponentId>; 2],
}
impl ExecutionBindings {
    pub(super) fn new(bindings: impl IntoIterator<Item = (ExecutionRole, ComponentId)>) -> Result<Self> {
        let mut result = Self::default();
        for (role, provider) in bindings {
            let slot = &mut result.providers[role.index()];
            ensure!(slot.is_none(), "ambiguous execution role {role:?}");
            *slot = Some(provider);
        }
        Ok(result)
    }

    pub(super) fn provider(&self, role: ExecutionRole) -> Option<ComponentId> {
        self.providers[role.index()]
    }

    pub(super) fn validate(&self, factories: &[Arc<Factory>]) -> Result<()> {
        for (idx, provider) in self.providers.iter().enumerate() {
            let Some(provider) = provider else { continue };
            let factory = factories.iter().find(|f| f.id == *provider)
                .ok_or_else(|| anyhow::anyhow!("execution provider {provider} is missing"))?;
            let (expected_id, expected_ver, expected_size, expected_align, label) = if idx == ExecutionRole::Baseline.index() {
                (
                    ExecutionApi::ID,
                    ExecutionApi::VERSION,
                    std::mem::size_of::<ExecutionApi>(),
                    std::mem::align_of::<ExecutionApi>(),
                    "execution",
                )
            } else {
                (
                    JitCompilerApi::ID,
                    JitCompilerApi::VERSION,
                    std::mem::size_of::<JitCompilerApi>(),
                    std::mem::align_of::<JitCompilerApi>(),
                    "JIT compiler",
                )
            };
            let spec = factory.interfaces.iter().find(|s| s.id == expected_id)
                .ok_or_else(|| anyhow::anyhow!("execution provider {provider} has no {label} interface"))?;
            ensure!(spec.version == expected_ver
                && spec.size as usize == expected_size
                && spec.alignment as usize == expected_align,
                "execution provider {provider} has an incompatible {label} interface");
        }
        Ok(())
    }
}
