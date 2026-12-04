//! Exercise the debugger bridge with an executing interpreter and a concurrent GC pause.
#![cfg(not(target_arch = "wasm32"))]

use std::time::Duration;
use z42::components::abi::{register_static_component, DEBUGGER_COMPONENT, INTERP_COMPONENT};
use z42::components::bridge::{debugger_backend, prepare_debugger, VmContext};
use z42::host::{LoadOptions, LoadedProgram};
use z42::metadata::{Function, Module};
use z42::object::Value;
use z42::threads::safepoint::request_gc_pause;
use z42_zpkg::debug::LineEntry;
use z42_zpkg::ir::FunctionCold;
use z42_zpkg::{BasicBlock, ExecMode, Instruction, Terminator};

const TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn interpreter_runs_in_a_debugger_capable_build_without_a_session() {
    let vm = VmContext::new();
    let module = demo_module();
    let result = z42_interp::run_returning(&vm, &module, &module.functions[0], &[]).unwrap();
    assert_eq!(result, Some(Value::I64(42)));
}

#[test]
fn interpreter_program_explicitly_prepares_one_debugger() {
    use z42_zpkg::format::{ZBC_MAGIC, ZBC_VERSION_MAJOR, ZBC_VERSION_MINOR};
    register_debugger();
    let mut bytes = [0; 16];
    bytes[..4].copy_from_slice(&ZBC_MAGIC);
    bytes[4..6].copy_from_slice(&ZBC_VERSION_MAJOR.to_le_bytes());
    bytes[6..8].copy_from_slice(&ZBC_VERSION_MINOR.to_le_bytes());
    let mut program = LoadedProgram::load_bytes(
        &bytes,
        LoadOptions {
            mode: ExecMode::Interp,
            ..Default::default()
        },
    )
    .unwrap();
    let session = program.prepare_debugger().unwrap();
    assert!(session.wait_for_stop(Duration::ZERO).is_none());
    assert!(program.prepare_debugger().is_err());
}

#[test]
fn source_breakpoints_stop_before_instruction_and_terminator_and_allow_gc() {
    let module = demo_module();
    let owner = VmContext::new();
    // The backend is statically linked and installed before spawning the worker.
    register_debugger();
    let session = unsafe { prepare_debugger(&owner) }.unwrap();
    session.set_breakpoints("demo.z42".into(), [10, 11]);
    std::thread::scope(|scope| {
        let session = session;
        let core = owner.core_arc();
        let worker = scope.spawn(move || {
            let vm = VmContext::new_with_core(core);
            z42_interp::run_returning(&vm, &module, &module.functions[0], &[]).unwrap()
        });

        for line in [10, 11] {
            let stop = session.wait_for_stop(TIMEOUT).unwrap();
            let stack = stop.stack();
            assert_eq!(stack.len(), 1);
            assert_eq!(&*stack[0].func_name, "Demo.Main()");
            assert_eq!(&*stack[0].file, "demo.z42");
            assert_eq!(stack[0].line, line);
            let gc_pause = request_gc_pause(&owner).expect("debugger parked the mutator for GC");
            assert!(owner.heap().collect_full().kind.is_some());
            drop(gc_pause);
            stop.resume();
        }
        assert_eq!(worker.join().unwrap(), Some(Value::I64(42)));
    });
}

#[test]
fn dropping_session_resumes_all_workers_and_disarms_later_breakpoints() {
    let module = demo_module();
    let owner = VmContext::new();
    // The backend is statically linked and installed before spawning the workers.
    register_debugger();
    let session = unsafe { prepare_debugger(&owner) }.unwrap();
    session.set_breakpoints("demo.z42".into(), [10, 11]);
    std::thread::scope(|scope| {
        let session = session;
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let core = owner.core_arc();
                let module = &module;
                scope.spawn(move || {
                    let vm = VmContext::new_with_core(core);
                    z42_interp::run_returning(&vm, module, &module.functions[0], &[]).unwrap()
                })
            })
            .collect();
        let first = session.wait_for_stop(TIMEOUT).unwrap();
        let second = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(first.stack()[0].line, 10);
        assert_eq!(second.stack()[0].line, 10);
        first.resume();
        let next = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(next.stack()[0].line, 11);
        drop(session);
        assert!(!debugger_backend(&owner).unwrap().is_enabled());
        for worker in workers {
            assert_eq!(worker.join().unwrap(), Some(Value::I64(42)));
        }
        // The caller can retain snapshots after the session disconnects.
        assert_eq!(second.stack()[0].line, 10);
        assert_eq!(next.stack()[0].line, 11);
    });
}

fn register_debugger() {
    if std::env::var_os("Z42_TEST_DYNAMIC_DEBUGGER").is_some() {
        return;
    }
    static REGISTRATION: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    REGISTRATION.get_or_init(|| unsafe {
        register_static_component(INTERP_COMPONENT, z42_interp::component::z42_interp_init)
            .unwrap();
        register_static_component(
            DEBUGGER_COMPONENT,
            z42_debugger::component::z42_debugger_init,
        )
        .unwrap();
    });
}

fn demo_module() -> Module {
    let function = Function::new(z42_zpkg::ir::Function {
        name: "Demo.Main".into(),
        param_count: 0,
        ret_type: "i64".into(),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![Instruction::ConstI64 { dst: 0, val: 42 }],
            terminator: Terminator::Ret { reg: Some(0) },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xff,
        max_reg: 1,
        cold: Some(Box::new(FunctionCold {
            line_table: [10, 11]
                .into_iter()
                .enumerate()
                .map(|(instr, line)| LineEntry {
                    block: 0,
                    instr: instr as u32,
                    line,
                    file: Some("demo.z42".into()),
                    column: 1,
                })
                .collect(),
            ..Default::default()
        })),
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: None,
    });
    Module::new(
        z42_zpkg::image::ModuleData {
            name: "Demo".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index: Default::default(),
        },
        vec![function],
        Default::default(),
    )
}
