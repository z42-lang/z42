//! Exercise the debugger bridge with an executing interpreter and a concurrent GC pause.
#![cfg(not(target_arch = "wasm32"))]

use std::time::Duration;
use z42::components::abi::{register_static_component, Z42_COMPONENT_ID_DEBUGGER};
use z42::components::bridge::{debugger_backend, prepare_debugger, VmContext};
use z42::host::{DebugRegisterValue, DebugStopReason, LoadOptions, LoadedProgram, DebugStepMode};
use z42::metadata::{Function, Module};
use z42::object::Value;
use z42::threads::safepoint::request_gc_pause;
use z42::zpkg::debug::LineEntry;
use z42::zpkg::ir::{ArrayNewLitInsn, FunctionCold};
use z42::zpkg::{BasicBlock, CallInsn, ExecMode, Instruction, Terminator};

const TIMEOUT: Duration = Duration::from_secs(10);

#[test]
fn stop_registers_are_bounded_owned_and_captured_before_execution() {
    use DebugRegisterValue::*;

    register_debugger();
    let owner = VmContext::new();
    let prefix = "x".repeat(255);
    let function = function(
        "Demo.Main",
        vec![
            Instruction::ConstI64 { dst: 0, val: 42 },
            Instruction::ConstStr { dst: 1, idx: 0 },
            Instruction::ArrayNewLit(Box::new(ArrayNewLitInsn {
                dst: 2,
                elems: Box::new([0]),
                element_type: "long".into(),
                stack_alloc: false,
            })),
        ],
        &[(0, 10), (3, 11)],
        300,
    );
    let module = module_with_strings(vec![function], vec![format!("{prefix}界")]);
    let session = unsafe { prepare_debugger(&owner) }.unwrap();
    session.set_breakpoints("demo.z42".into(), [10, 11]);
    std::thread::scope(|scope| {
        let session = session;
        let core = owner.core_arc();
        let worker = scope.spawn(move || {
            let vm = VmContext::new_with_core(core);
            z42::components::bridge::test_interp_run_returning(&vm, &module, &module.functions[0], &[]).unwrap()
        });
        let before = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(before.stack()[0].line, 10);
        assert_eq!(&before.registers().values[..3], &[Null, Null, Null]);
        before.resume();

        let after = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(after.stack()[0].line, 11);
        let registers = after.registers();
        assert_eq!(registers.total, 300);
        assert_eq!(registers.values.len(), 256);
        let gc_pause = request_gc_pause(&owner).expect("the stopped worker is GC-safe");
        assert!(owner.heap().collect_full().kind.is_some());
        drop(gc_pause);
        drop(session);
        assert_eq!(worker.join().unwrap(), Some(Value::I64(42)));
        assert_eq!(
            &registers.values[..3],
            &[
                I64(42),
                String {
                    text: prefix,
                    truncated: true
                },
                Opaque
            ],
        );
    });
}

#[test]
fn pause_all_holds_existing_stops_and_threads_that_enter_later() {
    register_debugger();
    let owner = VmContext::new();
    let module = demo_module();
    let session = unsafe { prepare_debugger(&owner) }.unwrap();
    session.set_breakpoints("demo.z42".into(), [10]);
    let (done, results) = std::sync::mpsc::channel();
    let run = |core| {
        let vm = VmContext::new_with_core(core);
        let value = z42::components::bridge::test_interp_run_returning(&vm, &module, &module.functions[0], &[]).unwrap();
        done.send(value).unwrap();
    };

    std::thread::scope(|scope| {
        let session = session;
        let core = owner.core_arc();
        scope.spawn(move || run(core));
        let breakpoint = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(breakpoint.reason(), DebugStopReason::Breakpoint);
        session.request_pause_all();
        assert!(session.wait_until_all_paused(Duration::ZERO));

        let core = owner.core_arc();
        scope.spawn(move || run(core));
        let entrant = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(entrant.reason(), DebugStopReason::PauseAll);
        assert_ne!(breakpoint.thread_id(), entrant.thread_id());
        assert_eq!(session.threads().len(), 2);
        assert!(session.wait_until_all_paused(TIMEOUT));
        breakpoint.resume();
        entrant.step(DebugStepMode::Into);
        assert_eq!(session.threads().len(), 2);
        assert!(session.wait_until_all_paused(Duration::ZERO));
        assert_eq!(
            results.recv_timeout(Duration::from_millis(50)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout),
        );

        let gc_pause = request_gc_pause(&owner).expect("both stopped workers are GC-safe");
        assert!(owner.heap().collect_full().kind.is_some());
        drop(gc_pause);
        session.resume_all();
        for _ in 0..2 {
            assert_eq!(results.recv_timeout(TIMEOUT).unwrap(), Some(Value::I64(42)));
        }
        assert!(session.threads().is_empty());
        assert!(!session.wait_until_all_paused(Duration::ZERO));
    });
}

