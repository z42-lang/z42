//! Terminator translation tests that need hand-built IR (shapes z42c never emits).

use crate::components::bindings::vm_interface::JitVm;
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
    let err = crate::components::bindings::run_fn(&vm, "f").expect_err("a non-Bool condition must throw, not take a branch");
    assert!(err.to_string().contains("expected bool"), "unexpected error: {err}");
    assert!(crate::exec::stack_guard::is_fatal(&vm));
}

#[test]
fn object_operation_fault_bypasses_wildcard_catch_in_both_engines() {
    use crate::exec::stack_guard;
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
    let jit_error = crate::components::bindings::run_fn(&jit_vm, "f").expect_err("internal fault reached the catch handler");
    assert!(jit_error.to_string().contains("ArrayLen: expected array"), "{jit_error}");
    assert!(stack_guard::is_fatal(&jit_vm));
    let jit_report = stack_guard::take_report(&jit_vm).expect("missing JIT fatal report");

    let interp_vm = VmContext::new();
    let interp_error = invoke_baseline(&interp_vm, &module, &module.functions()[0], &[])
        .expect_err("internal fault reached the catch handler");
    assert!(interp_error.to_string().contains("ArrayLen: expected array"), "{interp_error}");
    assert!(stack_guard::is_fatal(&interp_vm));
    let interp_report = stack_guard::take_report(&interp_vm).expect("missing interpreter fatal report");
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
    crate::components::bindings::run_fn(&vm, "f").expect("run");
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

#[cfg(feature = "interp")]
mod osr {
    use super::*;
    use crate::exec::engine::osr_trace::{capture, Event::{self, *}};
    use crate::exec::outcome::ExecOutcome;
    use crate::object::Value;

    fn run(vm: &VmContext, module: &Module, throws: bool) -> Vec<Event> {
        let before = vm.counters().snapshot();
        let (outcome, events) = capture(|| {
            invoke_baseline(vm, module, &module.functions()[0], &[]).expect("loop execution")
        });
        if throws {
            assert!(matches!(outcome, ExecOutcome::Thrown(Value::I64(10))));
        } else {
            assert!(matches!(outcome, ExecOutcome::Returned(Some(Value::I64(10)))));
        }
        assert!(vm.exec().take_exception().is_none(), "exception escaped the activation");
        let after = vm.counters().snapshot();
        assert_eq!(after.exceptions_thrown - before.exceptions_thrown, u64::from(throws));
        assert_eq!(after.exceptions_caught, before.exceptions_caught);
        events
    }

    fn tiered(module: &Module, threshold: u32) -> std::pin::Pin<Box<VmContext>> {
        let vm = VmContext::new();
        let mut config = crate::config::RuntimeConfig::from_getter(|_| None).jit_config();
        config.interp_tierup = 0; // Only the loop, never the function entry, may tier up.
        config.osr_threshold = threshold;
        install(&vm, module, config).expect("install");
        vm
    }

    #[test]
    fn osr_handoff_matches_interpreter_on_return_and_throw() {
        for throws in [false, true] {
            let mut f = br_cond_loop();
            f.ret_type = "long".to_string();
            f.blocks[2].terminator = if throws {
                Terminator::Throw { reg: 0 }
            } else {
                Terminator::Ret { reg: Some(0) }
            };
            let mut module = module(f);
            crate::loader::build_block_indices(&mut module);

            // The identical loop takes nine back-edges. A threshold above that
            // disables OSR for this activation without introducing a zero setting.
            assert!(run(&VmContext::new(), &module, throws).is_empty());
            assert!(run(&tiered(&module, 10), &module, throws).is_empty());

            let vm = tiered(&module, 2);
            for cached in [false, true] {
                let mut expected = vec![Request { header: 1, back_edges: 2 }];
                if cached { expected.push(CacheHit); }
                expected.push(Handoff);
                if throws { expected.push(Threw); }
                assert_eq!(run(&vm, &module, throws), expected);
            }
        }
    }

    #[test]
    fn add_br_hands_the_incremented_counter_to_osr() {
        use z42_interp::SuperInstr;
        use crate::zpkg::IrType;

        let mut f = br_cond_loop();
        f.ret_type = "long".into();
        f.max_reg = 5;
        f.reg_types = Box::new([IrType::I64, IrType::I64, IrType::I64, IrType::Bool, IrType::I64]);
        // Count iterations separately: handing OSR a stale r0 would execute
        // one extra iteration and return 11 instead of 10.
        f.blocks[0].instructions.push(Instruction::ConstI64 { dst: 4, val: 0 });
        let increment = f.blocks[1].instructions.remove(0);
        f.blocks[1].terminator = br_cond(3, "body", "exit");
        f.blocks[2].terminator = Terminator::Ret { reg: Some(4) };
        f.blocks.push(block("body", vec![
            Instruction::Add { dst: 4, a: 4, b: 1 },
            increment,
        ], Terminator::Br { label: "loop".into() }));
        let mut module = module(f);
        crate::loader::build_block_indices(&mut module);
        let func = &mut module.functions[0];
        let tail = SuperInstr::recognize(&func.blocks[3], &func.branch_targets[3], &func.reg_types, true);
        assert!(matches!(tail, Some(SuperInstr::AddBr { target: 1, .. })));
        func.fusion_inputs = Some(crate::metadata::FusionInputs { no_fusion: false, no_typed_fusion: false, fusion_debug: false });
        assert!(matches!(crate::components::bindings::baseline::tails(func)[3], Some(SuperInstr::AddBr { .. })));
        let vm = tiered(&module, 2);
        assert_eq!(run(&vm, &module, false), [Request { header: 1, back_edges: 2 }, Handoff]);
    }

    #[test]
    fn osr_rejection_keeps_interpreting_and_never_counts_as_a_hit() {
        let mut f = br_cond_loop();
        f.ret_type = "long".to_string();
        f.blocks[2].instructions.push(Instruction::LoadLocalAddr { dst: 3, slot: 0 });
        f.blocks[2].terminator = Terminator::Ret { reg: Some(0) };
        let mut module = module(f);
        crate::loader::build_block_indices(&mut module);
        let vm = tiered(&module, 2);
        for _ in 0..2 {
            assert_eq!(run(&vm, &module, false), [Request { header: 1, back_edges: 2 }, Rejected]);
        }
    }
}

#[test]
fn typed_catch_binds_each_method_activation_in_both_engines() {
    check_typed_catch(true);
}

#[test]
fn unindexed_catch_skips_missing_ranges_in_both_engines() {
    check_typed_catch(false);
}

fn check_typed_catch(indexed: bool) {
    use crate::exec::{args::CallArgs, engine::invoke_mode_args};
    use crate::exec::outcome::ExecOutcome;
    use crate::object::{NativeData, TypeDesc, Value};
    use crate::object::tokens::{alloc_type_id_block, TypeId};

    let handler = |label: &str, target: Option<&str>| ExceptionEntry {
        try_start: "entry".into(), try_end: "typed".into(), catch_label: label.into(),
        catch_type: target.map(str::to_owned), catch_reg: 1,
    };
    let mut f = function(vec![
        block("entry", vec![], Terminator::Throw { reg: 0 }),
        block("typed", vec![Instruction::ConstI64 { dst: 2, val: 1 }], Terminator::Ret { reg: Some(2) }),
        block("fallback", vec![Instruction::ConstI64 { dst: 2, val: 0 }], Terminator::Ret { reg: Some(2) }),
    ], 3, Some(Box::new(FunctionCold {
        exception_table: Box::new([
            ExceptionEntry { try_end: "missing".into(), ..handler("fallback", None) },
            handler("typed", Some("$mta:0")),
            handler("fallback", None),
        ]),
        ..Default::default()
    })));
    f.param_count = 1;
    f.is_static = true;
    f.ret_type = "long".into();
    let mut m = module(f);
    if indexed {
        crate::loader::build_block_indices(&mut m);
    } else {
        assert!(m.functions[0].block_index.is_empty());
    }
    let mut field_index = crate::zpkg::NameIndex::new();
    field_index.insert("Message".into(), 0);
    let td = std::sync::Arc::new(TypeDesc {
        id: TypeId(alloc_type_id_block(1)), name: "Std.Exception".into(),
        class_flags: 0, visibility: 0, base_name: None,
        fields: vec![crate::object::FieldSlot { name: "Message".into(), type_tag: "str".into(), visibility: 0 }],
        field_index, vtable: vec![], vtable_index: Default::default(), cold: None,
    });
    m.type_registry.insert(td.name.clone(), td.clone());
    let baseline = VmContext::new();
    let native = VmContext::new();
    let rt = install(&native, &m, crate::config::runtime_config().jit_config()).unwrap();
    rt.resolve_fn_by_name(&native, "f").expect("typed catch must compile without fallback");
    let interp_events = observe(&baseline);
    let jit_events = observe(&native);
    let exception = |vm: &VmContext| {
        let message = Value::Str(vm.heap().alloc_str("出错"));
        vm.heap().alloc_object(td.clone(), vec![message], NativeData::None)
    };
    for (target, expected) in [("Std.Exception", 1), ("Demo.Other", 0), ("Std.Exception", 1)] {
        let types = [target.to_owned()];
        let arg = exception(&baseline);
        let result = invoke_mode_args(&baseline, ExecMode::Interp, &m, &m.functions[0],
            crate::exec::args::CallArgs::Values(&[arg]), &types).unwrap();
        assert!(matches!(result, ExecOutcome::Returned(Some(Value::I64(v))) if v == expected));
        let arg = exception(&native);
        let result = invoke_mode_args(
            &native, ExecMode::Jit, &m, &m.functions[0], CallArgs::Values(&[arg]), &types,
        ).unwrap();
        assert!(matches!(result, ExecOutcome::Returned(Some(Value::I64(v))) if v == expected));
        assert!(native.exec().peek_exception().is_none());
        let expected_events = ["throw Std.Exception:出错", "catch Std.Exception 0"];
        assert_eq!(std::mem::take(&mut *interp_events.0.lock()), expected_events);
        assert_eq!(std::mem::take(&mut *jit_events.0.lock()), expected_events);
    }
}

#[test]
fn fatal_boundary_rejects_compiled_entry_before_call() {
    let module = module(function(vec![block("entry", vec![], Terminator::Ret { reg: None })], 1, None));
    let vm = VmContext::new();
    install(&vm, &module, crate::config::runtime_config().jit_config()).unwrap();
    let _ = crate::exec::stack_guard::fatal_error(&vm, "stop before native entry");
    let error = crate::components::bindings::run_fn(&vm, "f").unwrap_err();
    assert!(error.to_string().contains("stop before native entry"));
}

fn check_invalid_operand(insn: Instruction, arg: crate::object::Value, expected: &str) {
    use crate::components::bindings::runtime::{frame::JitFrame, invoke::{call_entry, NativeOutcome}};
    use crate::exec::stack_guard;
    let mut f = function(vec![
        block("entry", vec![insn], Terminator::Ret { reg: None }),
        block("handler", vec![], Terminator::Ret { reg: None }),
    ], 3, Some(Box::new(FunctionCold {
        exception_table: Box::new([ExceptionEntry {
            try_start: "entry".into(), try_end: "handler".into(), catch_label: "handler".into(),
            catch_type: None, catch_reg: 2,
        }]),
        ..Default::default()
    })));
    f.param_count = 1;
    f.is_static = true;
    let mut m = module(f);
    crate::loader::build_block_indices(&mut m);
    let native = VmContext::new();
    let rt = install(&native, &m, crate::config::runtime_config().jit_config()).unwrap();
    let entry = rt.resolve_fn_by_name(&native, "f").expect("native code");
    let frame = JitFrame::new(&native, entry.max_reg, &[arg]);
    let events = observe(&native);
    let result = unsafe { call_entry(&native, entry, frame) };
    assert!(matches!(result, NativeOutcome::Threw), "JIT ran the wildcard handler");
    assert!(events.0.lock().is_empty(), "fatal errors are not managed exceptions");
    let baseline = VmContext::new();
    let err = invoke_baseline(&baseline, &m, &m.functions()[0], &[arg]).expect_err("interp ran the handler");
    assert!(err.to_string().contains(expected), "{err}");
    for vm in [&baseline, &native] {
        assert!(stack_guard::is_fatal(vm));
        let report = stack_guard::take_report(vm).unwrap();
        assert!(report.contains(expected) && report.contains("  at f"), "{report}");
        assert_eq!(vm.counters().exceptions_caught.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}

#[test]
fn invalid_operand_string_pool_bypasses_wildcard() {
    check_invalid_operand(Instruction::ConstStr { dst: 1, idx: 42 },
        crate::object::Value::Null, "string pool index 42 out of range");
}

#[test]
fn invalid_operand_indirect_target_bypasses_wildcard() {
    check_invalid_operand(Instruction::CallIndirect { dst: 1, callee: 0, args: Box::new([]) },
        crate::object::Value::FuncRef(crate::object::tokens::FnId(42)), "function id 42 is not registered");
}

#[derive(Debug, Default)]
struct ExceptionLog(parking_lot::Mutex<Vec<String>>);

impl crate::diagnostics::RuntimeObserver for ExceptionLog {
    fn on_event(&self, event: &crate::diagnostics::RuntimeEvent) {
        use crate::diagnostics::RuntimeEvent;
        let line = match event {
            RuntimeEvent::ExceptionThrown { class, message } => format!("throw {class}:{message}"),
            RuntimeEvent::ExceptionCaught { class, frames_unwound } => format!("catch {class} {frames_unwound}"),
            _ => return,
        };
        self.0.lock().push(line);
    }
}

fn observe(vm: &VmContext) -> std::sync::Arc<ExceptionLog> {
    let log = std::sync::Arc::new(ExceptionLog::default());
    crate::diagnostics::add_runtime_observer(vm, log.clone());
    log
}

#[test]
fn propagated_exception_emits_one_throw_and_one_caller_catch() {
    use crate::zpkg::ir::CallInsn;
    let mut leaf = function(vec![block("entry", vec![
        Instruction::ConstI64 { dst: 0, val: 17 },
    ], Terminator::Throw { reg: 0 })], 1, None);
    leaf.name = "T.Leaf".into();
    leaf.is_static = true;
    leaf.ret_type = "long".into();
    let mut caller = function(vec![
        block("entry", vec![Instruction::Call(Box::new(CallInsn {
            dst: 0, func: leaf.name.clone(), args: Box::default(), method_type_args: Box::default(),
        }))], Terminator::Ret { reg: Some(0) }),
        block("caught", vec![], Terminator::Ret { reg: Some(1) }),
    ], 2, Some(Box::new(FunctionCold {
        exception_table: Box::new([ExceptionEntry {
            try_start: "entry".into(), try_end: "caught".into(),
            catch_label: "caught".into(), catch_type: None, catch_reg: 1,
        }]),
        ..Default::default()
    })));
    caller.ret_type = "long".into();
    caller.is_static = true;
    let mut m = Module::new(crate::zpkg::image::ModuleData {
        name: "M".into(), string_pool: vec![], classes: vec![],
        func_index: [(caller.name.clone(), 0), (leaf.name.clone(), 1)].into_iter().collect(),
    }, vec![caller, leaf], Default::default());
    crate::loader::build_block_indices(&mut m);
    let baseline = VmContext::new();
    let native = VmContext::new();
    let rt = install(&native, &m, crate::config::runtime_config().jit_config()).unwrap();
    for name in ["f", "T.Leaf"] {
        assert!(rt.resolve_fn_by_name(&native, name).is_some(), "{name} must compile");
    }
    let a = observe(&baseline);
    let b = observe(&native);
    let result = invoke_baseline(&baseline, &m, &m.functions[0], &[]).unwrap();
    assert!(matches!(result, crate::exec::outcome::ExecOutcome::Returned(Some(crate::object::Value::I64(17)))));
    crate::components::bindings::run_fn(&native, "f").unwrap();
    assert_eq!(*a.0.lock(), ["throw <non-exception-value>:", "catch <non-exception-value> 1"]);
    assert_eq!(*b.0.lock(), *a.0.lock());
    for vm in [&baseline, &native] {
        let stats = vm.counters().snapshot();
        assert_eq!((stats.exceptions_thrown, stats.exceptions_caught), (1, 1));
        assert!(vm.exec().peek_exception().is_none());
    }
}

#[test]
fn fused_arithmetic_rechecks_runtime_values_before_integer_operations() {
    use crate::exec::outcome::ExecOutcome;
    use z42_interp::SuperInstr;
    use crate::object::Value;
    use crate::zpkg::IrType;

    // A hand-built module can advertise integer slots while supplying floats.
    // Both fused instructions must produce the ordinary floating point result.
    let mut f = function(vec![
        block("entry", vec![
            Instruction::ConstF64 { dst: 0, val: 1.25 },
            Instruction::ConstF64 { dst: 1, val: 2.5 },
            Instruction::Add { dst: 2, a: 0, b: 1 },
        ], Terminator::Br { label: "check".into() }),
        block("check", vec![Instruction::Lt { dst: 3, a: 1, b: 2 }], br_cond(3, "ok", "fail")),
        block("ok", vec![], Terminator::Ret { reg: Some(2) }),
        block("fail", vec![], Terminator::Ret { reg: None }),
    ], 4, None);
    f.reg_types = Box::new([IrType::I64, IrType::I64, IrType::I64, IrType::Bool]);
    let mut m = module(f);
    crate::loader::build_block_indices(&mut m);
    let f = &mut m.functions[0];
    f.fusion_inputs = Some(crate::metadata::FusionInputs { no_fusion: false, no_typed_fusion: false, fusion_debug: false });
    let tails = crate::components::bindings::baseline::tails(f);
    assert!(matches!(tails[0], Some(SuperInstr::AddBr { .. })));
    assert!(matches!(tails[1], Some(SuperInstr::CmpBr { typed: true, .. })));
    let result = invoke_baseline(&VmContext::new(), &m, &m.functions()[0], &[]).unwrap();
    assert!(matches!(result, ExecOutcome::Returned(Some(Value::F64(3.75)))));
}
