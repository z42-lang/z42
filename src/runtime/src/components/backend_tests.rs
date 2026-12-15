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

#[cfg(feature = "jit")]
mod engine_contract {
    use z42_engine::{CallArgs, Engine, Host};
    use z42_interp::engine::{Interpreter, InterpreterHost};
    use z42_jit_client::engine::{JitEngine, JitHost};

    // No VM, GC, loader or machine code. Both backends must work with the same host.
    struct Mock;
    impl Host for Mock {
        type Context = ();
        type Module = ();
        type Function = bool;
        type Value = u32;
        type TypeArg = u32;
        type Outcome = u32;
        type Error = &'static str;
    }

    type Output = z42_engine::Outcome<Mock>;

    impl InterpreterHost for Mock {
        fn plain(_: &(), _: &(), _: &bool, v: &[u32]) -> Output { Ok(v[0]) }
        fn generic(_: &(), _: &(), _: &bool, v: &[u32], types: &[u32]) -> Output {
            Ok(v[0] + types[0])
        }
        fn registers(_: &(), _: &(), _: &bool, regs: &[u32], indices: &[u32], types: &[u32]) -> Output {
            Ok(regs[indices[0] as usize] + types[0])
        }
        fn receiver(ctx: &(), m: &(), f: &bool, receiver: &u32, regs: &[u32],
            indices: &[u32], types: &[u32]) -> Output {
            Ok(receiver + Self::registers(ctx, m, f, regs, indices, types)?)
        }
    }

    impl JitHost for Mock {
        type Config = ();
        type Runtime = ();
        type Entry = ();
        fn config(_: &()) -> Result<(), &'static str> { Ok(()) }
        fn install<'a>(ctx: &'a (), _: &(), _: ()) -> Result<&'a (), &'static str> { Ok(ctx) }
        fn resolve<'a>(_: &(), rt: &'a (), compiled: &bool) -> Option<&'a ()> {
            compiled.then_some(rt)
        }
        fn enter(_: &(), _: &(), _: CallArgs<'_, u32>, types: &[u32]) -> Output {
            types.first().copied().ok_or("native error")
        }
        fn baseline(ctx: &(), m: &(), f: &bool, args: CallArgs<'_, u32>, types: &[u32]) -> Output {
            Engine::<Mock>::invoke(&Interpreter, ctx, m, f, args, types)
        }
    }

    #[test]
    fn both_engines_preserve_the_borrowed_call_shape_on_miss() {
        let regs = &[1, 35];
        let indices = &[1];
        for engine in [&Interpreter as &dyn Engine<Mock>, &JitEngine] {
            let call = |args, types: &[u32]| engine.invoke(&(), &(), &false, args, types);
            assert_eq!(call(CallArgs::Values(regs), &[]), Ok(1));
            assert_eq!(call(CallArgs::Values(regs), &[2]), Ok(3));
            assert_eq!(call(CallArgs::Registers { regs, indices }, &[2]), Ok(37));
            assert_eq!(call(CallArgs::Receiver { receiver: 5, regs, indices }, &[2]), Ok(42));
        }
    }

    #[test]
    fn native_success_and_error_are_both_terminal() {
        let engine: &dyn Engine<Mock> = &JitEngine;
        let args = CallArgs::Values(&[1]);
        assert_eq!(engine.invoke(&(), &(), &true, args, &[42]), Ok(42));
        assert_eq!(engine.invoke(&(), &(), &true, args, &[]), Err("native error"));
    }
}