#[test]
fn disconnect_releases_a_worker_from_pause_all() {
    register_debugger();
    let owner = VmContext::new();
    let module = demo_module();
    let session = unsafe { prepare_debugger(&owner) }.unwrap();
    session.request_pause_all();
    assert!(session.wait_until_all_paused(Duration::ZERO));
    std::thread::scope(|scope| {
        let session = session;
        let core = owner.core_arc();
        let worker = scope.spawn(move || {
            let vm = VmContext::new_with_core(core);
            z42::components::bridge::test_interp_run_returning(&vm, &module, &module.functions[0], &[]).unwrap()
        });
        let stop = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(stop.reason(), DebugStopReason::PauseAll);
        drop(session);
        assert_eq!(worker.join().unwrap(), Some(Value::I64(42)));
        assert_eq!(stop.reason(), DebugStopReason::PauseAll);
    });
}

#[test]
fn thread_pause_only_stops_the_selected_interpreter_context() {
    register_debugger();
    let owner = VmContext::new();
    let module = demo_module();
    let session = unsafe { prepare_debugger(&owner) }.unwrap();
    assert!(session.threads().is_empty());
    session.set_breakpoints("demo.z42".into(), [10]);
    let (done, results) = std::sync::mpsc::channel();

    std::thread::scope(|scope| {
        let session = session;
        for _ in 0..2 {
            let core = owner.core_arc();
            let module = &module;
            let done = done.clone();
            scope.spawn(move || {
                let vm = VmContext::new_with_core(core);
                let result =
                    z42::components::bridge::test_interp_run_returning(&vm, module, &module.functions[0], &[]).unwrap();
                done.send(result).unwrap();
            });
        }

        let target = session.wait_for_stop(TIMEOUT).unwrap();
        let other = session.wait_for_stop(TIMEOUT).unwrap();
        let target_id = target.thread_id();
        let other_id = other.thread_id();
        assert_ne!(target_id, other_id);
        let mut expected = [target_id, other_id];
        expected.sort();
        assert_eq!(session.threads(), expected);

        assert!(session.request_thread_pause(target_id));
        assert!(session.request_thread_pause(target_id));
        other.resume();
        assert_eq!(results.recv_timeout(TIMEOUT).unwrap(), Some(Value::I64(42)));
        assert_eq!(session.threads(), [target_id]);
        assert!(!session.request_thread_pause(other_id));

        target.resume();
        let stop = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(stop.thread_id(), target_id);
        assert_eq!(stop.reason(), DebugStopReason::Pause);
        assert_eq!(stop.stack()[0].line, 11);
        stop.resume();
        assert_eq!(results.recv_timeout(TIMEOUT).unwrap(), Some(Value::I64(42)));
        assert!(session.threads().is_empty());
        assert!(!session.request_thread_pause(target_id));
    });
}

#[test]
fn interpreter_runs_in_a_debugger_capable_build_without_a_session() {
    let vm = VmContext::new();
    unsafe { z42::components::bridge::test_bind_baseline(&vm, z42_interp::z42_interp_init).unwrap() };
    let module = demo_module();
    let result = z42::components::bridge::test_interp_run_returning(&vm, &module, &module.functions[0], &[]).unwrap();
    assert_eq!(result, Some(Value::I64(42)));
}

