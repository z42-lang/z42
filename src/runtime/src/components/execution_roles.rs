//! Immutable semantic-role bindings, validated before component instances exist.
use crate::components::abi::{ComponentId, ComponentInterface, OptimizingEngineApi};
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
    baseline: Option<ComponentId>,
    optimizing: Option<ComponentId>,
}
impl ExecutionBindings {
    pub(super) fn new(bindings: impl IntoIterator<Item = (ExecutionRole, ComponentId)>) -> Result<Self> {
        let mut result = Self::default();
        for (role, provider) in bindings {
            let slot = match role {
                ExecutionRole::Baseline => {
                    ensure!(cfg!(feature = "component-interp") && provider == z42_abi::component::INTERP_COMPONENT,
                        "invalid baseline provider for this Core");
                    &mut result.baseline
                }
                ExecutionRole::Optimizing => &mut result.optimizing,
            };
            ensure!(slot.is_none(), "ambiguous execution role {role:?}");
            *slot = Some(provider);
        }
        Ok(result)
    }

    pub(super) fn provider(&self, role: ExecutionRole) -> Option<ComponentId> {
        match role {
            ExecutionRole::Baseline => self.baseline,
            ExecutionRole::Optimizing => self.optimizing,
        }
    }

    pub(super) fn validate(&self, factories: &[Arc<Factory>]) -> Result<()> {
        if let Some(provider) = self.baseline {
            Self::check::<z42_abi::component::InterpreterApi>(provider, factories, "interpreter")?;
        }
        if let Some(provider) = self.optimizing {
            Self::check::<OptimizingEngineApi>(provider, factories, "optimizing engine")?;
        }
        Ok(())
    }

    fn check<T: ComponentInterface>(provider: ComponentId, factories: &[Arc<Factory>], name: &str) -> Result<()> {
        let factory = factories.iter().find(|f| f.id == provider)
            .ok_or_else(|| anyhow::anyhow!("execution provider {provider} is missing"))?;
        let spec = factory.interfaces.iter().find(|s| s.id == T::ID)
            .ok_or_else(|| anyhow::anyhow!("execution provider {provider} has no {name} interface"))?;
        ensure!(spec.version == T::VERSION
            && spec.size as usize == std::mem::size_of::<T>()
            && spec.alignment as usize == std::mem::align_of::<T>(),
            "execution provider {provider} has an incompatible {name} interface");
        Ok(())
    }
}
