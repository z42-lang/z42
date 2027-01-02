//! Per-VM backend contracts. Compilers, code pages and backend frames stay in engines.

mod aot;
mod baseline;
mod debug;
mod tier;

pub(crate) use aot::{AotTier, CompositeTier};
use aot::AOT_ENGINE;
pub(crate) use baseline::{BaselineEngine, BaselineTier};
#[cfg(all(test, feature = "interp"))]
pub(crate) use baseline::test_baseline_tier;
#[cfg(all(test, feature = "interp"))]
use baseline::TestBaselineHolder;

#[cfg(feature = "debugger-hooks")]
pub use debug::{
    debugger_activation, debugger_backend, probe_debugger, DebugRegisterValue, DebugRegisters,
    DebugSnapshot, DebugStopReason, DebugThread, DebugThreadId, DebuggerActivation,
    DebuggerBackend, DebuggerController, DebuggerStop, DebugStepMode,
};

pub use tier::{JitConfig, OsrState, ActiveTier, TierBackend, TierTarget};
#[cfg(all(test, feature = "jit"))]
pub(crate) use tier::osr_trace;
pub(crate) use tier::OptimizingTier;
#[cfg(test)]
pub(crate) use tier::install_optimizing_tier;
use tier::OPTIMIZING_ENGINE;

use std::sync::{Arc, OnceLock};
use crate::object::identity::AssemblyId;
use rustc_hash::FxHashMap;
use anyhow::{bail, Result};
use crate::zpkg::ExecMode;
use crate::object::Value;
use crate::metadata::{Function, Module};
use crate::vm::VmContext;
use super::call::{args::CallArgs, outcome::ExecOutcome};

pub trait Engine: Send + Sync {
    fn invoke(&self, ctx: &VmContext, module: &Module, func: &Function,
        args: CallArgs<'_>, type_args: &[std::sync::Arc<str>]) -> Result<ExecOutcome>;
}

#[derive(Clone, Copy)]
struct OptimizingFactory {
    api: z42_abi::component::OptimizingEngineApi,
    instance: z42_abi::types::InstanceHandle,
}

// SAFETY: `OptimizingEngineApi` and `InstanceHandle` are thread-safe by component contract.
unsafe impl Send for OptimizingFactory {}
unsafe impl Sync for OptimizingFactory {}

// Plans borrow function IR. Destroy the private optimizing and baseline backends
// before dropping their module, including during VM teardown and when a call
// outlives the registry lock.
pub(super) struct AssemblyPlans {
    jit: OnceLock<Option<ActiveTier>>,
    tier: OnceLock<Result<BaselineTier, String>>,
    module: Arc<Module>,
}

impl AssemblyPlans {
    pub(super) fn owns_function(&self, func: &Function) -> bool {
        self.module.functions.as_ptr_range().contains(&(func as *const Function))
    }

    pub(super) fn reclaim_baseline_plans(&self, ids: &[u64]) -> usize {
        match self.tier.get() {
            Some(Ok(tier)) => tier.reclaim_plans(ids),
            _ => 0,
        }
    }

    /// Only callers sharing this exact slot wait for the component. A clear
    /// can detach the slot while creation is in flight. Never republish it.
    fn baseline_tier(self: &Arc<Self>, engines: &EngineRegistry, id: AssemblyId) -> Result<&BaselineTier> {
        self.tier.get_or_init(|| {
            engines.baseline().and_then(|engine| engine.private_tier()).map_err(|error| {
                // A later call can retry. Don't remove a replacement installed
                // after ClearCaches or unload detached this generation.
                let mut table = engines.private.lock();
                if table.get(&id).is_some_and(|slot| Arc::ptr_eq(slot, self)) {
                    table.remove(&id);
                }
                drop(table);
                format!("{error:#}")
            })
        }).as_ref().map_err(|message| anyhow::anyhow!("{message}"))
    }