#[test]
fn interpreter_program_explicitly_prepares_one_debugger() {
    use z42::zpkg::format::{ZBC_MAGIC, ZBC_VERSION_MAJOR, ZBC_VERSION_MINOR};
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
            z42::components::bridge::test_interp_run_returning(&vm, &module, &module.functions[0], &[]).unwrap()
        });

        for line in [10, 11] {
            let stop = session.wait_for_stop(TIMEOUT).unwrap();
            assert_eq!(stop.reason(), DebugStopReason::Breakpoint);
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
    session.set_breakpoints("demo.z42".into(), [10]);
    std::thread::scope(|scope| {
        let session = session;
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let core = owner.core_arc();
                let module = &module;
                scope.spawn(move || {
                    let vm = VmContext::new_with_core(core);
                    z42::components::bridge::test_interp_run_returning(&vm, module, &module.functions[0], &[]).unwrap()
                })
            })
            .collect();
        let first = session.wait_for_stop(TIMEOUT).unwrap();
        let second = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(first.stack()[0].line, 10);
        assert_eq!(second.stack()[0].line, 10);
        assert_ne!(first.thread_id(), second.thread_id());
        assert_eq!(first.task_id(), None);
        let stepping = first.thread_id();
        first.step(DebugStepMode::Into);
        let next = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(next.stack()[0].line, 11);
        assert_eq!(next.thread_id(), stepping);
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

#[test]
fn steps_into_out_of_and_over_calls() {
    let call = || {
        Instruction::Call(Box::new(CallInsn {
            dst: 0,
            func: "Demo.Callee".into(),
            args: Box::new([]),
            method_type_args: Box::new([]),
        }))
    };
    let module = module(vec![
        function(
            "Demo.Main",
            vec![
                call(),
                Instruction::ConstI64 { dst: 0, val: 0 },
                call(),
                call(),
            ],
            &[(0, 10), (2, 11), (3, 12), (4, 13)],
            1,
        ),
        function(
            "Demo.Callee",
            vec![Instruction::ConstI64 { dst: 0, val: 42 }],
            &[(0, 20), (1, 21)],
            1,
        ),
    ]);
    register_debugger();
    let owner = VmContext::with_module(module);
    let core = owner.core_arc();
    let session = unsafe { prepare_debugger(&owner) }.unwrap();
    session.set_breakpoints("demo.z42".into(), [10]);
    let (done, results) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let session = session;
        let worker = scope.spawn(move || {
            let vm = VmContext::new_with_core(core);
            let module = vm.module().unwrap();
            let result = z42::components::bridge::test_interp_run_returning(&vm, module, &module.functions[0], &[]).unwrap();
            done.send(result).unwrap();
        });
        for (line, depth, mode) in [
            (10, 1, DebugStepMode::Into),
            (20, 2, DebugStepMode::Out),
            (11, 1, DebugStepMode::Over),
        ] {
            let stop = session.wait_for_stop(TIMEOUT).unwrap();
            assert_eq!(stop.stack().len(), depth);
            assert_eq!(stop.stack()[depth - 1].line, line);
            stop.step(mode);
        }
        let stop = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(stop.stack()[0].line, 12);
        assert_eq!(stop.reason(), DebugStopReason::Step);
        session.set_breakpoints("demo.z42".into(), [20]);
        stop.step(DebugStepMode::Over);
        let stop = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(stop.stack()[1].line, 20);
        assert_eq!(stop.reason(), DebugStopReason::Breakpoint);
        session.set_breakpoints("demo.z42".into(), []);
        stop.resume();
        assert_eq!(results.recv_timeout(TIMEOUT).unwrap(), Some(Value::I64(42)));
        worker.join().unwrap();
    });
}

