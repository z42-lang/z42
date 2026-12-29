//! White-box cross-engine execution tests (baseline interpreter + optimizing JIT parity)
//! exercising Core's `BaselineEngineApi` / `OptimizingEngineApi` and `ServiceLocator`
//! against internal Core fixtures (`VmContext`, `Module`, `Function`).

#[cfg(feature = "interp")]
mod baseline_tests;

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
pub(super) mod test_support {
    use core::ffi::c_void;

    use z42_abi::component::Z42_COMPONENT_ID_JIT;
    use z42_abi::types::{EngineHandle, FuncHandle, ThreadHandle};

    use crate::exec::args::CallArgs;
    use crate::exec::engine::{install_optimizing_tier, OptimizingTier};
    use crate::exec::outcome::{diagnostic_entry, ExecOutcome};
    use crate::exec::{current_tier, JitConfig, ActiveTier, TierTarget};
    use crate::metadata::{Function, Module};
    use crate::object::Value;
    use crate::vm::VmContext;
    use crate::zpkg::ExecMode;

    pub(super) fn default_config() -> JitConfig {
        crate::config::runtime_config().jit_config()
    }

    pub(super) fn ensure_optimizing(vm: &VmContext) -> anyhow::Result<()> {
        if !vm.core().exec().engines.is_registered(ExecMode::Jit) {
            // SAFETY: `z42_jit::z42_jit_init` is statically linked into the test binary
            // and satisfies the static component descriptor contract.
            unsafe {
                crate::components::bridge::test_bind_execution(
                    vm,
                    Some((Z42_COMPONENT_ID_JIT, z42_jit::z42_jit_init)),
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn install<'a>(
        vm: &'a VmContext,
        module: &Module,
        config: JitConfig,
    ) -> anyhow::Result<&'a OptimizingTier> {
        ensure_optimizing(vm)?;
        install_optimizing_tier(vm, module, config)
    }

    pub(super) fn install_with_threshold<'a>(
        vm: &'a VmContext,
        module: &Module,
        threshold: u32,
    ) -> &'a OptimizingTier {
        let mut cfg = default_config();
        cfg.threshold = threshold;
        install(vm, module, cfg).expect("install optimizing tier")
    }

