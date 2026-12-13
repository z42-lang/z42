//! End-to-end white-box JIT tests exercising Core `exec::jit_rt` + pure C ABI `z42-jit`.

pub(super) mod test_support {
    use crate::exec::jit_rt::state::JitRuntime;
    use crate::exec::outcome::ExecOutcome;
    use crate::exec::JitConfig;
    use crate::metadata::{Function, Module};
    use crate::object::Value;
    use crate::vm::VmContext;

    pub(super) fn ensure_baseline(vm: &VmContext) -> anyhow::Result<()> {
        if vm.core().exec().engines.jit_compiler().is_ok() {
            return Ok(());
        }
        use crate::components::abi::{ComponentInterface, ComponentStatus, InterfaceRef, JitCompilerApi};
        let desc = unsafe { &*z42_jit::z42_jit_init() };
        let query = desc.query_interface.ok_or_else(|| anyhow::anyhow!("z42-jit missing query_interface"))?;
        let mut iface = InterfaceRef::NONE;
        let st = unsafe { query(core::ptr::null_mut(), JitCompilerApi::ID, JitCompilerApi::VERSION, &mut iface) };
        anyhow::ensure!(st == ComponentStatus::OK && !iface.api.is_null(), "z42-jit query_interface failed");
        let api = unsafe { *iface.api.cast::<JitCompilerApi>() };
        vm.core().exec().engines.register_jit_compiler(
            &crate::exec::jit_rt::engine::ENGINE, api, crate::config::runtime_config().jit_config(),
        )
    }

    pub(super) fn install<'a>(
        vm: &'a VmContext,
        module: &Module,
        config: JitConfig,
    ) -> anyhow::Result<&'a JitRuntime> {
        ensure_baseline(vm)?;
        crate::exec::jit_rt::state::install(vm, module, config)
    }

    pub(super) fn install_tuned<'a>(
        vm: &'a VmContext,
        module: &Module,
        tune: impl FnOnce(&mut JitRuntime),
    ) -> &'a JitRuntime {
        ensure_baseline(vm).expect("baseline + jit");
        crate::exec::jit_rt::state::install_tuned_raw(vm, module, tune)
    }

    pub(super) fn invoke_baseline(
        vm: &VmContext,
        module: &Module,
        function: &Function,
        args: &[Value],
    ) -> anyhow::Result<ExecOutcome> {
        ensure_baseline(vm)?;
        crate::exec::invoke(vm, module, function, args)
    }
}

mod arith_guard_tests;
mod closure_tests;
mod field_ic_tests;
mod forward_cross_tests;
mod generic_call_tests;
mod ic_tests;
mod lazy_load_tests;
mod lazy_tests;
mod qualified_cross_tests;
mod runtime_tests;
mod static_field_tests;
mod str_intrinsics_tests;
mod term_tests;
