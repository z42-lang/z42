//! Terminator translation tests that need hand-built IR (shapes z42c never emits).

use crate::exec::jit_rt::vm_interface::JitVm;
use super::test_support::{install, invoke_baseline};
use crate::metadata::{Function, Module};
use crate::zpkg::ir::{BasicBlock, ExceptionEntry, FunctionCold, Instruction, Terminator};
use crate::zpkg::ir::ExecMode;
use crate::vm::VmContext;

fn block(label: &str, instructions: Vec<Instruction>, terminator: Terminator) -> BasicBlock {
    BasicBlock { label: label.to_owned().into(), instructions, terminator }
}

fn br_cond(cond: u32, t: &str, f: &str) -> Terminator {
    Terminator::BrCond { cond, true_label: t.to_owned().into(), false_label: f.to_owned().into() }
}

fn function(blocks: Vec<BasicBlock>, max_reg: u32, cold: Option<Box<FunctionCold>>) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: "f".to_string(),
        param_count: 0,
        ret_type: "void".to_string(),
        exec_mode: ExecMode::Jit,
        blocks,
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg,
        cold,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: None,
    })
}

fn module(f: Function) -> Module {
    Module::new(crate::zpkg::image::ModuleData {
        name: "M".to_string(),
        string_pool: Vec::new(),
        classes: Vec::new(),
        func_index: [(f.name.clone(), 0)].into_iter().collect(),
    }, vec![f], rustc_hash::FxHashMap::default())
}

/// `entry: r0 = 5; br_cond r0 → yes / no`. `reg_types` is empty, so the
/// translation can't prove r0 is Bool and goes through `jit_get_bool`.
fn br_cond_on_int() -> Function {
    function(vec![
        block("entry", vec![Instruction::ConstI64 { dst: 0, val: 5 }], br_cond(0, "yes", "no")),
        block("yes", Vec::new(), Terminator::Ret { reg: None }),
        block("no", Vec::new(), Terminator::Ret { reg: None }),
    ], 1, None)
}

#[test]
fn br_cond_on_non_bool_throws_instead_of_branching() {
    let module = module(br_cond_on_int());
    let vm = VmContext::new();
    install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    let err = crate::exec::jit_rt::run_fn(&vm, "f").expect_err("a non-Bool condition must throw, not take a branch");
    assert!(err.to_string().contains("expected bool"), "unexpected error: {err}");
}

#[test]
fn object_operation_fault_bypasses_wildcard_catch_in_both_engines() {
    use crate::exec::stack_guard;
    let _lock = stack_guard::FATAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut module = module(function(vec![
        block("entry", vec![
            Instruction::ConstI64 { dst: 0, val: 5 },
            Instruction::ArrayLen { dst: 1, arr: 0 },
        ], Terminator::Ret { reg: None }),
        block("handler", Vec::new(), Terminator::Ret { reg: None }),
    ], 2, Some(Box::new(FunctionCold {
        exception_table: Box::new([ExceptionEntry {
            try_start: "entry".into(),
            try_end: "handler".into(),
            catch_label: "handler".into(),
            catch_type: None,
            catch_reg: 2,
        }]),
        ..Default::default()
    }))));
    crate::loader::build_block_indices(&mut module);

    let jit_vm = VmContext::new();
    let runtime = install(&jit_vm, &module, crate::config::runtime_config().jit_config()).unwrap();
    assert!(runtime.resolve_fn_by_name(&jit_vm, "f").is_some(), "the test must execute native code");
    let jit_error = crate::exec::jit_rt::run_fn(&jit_vm, "f").expect_err("internal fault reached the catch handler");
    assert!(jit_error.to_string().contains("ArrayLen: expected array"), "{jit_error}");
    assert!(stack_guard::is_fatal(&jit_vm));
    let jit_report = stack_guard::take_report().expect("missing JIT fatal report");

    let interp_vm = VmContext::new();
    let interp_error = invoke_baseline(&interp_vm, &module, &module.functions()[0], &[])
        .expect_err("internal fault reached the catch handler");
    assert!(interp_error.to_string().contains("ArrayLen: expected array"), "{interp_error}");
    assert!(stack_guard::is_fatal(&interp_vm));
    let interp_report = stack_guard::take_report().expect("missing interpreter fatal report");
    assert_eq!(jit_report.lines().next(), interp_report.lines().next());
    assert!(jit_report.contains("  at f") && interp_report.contains("  at f"));
}

/// Read the countdown after running `f` through the JIT.
/// `indexed` runs the loader's block-index pass first, as for a loaded package.
fn remaining_safepoint_countdown(f: Function, indexed: bool, throttle: u32) -> u32 {
    let mut module = module(f);
    if indexed { crate::loader::build_block_indices(&mut module); }
    let mut settings = crate::config::RuntimeConfig::from_getter(|_| None);
    settings.safepoint_throttle = throttle;
    let vm = crate::vm::jit_test_context(settings);
    install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    crate::exec::jit_rt::run_fn(&vm, "f").expect("run");
    vm.threads().safepoint_counter_for_test()
}

/// `entry: br_cond true → yes / no` — both targets forward.
fn forward_br_cond() -> Function {
    function(vec![
        block("entry", vec![Instruction::ConstBool { dst: 0, val: true }], br_cond(0, "yes", "no")),
        block("yes", Vec::new(), Terminator::Ret { reg: None }),
        block("no", Vec::new(), Terminator::Ret { reg: None }),
    ], 1, None)
}

/// `r0 = 0; loop: r0 += 1; br_cond r0 < 10 → loop / exit` — the loop's only
/// back-edge is a BrCond.
fn br_cond_loop() -> Function {
    function(vec![
        block("entry", vec![
            Instruction::ConstI64 { dst: 0, val: 0 },
            Instruction::ConstI64 { dst: 1, val: 1 },
            Instruction::ConstI64 { dst: 2, val: 10 },
        ], Terminator::Br { label: "loop".into() }),
        block("loop", vec![
            Instruction::Add { dst: 0, a: 0, b: 1 },
            Instruction::Lt { dst: 3, a: 0, b: 2 },
        ], br_cond(3, "loop", "exit")),
        block("exit", Vec::new(), Terminator::Ret { reg: None }),
    ], 4, None)
}

#[test]
fn forward_br_cond_does_not_poll_the_safepoint() {
    for indexed in [false, true] {
        assert_eq!(remaining_safepoint_countdown(forward_br_cond(), indexed, 32), 31,
            "only the entry poll (indexed: {indexed})");
    }
}

#[test]
fn br_cond_back_edge_polls_every_iteration() {
    for indexed in [false, true] {
        assert_eq!(remaining_safepoint_countdown(br_cond_loop(), indexed, 32), 32 - 11,
            "entry and ten back-edge polls (indexed: {indexed})");
        assert_eq!(remaining_safepoint_countdown(br_cond_loop(), indexed, 7), 7 - 4,
            "the seventh poll resets the countdown before four more polls (indexed: {indexed})");
    }
}