    fn optimizing_tier(&self, engines: &EngineRegistry, ctx: &VmContext) -> Option<&ActiveTier> {
        self.jit
            .get_or_init(|| {
                let config = engines.jit_config().ok()?;
                let (api, instance) = engines.optimizing_factory().ok()?;
                OptimizingTier::create(api, instance, ctx, &self.module, config)
                    .ok()
                    .map(ActiveTier::new)
            })
            .as_ref()
    }
}

pub(crate) struct EngineRegistry {
    private: parking_lot::Mutex<FxHashMap<AssemblyId, Arc<AssemblyPlans>>>,
    baseline: OnceLock<Box<dyn BaselineEngine>>,
    #[cfg(all(test, feature = "interp"))]
    test_baseline_enabled: bool,
    #[cfg(all(test, feature = "interp"))]
    test_baseline: OnceLock<TestBaselineHolder>,
    jit_engine: OnceLock<&'static dyn Engine>,
    jit_config: OnceLock<JitConfig>,
    optimizing_factory: OnceLock<OptimizingFactory>,
    aot_engine: OnceLock<&'static dyn Engine>,
    tier: OnceLock<ActiveTier>,
    // Backend code must survive the trait objects and compiled-code owners above.
    code_leases: parking_lot::Mutex<Vec<std::sync::Arc<dyn Send + Sync>>>,
}

impl EngineRegistry {
    pub fn new() -> Self {
        Self {
            private: Default::default(),
            baseline: OnceLock::new(),
            #[cfg(all(test, feature = "interp"))]
            test_baseline_enabled: false,
            #[cfg(all(test, feature = "interp"))]
            test_baseline: OnceLock::new(),
            jit_engine: OnceLock::new(),
            jit_config: OnceLock::new(),
            optimizing_factory: OnceLock::new(),
            aot_engine: OnceLock::new(),
            tier: OnceLock::new(),
            code_leases: Default::default(),
        }
    }
    #[cfg(all(test, feature = "interp"))]
    pub(crate) fn with_test_baseline() -> Self {
        let mut reg = Self::new();
        reg.test_baseline_enabled = true;
        reg
    }
    pub(crate) fn register_baseline_engine(
        &self,
        api: z42_abi::component::BaselineEngineApi,
        instance: z42_abi::types::InstanceHandle,
        config: z42_abi::component::AbiBaselineConfig,
    ) -> Result<()> {
        let tier = BaselineTier::create(api, instance, config)?;
        self.baseline
            .set(Box::new(tier))
            .map_err(|_| anyhow::anyhow!("interpreter already registered"))
    }
    #[cfg(feature = "jit-test-support")]
    pub(crate) fn register_baseline(&self, engine: Box<dyn BaselineEngine>) -> Result<()> {
        self.baseline
            .set(engine)
            .map_err(|_| anyhow::anyhow!("interpreter already registered"))
    }
    pub(crate) fn register_jit(&self, engine: &'static dyn Engine, config: JitConfig) -> Result<()> {
        self.jit_config.set(config).map_err(|_| anyhow::anyhow!("JIT policy already registered"))?;
        self.jit_engine.set(engine).map_err(|_| anyhow::anyhow!("JIT already registered"))
    }
    pub(crate) fn register_optimizing_engine(
        &self,
        api: z42_abi::component::OptimizingEngineApi,
        instance: z42_abi::types::InstanceHandle,
        config: JitConfig,
    ) -> Result<()> {
        self.optimizing_factory
            .set(OptimizingFactory { api, instance })
            .map_err(|_| anyhow::anyhow!("optimizing engine already registered"))?;
        self.register_jit(&OPTIMIZING_ENGINE, config)
    }
    pub(crate) fn register_aot_engine(&self, tier: ActiveTier) -> Result<()> {
        self.tier
            .set(tier)
            .map_err(|_| anyhow::anyhow!("a tier backend is already installed on this VM"))?;
        self.aot_engine
            .set(&AOT_ENGINE)
            .map_err(|_| anyhow::anyhow!("AOT engine already registered"))
    }
    pub(crate) fn optimizing_factory(
        &self,
    ) -> Result<(z42_abi::component::OptimizingEngineApi, z42_abi::types::InstanceHandle)> {
        self.optimizing_factory
            .get()
            .map(|f| (f.api, f.instance))
            .ok_or_else(|| anyhow::anyhow!("optimizing engine not registered on this VM"))
    }
    pub(crate) fn is_registered(&self, mode: ExecMode) -> bool {
        match mode {
            ExecMode::Interp => self.baseline.get().is_some(),
            ExecMode::Jit => self.jit_engine.get().is_some(),
            ExecMode::Aot | ExecMode::AotInterp => self.aot_engine.get().is_some(),
            ExecMode::AotJit => self.aot_engine.get().is_some() && self.jit_engine.get().is_some(),
        }
    }
    pub fn jit_config(&self) -> Result<JitConfig> {
        self.jit_config.get().copied().ok_or_else(|| anyhow::anyhow!("JIT policy not registered"))
    }
    pub(crate) fn retain_code(&self, code: std::sync::Arc<dyn Send + Sync>) { self.code_leases.lock().push(code); }
    fn baseline(&self) -> Result<&dyn BaselineEngine> {
        if let Some(engine) = self.baseline.get() {
            return Ok(engine.as_ref());
        }
        #[cfg(all(test, feature = "interp"))]
        if self.test_baseline_enabled {
            return Ok(self.test_baseline.get_or_init(TestBaselineHolder::new).tier());
        }
        bail!("no baseline engine registered on this VM")
    }
    fn invoke_mode(&self, mode: ExecMode, ctx: &VmContext, module: &Module,
        func: &Function, args: &[Value]) -> Result<ExecOutcome> {
        match mode {
            ExecMode::Interp => self.invoke(ctx, module, func, CallArgs::Values(args), &[]),
            ExecMode::Jit => self.jit_engine.get().ok_or_else(|| anyhow::anyhow!("JIT backend unavailable on this VM"))?
                .invoke(ctx, module, func, CallArgs::Values(args), &[]),
            ExecMode::Aot | ExecMode::AotJit | ExecMode::AotInterp => self
                .aot_engine
                .get()
                .ok_or_else(|| anyhow::anyhow!("AOT backend unavailable on this VM"))?
                .invoke(ctx, module, func, CallArgs::Values(args), &[]),
        }
    }
    pub fn tier(&self) -> Option<&ActiveTier> { self.tier.get() }
    pub fn install_tier(&self, tier: ActiveTier) -> Result<(), ActiveTier> { self.tier.set(tier) }
    fn private_plans(&self, assembly: AssemblyId, module: &Arc<Module>) -> Result<Arc<AssemblyPlans>> {
        let plans = self.private.lock().entry(assembly).or_insert_with(|| Arc::new(AssemblyPlans {
            jit: OnceLock::new(),
            tier: OnceLock::new(),
            module: module.clone(),
        })).clone();
        anyhow::ensure!(Arc::ptr_eq(&plans.module, module), "private module identity changed");
        Ok(plans)
    }
    pub(crate) fn invoke_private(
        &self, ctx: &VmContext, assembly: AssemblyId, module: &Arc<Module>, row: usize, args: &[Value],
    ) -> Result<ExecOutcome> {
        let plans = self.private_plans(assembly, module)?;
        let tier = plans.baseline_tier(self, assembly)?;
        let func = module.functions.get(row).ok_or_else(|| anyhow::anyhow!("invalid private function"))?;
        let jit_tier = plans.optimizing_tier(self, ctx);
        ctx.exec().with_execution_context(Some((assembly, &plans)), jit_tier, || {
            if let Some(opt) = jit_tier.and_then(ActiveTier::backend::<OptimizingTier>) {
                // A private row is a local FnId. Count it here only when
                // interpreter entry would just probe an existing compilation.
                if self.jit_config().is_ok_and(|cfg| cfg.interp_tierup == 0)
                    && !args.iter().any(|arg| matches!(arg, Value::Ref { .. }))
                {
                    if let Some(outcome) = opt.try_invoke_by_id(ctx, row, &CallArgs::Values(args), &[]) {
                        return outcome;
                    }
                }
            }
            tier.invoke(ctx, module, func, CallArgs::Values(args), &[])
        })
    }

