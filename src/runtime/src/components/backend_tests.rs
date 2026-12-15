use super::api::*;
use crate::components::abi::*;
use crate::host::{LoadedProgram, LoadOptions, ExecMode};
use crate::vm::VmContext;
fn load(mode: ExecMode, backends: BackendOptions) -> anyhow::Result<LoadedProgram> {
    LoadedProgram::load_bytes_with_components(&crate::loader::test_support::empty_zbc(), LoadOptions {
        mode, ..Default::default()
    }, crate::vm::assembly::ComponentInputs { backends, ..Default::default() })
}
fn failure(mode: ExecMode, options: BackendOptions) -> String {
    format!("{:#}", load(mode, options).err().expect("backend selection must fail"))
}
#[test]
fn interpreter_mode_installs_only_the_baseline_and_workers_share_it() {
    let program = load(ExecMode::Interp, BackendOptions::default()).unwrap();
    assert!(component_ids(program.context()).is_empty());
    assert!(execution_registered(program.context(), ExecMode::Interp));
    assert!(crate::exec::current_tier(program.context()).is_none());
    let worker = VmContext::new_with_core(program.context().core_arc());
    assert!(component_ids(&worker).is_empty());
    assert!(execution_registered(&worker, ExecMode::Interp));
    assert!(crate::exec::current_tier(&worker).is_none());
}
#[test]
fn explicit_disable_and_missing_dynamic_library_fail() {
    if super::backends::jit_supported() {
        let off = BackendOptions { jit: BackendSource::Disabled };
        assert!(failure(ExecMode::Jit, off).contains("JIT backend is disabled"));
        let missing = std::env::temp_dir().join("z42-backend-missing-test").join("never-created.so");
        let options = BackendOptions { jit: BackendSource::Dynamic(missing) };
        assert!(failure(ExecMode::Jit, options).contains("was not found"));
    }
}

#[test]
fn missing_debugger_library_reports_the_debugger_source() {
    let missing = std::env::temp_dir().join("z42-backend-missing-test").join("libz42_debugger.so");
    let error = super::backends::select(
        ComponentOptions::default(),
        &BackendSource::Dynamic(missing),
        DEBUGGER_COMPONENT,
        "debugger",
        &Default::default(),
    ).err().expect("missing debugger must fail");
    assert!(error.to_string().contains("debugger backend unavailable"));
}
#[cfg(not(all(feature = "jit", z42_jit_supported)))]
#[test]
fn absent_static_jit_is_an_error_without_fallback() {
    let options = BackendOptions { jit: BackendSource::Linked };
    let error = failure(ExecMode::Jit, options);
    assert!(error.contains(if super::backends::jit_supported() { "not statically linked" } else { "unsupported on this target" }), "{error}");
}

#[cfg(not(feature = "external-interp"))]
#[test]
fn interpreter_does_not_probe_an_unavailable_compiler_source() {
    let missing = std::env::temp_dir().join("z42-backend-missing-test").join("never-created.so");
    let program = load(ExecMode::Interp, BackendOptions { jit: BackendSource::Dynamic(missing) }).unwrap();
    let vm = program.context();
    assert!(execution_registered(vm, ExecMode::Interp));
    assert!(!execution_registered(vm, ExecMode::Jit));
    assert!(jit_compiler(vm).unwrap().is_none());
    assert!(crate::exec::current_tier(vm).is_none());
}