#[test]
fn pause_requests_coalesce_and_stop_unsymbolicated_execution() {
    register_debugger();
    let owner = VmContext::new();
    let module = module(vec![function(
        "Demo.Main",
        vec![Instruction::ConstI64 { dst: 0, val: 42 }],
        &[],
        1,
    )]);
    let session = unsafe { prepare_debugger(&owner) }.unwrap();
    session.request_pause();
    session.request_pause();
    let (done, results) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let session = session;
        for _ in 0..2 {
            let core = owner.core_arc();
            let module = &module;
            let done = done.clone();
            scope.spawn(move || {
                let vm = VmContext::new_with_core(core);
                let result =
                    z42::components::bridge::test_interp_run_returning(&vm, module, &module.functions[0], &[]).unwrap();
                done.send(result).unwrap();
            });
        }
        let first = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(first.reason(), DebugStopReason::Pause);
        assert_eq!(first.stack()[0].line, 0);
        assert_eq!(first.stack()[0].offset, 0);
        // The other worker completes while the request's winner is parked.
        assert_eq!(results.recv_timeout(TIMEOUT).unwrap(), Some(Value::I64(42)));
        let gc_pause = request_gc_pause(&owner).expect("manually stopped thread is GC-safe");
        assert!(owner.heap().collect_full().kind.is_some());
        drop(gc_pause);

        // A new request during execution can stop at the next boundary.
        session.request_pause();
        first.resume();
        let second = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(second.reason(), DebugStopReason::Pause);
        assert_eq!(second.stack()[0].offset, 1);
        second.resume();
        assert_eq!(results.recv_timeout(TIMEOUT).unwrap(), Some(Value::I64(42)));
    });
}

#[test]
fn finished_execution_clears_the_step_before_the_next_invocation() {
    register_debugger();
    let owner = VmContext::new();
    let core = owner.core_arc();
    let session = unsafe { prepare_debugger(&owner) }.unwrap();
    session.set_breakpoints("demo.z42".into(), [11]);
    let (done, results) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let session = session;
        let worker = scope.spawn(move || {
            let vm = VmContext::new_with_core(core);
            let module = demo_module();
            for _ in 0..2 {
                let result =
                    z42::components::bridge::test_interp_run_returning(&vm, &module, &module.functions[0], &[]).unwrap();
                done.send(result).unwrap();
            }
        });
        let stop = session.wait_for_stop(TIMEOUT).unwrap();
        assert_eq!(stop.stack()[0].line, 11);
        session.set_breakpoints("demo.z42".into(), []);
        stop.step(DebugStepMode::Into);
        for _ in 0..2 {
            assert_eq!(results.recv_timeout(TIMEOUT).unwrap(), Some(Value::I64(42)));
        }
        worker.join().unwrap();
    });
}

fn register_debugger() {
    if std::env::var_os("Z42_TEST_DYNAMIC_DEBUGGER").is_some() {
        return;
    }
    static REGISTRATION: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    REGISTRATION.get_or_init(|| unsafe {
        register_static_component(
            z42::components::abi::Z42_COMPONENT_ID_INTERP,
            z42_interp::z42_interp_init,
        )
        .unwrap();
        register_static_component(
            Z42_COMPONENT_ID_DEBUGGER,
            z42_debugger::component::z42_debugger_init,
        )
        .unwrap();
    });
}

fn demo_module() -> Module {
    module(vec![function(
        "Demo.Main",
        vec![Instruction::ConstI64 { dst: 0, val: 42 }],
        &[(0, 10), (1, 11)],
        1,
    )])
}

fn function(
    name: &str,
    instructions: Vec<Instruction>,
    lines: &[(u32, u32)],
    max_reg: u32,
) -> Function {
    Function::new(z42::zpkg::ir::Function {
        name: name.into(),
        param_count: 0,
        ret_type: "i64".into(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions,
            terminator: Terminator::Ret { reg: Some(0) },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xff,
        max_reg,
        cold: Some(Box::new(FunctionCold {
            line_table: lines
                .iter()
                .map(|&(instr, line)| LineEntry {
                    block: 0,
                    instr,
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
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn module(functions: Vec<Function>) -> Module {
    module_with_strings(functions, Vec::new())
}

fn module_with_strings(functions: Vec<Function>, string_pool: Vec<String>) -> Module {
    let func_index = functions
        .iter()
        .enumerate()
        .map(|(index, function)| (function.name.clone(), index))
        .collect();
    Module::new(
        z42::zpkg::image::ModuleData {
            name: "Demo".into(),
            string_pool,
            classes: Vec::new(),
            func_index,
        },
        functions,
        Default::default(),
    )
}