    #[cfg(feature = "interp")]
    pub(crate) fn resume_private(
        &self, ctx: &VmContext, cur: &crate::object::ObjRef, meta: &crate::object::ContinuationInfo,
        incoming: crate::tasks::async_cont::StepInput,
    ) -> Result<ExecOutcome> {
        // A suspended frame keeps its module live, but ClearCaches may have
        // detached the plans. Release the table lock before asking the loader.
        let cached = self.private.lock().get(&meta.assembly).cloned();
        let plans = match cached {
            Some(plans) => plans,
            None => {
                let module = ctx.loader().assembly_module(meta.assembly)
                    .ok_or_else(|| anyhow::anyhow!("Missing suspended assembly {}", meta.assembly.0))?;
                self.private_plans(meta.assembly, &module)?
            }
        };
        let tier = plans.baseline_tier(self, meta.assembly)?;
        let jit_tier = plans.optimizing_tier(self, ctx);
        ctx.exec().with_execution_context(Some((meta.assembly, &plans)), jit_tier, || {
            tier.resume(ctx, &plans.module, cur, meta, incoming)
        })
    }

    pub(crate) fn reclaim_assembly_plans<'a>(&self, assemblies: impl IntoIterator<Item = &'a AssemblyId>) {
        let mut ids = assemblies.into_iter().peekable();
        if ids.peek().is_none() { return; }
        let mut private = self.private.lock();
        if private.is_empty() { return; }
        // Removing the last Arc can destroy a backend. Detach under the lock,
        // then drop outside it. A single match needs no temporary allocation.
        let Some(first) = ids.find_map(|id| private.remove(id)) else { return };
        let mut rest = Vec::new();
        while !private.is_empty() {
            let Some(plan) = ids.find_map(|id| private.remove(id)) else { break };
            if rest.is_empty() {
                rest.reserve(ids.size_hint().0.min(private.len()) + 1);
            }
            rest.push(plan);
        }
        if let Some(target) = crate::metadata::reflection::unload_index_target(private.len(), private.capacity()) {
            private.shrink_to(target);
        }
        drop(private);
        drop((first, rest));
    }