    pub(super) fn install_with_thresholds<'a>(
        vm: &'a VmContext,
        module: &Module,
        threshold: u32,
        interp_tierup: u32,
        osr_threshold: u32,
    ) -> &'a OptimizingTier {
        let mut cfg = default_config();
        cfg.threshold = threshold;
        cfg.interp_tierup = interp_tierup;
        cfg.osr_threshold = osr_threshold;
        install(vm, module, cfg).expect("install optimizing tier")
    }

    #[inline]
    pub(super) fn tier_api(vm: &VmContext) -> Option<&ActiveTier> {
        current_tier(vm)
    }

    #[inline]
    pub(super) fn optimizing_tier(vm: &VmContext) -> Option<&OptimizingTier> {
        current_tier(vm)?.backend::<OptimizingTier>()
    }

    #[inline]
    pub(super) fn engine_handle(vm: &VmContext) -> EngineHandle {
        current_tier(vm)
            .expect("JIT tier installed on this thread")
            .raw_engine()
            .cast_mut()
    }

    #[inline]
    pub(super) fn thread_handle(vm: &VmContext) -> ThreadHandle {
        (vm as *const VmContext).cast::<c_void>()
    }

    #[inline]
    pub(super) fn func_handle(func: &Function) -> FuncHandle {
        (func as *const Function).cast::<c_void>()
    }

    pub(super) fn resolve_id(vm: &VmContext, fn_id: usize) -> bool {
        unsafe { z42_jit::test_hooks::resolve_fn_by_id(engine_handle(vm), thread_handle(vm), fn_id) }
    }

    pub(super) fn resolve_id_tiered(vm: &VmContext, fn_id: usize) -> bool {
        unsafe {
            z42_jit::test_hooks::resolve_fn_by_id_tiered(
                engine_handle(vm),
                thread_handle(vm),
                fn_id,
            )
        }
    }

    pub(super) fn resolve_name(vm: &VmContext, module: &Module, name: &str) -> bool {
        let Some(id) = crate::exec::ops::call::callback_id(vm, module, name) else {
            return false;
        };
        resolve_id(vm, id)
    }

    pub(super) fn resolve_osr(vm: &VmContext, fn_id: usize, header: usize) -> bool {
        unsafe {
            z42_jit::test_hooks::resolve_osr_entry(
                engine_handle(vm),
                thread_handle(vm),
                fn_id,
                header,
            )
        }
    }

    pub(super) fn is_compiled(vm: &VmContext, fn_id: usize) -> bool {
        unsafe { z42_jit::test_hooks::is_compiled(engine_handle(vm), fn_id) }
    }

    pub(super) fn slot_probe(vm: &VmContext, fn_id: usize) -> (u32, bool) {
        unsafe { z42_jit::test_hooks::slot_probe(engine_handle(vm), fn_id) }
    }

    pub(super) fn compiled_code_addr(vm: &VmContext, fn_id: usize) -> usize {
        unsafe { z42_jit::test_hooks::compiled_code_addr(engine_handle(vm), fn_id) }
    }

    pub(super) fn fn_of<'a>(vm: &'a VmContext, fn_id: usize) -> Option<&'a Function> {
        let ptr = unsafe { z42_jit::test_hooks::fn_of(engine_handle(vm), thread_handle(vm), fn_id) };
        unsafe { ptr.cast::<Function>().as_ref() }
    }

    pub(super) fn id_of_func(vm: &VmContext, func: &Function) -> Option<usize> {
        unsafe {
            z42_jit::test_hooks::id_of_func(
                engine_handle(vm),
                thread_handle(vm),
                func_handle(func),
            )
        }
    }

    pub(super) fn run_fn(vm: &VmContext, entry_name: &str) -> anyhow::Result<()> {
        let tier = optimizing_tier(vm)
            .ok_or_else(|| anyhow::anyhow!("JIT: no JIT installed on this VM"))?;
        let _heap_guard = crate::gc::ambient::HeapGuard::enter(vm.heap());
        // SAFETY: the installed tier's module outlives test execution.
        let module = unsafe { &*tier.module_ptr() };
        diagnostic_entry(vm, module, entry_name, || {
            if let Some((_, func)) = module.function_row(entry_name) {
                return tier.invoke_entry(vm, module, func, &[]);
            }
            let func = vm
                .loader()
                .try_lookup_function(entry_name)
                .ok_or_else(|| anyhow::anyhow!("JIT: entry `{entry_name}` not found"))?;
            tier.invoke_entry(vm, module, &func, &[])
        })
        .map(drop)
    }

    pub(super) fn invoke_host(
        vm: &VmContext,
        module: &Module,
        func: &Function,
        args: &[Value],
        config: JitConfig,
    ) -> anyhow::Result<ExecOutcome> {
        let tier = install(vm, module, config)?;
        tier.invoke_entry(vm, module, func, args)
    }

    pub(super) fn call_fn(
        vm: &VmContext,
        module: &Module,
        func: &Function,
        args: &[Value],
    ) -> anyhow::Result<ExecOutcome> {
        let tier = optimizing_tier(vm)
            .ok_or_else(|| anyhow::anyhow!("JIT: no JIT installed on this VM"))?;
        tier.invoke_entry(vm, module, func, args)
    }

    pub(super) fn call_compiled_with_mta(
        vm: &VmContext,
        site_id: usize,
        args: &[Value],
        mta: &[std::sync::Arc<str>],
    ) -> anyhow::Result<ExecOutcome> {
        let tier = current_tier(vm).expect("JIT tier installed");
        tier.invoke(vm, TierTarget::Site(site_id), CallArgs::Values(args), mta)
            .expect("site must already be compiled")
    }

    pub(super) fn invoke_baseline(
        vm: &VmContext,
        module: &Module,
        function: &Function,
        args: &[Value],
    ) -> anyhow::Result<ExecOutcome> {
        crate::exec::invoke(vm, module, function, args)
    }
}

macro_rules! jit_parity_mods {
    ($($m:ident),* $(,)?) => {
        $(
            #[cfg(all(
                feature = "jit",
                any(target_arch = "x86_64", target_arch = "aarch64"),
                any(target_os = "linux", target_os = "macos", target_os = "windows")
            ))]
            mod $m;
        )*
    };
}

jit_parity_mods!(
    arith_guard_tests,
    closure_tests,
    direct_call_tests,
    field_ic_tests,
    forward_cross_tests,
    generic_call_tests,
    guarded_append_tests,
    guarded_index_get_tests,
    lazy_load_tests,
    lazy_tests,
    packed_bytes_tests,
    qualified_cross_tests,
    ref_pin_tests,
    runtime_tests,
    static_field_tests,
    str_intrinsics_tests,
    term_tests,
    type_check_ic_tests,
);