    #[cfg(test)]
    pub(crate) fn private_plan_count(&self) -> usize {
        self.private.lock().len()
    }

    #[cfg(test)]
    pub(crate) fn private_has_jit_tier(&self, assembly: AssemblyId) -> bool {
        self.private
            .lock()
            .get(&assembly)
            .is_some_and(|plans| plans.jit.get().and_then(|t| t.as_ref()).is_some())
    }

    pub(crate) fn reclaim_baseline_plans(&self, ir_ids: &[u64]) -> usize {
        if ir_ids.is_empty() {
            return 0;
        }
        let mut total = 0usize;
        if let Some(engine) = self.baseline.get() {
            total += engine.reclaim_plans(ir_ids);
        }
        #[cfg(all(test, feature = "interp"))]
        if let Some(holder) = self.test_baseline.get() {
            total += holder.tier().reclaim_plans(ir_ids);
        }
        total
    }
    fn invoke(&self, ctx: &VmContext, module: &Module, func: &Function,
        args: CallArgs<'_>, type_args: &[std::sync::Arc<str>]) -> Result<ExecOutcome> {
        let private_id = ctx.exec().private_assembly();
        if module.private.is_some() && private_id.0 != 0 {
            if let Some(plans) = ctx.exec().active_private_plans() {
                if std::ptr::eq(plans.module.as_ref(), module) {
                    return plans.baseline_tier(self, private_id)?.invoke(ctx, module, func, args, type_args);
                }
            }
        } else if module.private.is_none() && private_id.0 != 0 {
            return ctx.exec().with_execution_context(None, self.tier(), || {
                self.baseline()?.invoke(ctx, module, func, args, type_args)
            });
        }
        self.baseline()?
            .invoke(ctx, module, func, args, type_args)
    }
}

#[cfg(feature = "interp")]
pub(crate) fn baseline(ctx: &VmContext) -> Result<&dyn BaselineEngine> {
    ctx.core().exec().engines.baseline()
}

/// Run a function on the VM's baseline engine and discard the return value.
pub fn run(ctx: &VmContext, module: &Module, func: &Function, args: &[Value]) -> Result<()> {
    run_returning(ctx, module, func, args).map(drop)
}

/// Run a function on the VM's baseline engine with diagnostic top-level framing.
pub fn run_returning(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    args: &[Value],
) -> Result<Option<Value>> {
    super::outcome::diagnostic_entry(ctx, module, &func.name, || invoke(ctx, module, func, args))
}

/// Invoke a function in the requested mode using this VM's registered engine.
pub fn invoke_mode(
    ctx: &VmContext, mode: ExecMode, module: &Module, func: &Function, args: &[Value],
) -> Result<ExecOutcome> {
    ctx.core().exec().engines.invoke_mode(mode, ctx, module, func, args)
}

pub fn invoke(ctx: &VmContext, module: &Module, func: &Function, args: &[Value]) -> Result<ExecOutcome> {
    invoke_args(ctx, module, func, CallArgs::Values(args), &[])
}
pub fn invoke_args(ctx: &VmContext, module: &Module, func: &Function,
    args: CallArgs<'_>, type_args: &[std::sync::Arc<str>]) -> Result<ExecOutcome> {
    ctx.core().exec().engines.invoke(ctx, module, func, args, type_args)
}


#[cfg(test)]
#[path = "engine_tests.rs"]
mod engine_tests;
