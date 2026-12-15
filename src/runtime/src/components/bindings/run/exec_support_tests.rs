//! Tests for interpreter support helpers on hand-built IR.

use z42_interp::SuperInstr;
use crate::components::bindings::baseline::tails;
use super::*;
use crate::zpkg::ir::{BasicBlock, ExceptionEntry, FunctionCold, Instruction, Terminator};
use crate::zpkg::ir::ExecMode;

fn block(label: &str) -> BasicBlock {
    BasicBlock { label: label.to_owned().into(), instructions: Vec::<Instruction>::new(), terminator: Terminator::Ret { reg: None } }
}

fn entry(try_start: &str, try_end: &str, catch_label: &str) -> ExceptionEntry {
    ExceptionEntry {
        try_start: try_start.to_string(),
        try_end: try_end.to_string(),
        catch_label: catch_label.to_string(),
        catch_type: None,
        catch_reg: 0,

    }
}

#[test]
fn find_handler_skips_an_entry_whose_try_end_does_not_resolve() {
    // z42c never emits this shape; the zbc reader produces it for an
    // out-of-range `try_end`. The unresolved first entry must not hide the
    // second one, which covers b0.
    let func = Function::new(crate::zpkg::ir::Function {
        name: "T.f".to_string(),
        param_count: 0,
        ret_type: "void".to_string(),
        exec_mode: ExecMode::Interp,
        blocks: vec![block("b0"), block("b1"), block("b2")],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 1,
        cold: Some(Box::new(FunctionCold {
            exception_table: vec![entry("b0", "block_3", "b1"), entry("b0", "b1", "b2")]
                .into_boxed_slice(),
            ..Default::default()
        })),
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: None,
    });
    let ctx = VmContext::new();
    let find = |block_idx| find_handler(
        &ctx, &func, block_idx, &rustc_hash::FxHashMap::default(), &Value::I64(1),
        crate::exec::type_param_env::TypeParamEnv::new(&[], None),
    );
    assert_eq!(find(0), Some(1));
    assert_eq!(find(1), None, "the upper endpoint is outside the protected range");
}

#[test]
fn register_pool_unwind_drops_wide_frame_roots_before_reuse() {
    use crate::exec::stack::stack_tests::test_function;

    let ctx = VmContext::new();
    let func = test_function("pool_unwind", &[], Vec::new());
    let collect = || {
        let _pause = crate::threads::safepoint::request_gc_pause(&ctx).unwrap();
        ctx.heap().collect_full();
    };
    let mut caller = Frame::new(ctx.exec(), &[], 8);
    let _caller_guard = enter_frame(&ctx, &func, &mut caller).unwrap();
    let value = ctx.heap().alloc_array(vec![Value::I64(42)]);
    let weak = ctx.heap().make_weak(&value).unwrap();
    let fail = || -> Result<()> {
        let mut child = Frame::new(ctx.exec(), &[], 4096);
        child.regs[4095] = value;
        let _child_guard = enter_frame(&ctx, &func, &mut child)?;
        collect();
        assert!(ctx.heap().upgrade_weak(&weak).is_some());
        anyhow::bail!("unwind wide frame")
    };
    assert_eq!(fail().unwrap_err().to_string(), "unwind wide frame");
    assert_eq!(ctx.exec().frame_stack_depth(), 1);
    collect();
    assert!(ctx.heap().upgrade_weak(&weak).is_none());

    for width in [8, 4096] {
        let mut next = Frame::new(ctx.exec(), &[], width);
        assert!(next.regs.iter().all(|v| matches!(v, Value::Null)));
        let _guard = enter_frame(&ctx, &func, &mut next).unwrap();
        collect();
    }
}

#[test]
fn add_br_wraps_checks_tags_and_resumes_after_the_add() {
    use crate::exec::stack::stack_tests::test_function;

    let mut first = block("first");
    first.instructions.push(Instruction::Add { dst: 0, a: 0, b: 1 });
    first.terminator = Terminator::Br { label: "exit".into() };
    let mut exit = block("exit");
    exit.terminator = Terminator::Ret { reg: Some(0) };
    let mut f = test_function("T.Sum", &["long", "long"], vec![]);
    f.ret_type = "long".into();
    f.blocks = vec![first, exit];
    f.reg_types = Box::new([crate::zpkg::IrType::I64; 2]);
    f.prepare();
    f.fusion_inputs = Some(crate::metadata::FusionInputs { no_fusion: false, no_typed_fusion: false, fusion_debug: false });
    assert!(matches!(tails(&f)[0], Some(SuperInstr::AddBr { .. })));
    let module = Module::new(crate::zpkg::image::ModuleData {
        name: "T".into(), string_pool: vec![], classes: vec![], func_index: Default::default(),
    }, vec![f], Default::default());
    let ctx = VmContext::new();
    let func = &module.functions[0];
    let call = |a, b| exec_function(&ctx, &module, func, &[a, b]);
    assert!(matches!(call(Value::I64(i64::MAX), Value::I64(1)).unwrap(),
        ExecOutcome::Returned(Some(Value::I64(i64::MIN)))));
    assert!(matches!(call(Value::F64(1.5), Value::F64(2.0)).unwrap(),
        ExecOutcome::Returned(Some(Value::F64(3.5)))));
    let message = call(Value::Bool(false), Value::I64(1)).unwrap_err().to_string();
    assert!(message.contains("type mismatch in arithmetic") && message.contains("at T.Sum"), "{message}");
    let frame = Frame::new(ctx.exec(), &[Value::I64(41), Value::I64(1)], 2);
    let resume = ResumeEntry::At { block_idx: 0, instr_idx: 1 };
    assert!(matches!(resume_function_body(&ctx, &module, func, frame, resume).unwrap(),
        ExecOutcome::Returned(Some(Value::I64(41)))));
}

#[test]
fn entry_and_partial_resume_agree_on_conditional_tails() {
    use crate::exec::stack::stack_tests::test_function;

    let ctx = VmContext::new();
    let module = Module::new(crate::zpkg::image::ModuleData {
        name: "T".into(), string_pool: vec![], classes: vec![], func_index: Default::default(),
    }, vec![], Default::default());
    let mut f = test_function("T.Choose", &["bool", "long"], vec![]);
    f.ret_type = "long".into();
    let mut first = block("first");
    first.instructions.push(Instruction::ConstI64 { dst: 1, val: 7 });
    first.terminator = Terminator::BrCond {
        cond: 0, true_label: "yes".into(), false_label: "no".into(),
    };
    let mut yes = block("yes");
    yes.terminator = Terminator::Ret { reg: Some(1) };
    let mut no = block("no");
    no.terminator = Terminator::Throw { reg: 1 };
    f.blocks = vec![first, yes, no];
    f.prepare();
    assert!(matches!(f.branch_targets[0], BranchTargets::BrCond(1, 2)));

    for resolved in [true, false] {
        if !resolved {
            // A mutable borrow invalidates all indices. Keep the label map for the slow path.
            let ir = &mut *f;
            ir.prepare();
            ir.branch_targets.clear();
        }
        for resume in [false, true] {
            let run = |cond| {
                let args = [cond, Value::I64(42)];
                if resume {
                    let frame = Frame::new(ctx.exec(), &args, 2);
                    resume_function_body(&ctx, &module, &f, frame,
                        ResumeEntry::At { block_idx: 0, instr_idx: 1 })
                } else {
                    exec_function(&ctx, &module, &f, &args)
                }
            };
            let expected = if resume { 42 } else { 7 };
            assert!(matches!(run(Value::Bool(true)).unwrap(),
                ExecOutcome::Returned(Some(Value::I64(n))) if n == expected));
            assert!(matches!(run(Value::Bool(false)).unwrap(),
                ExecOutcome::Thrown(Value::I64(n)) if n == expected));
            assert!(run(Value::I64(0)).unwrap_err().to_string().contains("BrCond expects bool"));
        }
    }
}

#[test]
fn null_instruction_exit_requires_a_pending_chain_to_suspend() {
    use crate::exec::stack::stack_tests::test_function;
    let ctx = VmContext::new();
    let module = Module::new(crate::zpkg::image::ModuleData {
        name: "Test".into(), string_pool: vec![], classes: vec![], func_index: Default::default(),
    }, vec![], Default::default());
    let func = test_function("exit", &[], Vec::new());
    let mut frame = Frame::new(ctx.exec(), &[], 1);
    let mut pc = 0;
    let mut exit = |value| instruction_exit(&ctx, &module, &func, &mut frame, &mut pc, value).unwrap();
    assert!(matches!(exit(Value::Null), Some(ExecOutcome::Thrown(Value::Null))));
    crate::exec::async_cont::push_yield_sentinel(&ctx).unwrap();
    assert!(matches!(exit(Value::Null), Some(ExecOutcome::Suspended)));
    assert!(matches!(exit(Value::I64(7)), Some(ExecOutcome::Thrown(Value::I64(7)))));
    assert!(ctx.exec().take_async_cont().is_some());
    let injected = ResumeEntry::ThrowAt { block_idx: 0, thrown: Value::Null };
    crate::exec::async_cont::push_yield_sentinel(&ctx).unwrap();
    let outcome = resume_function_body(&ctx, &module, &func, frame, injected).unwrap();
    assert!(matches!(outcome, ExecOutcome::Thrown(Value::Null)));
    assert!(ctx.exec().take_async_cont().is_some());
}

#[test]
fn ordered_comparisons_take_the_same_branch_with_or_without_typed_fusion() {
    use crate::exec::stack::stack_tests::test_function;
    use crate::zpkg::IrType;

    let mut first = block("first");
    first.instructions.push(Instruction::Lt { dst: 2, a: 1, b: 0 });
    first.terminator = Terminator::BrCond {
        cond: 2, true_label: "high".into(), false_label: "low".into(),
    };
    let mut high = block("high");
    high.terminator = Terminator::Ret { reg: Some(2) };
    let mut f = test_function("T.High", &["ulong", "object"], vec![]);
    f.ret_type = "bool".into();
    f.blocks = vec![first, high, block("low")];
    let ctx = VmContext::new();
    let mut module = Module::new(crate::zpkg::image::ModuleData {
        name: "T".into(), string_pool: vec![], classes: vec![], func_index: Default::default(),
    }, vec![f], Default::default());
    for (peer, hint) in [(Value::I64(1), IrType::I64), (Value::F64(1.0), IrType::F64)] {
        for typing in [None, Some(false), Some(true)] {
            let f = &mut module.functions[0];
            f.reg_types = Box::new([IrType::U64, hint, IrType::Bool]);
            f.prepare();
            if let Some(enabled) = typing {
                f.fusion_inputs = Some(crate::metadata::FusionInputs { no_fusion: false, no_typed_fusion: !enabled, fusion_debug: false });
                assert!(matches!(tails(f)[0], Some(SuperInstr::CmpBr { .. })));
            }
            let result = exec_function(&ctx, &module, &module.functions[0], &[Value::I64(-1), peer]).unwrap();
            assert!(matches!(result, ExecOutcome::Returned(Some(Value::Bool(true)))));
        }
    }
}

#[test]
fn component_dispatch_preserves_single_step_and_stops_on_suspend() {
    use z42_abi::component::{ApiHeader, ComponentInterface, InterpBlock, InterpreterApi, INTERP_STOP};
    use std::cell::Cell;
    thread_local! { static CALLS: Cell<usize> = const { Cell::new(0) }; }
    unsafe extern "C" fn drive(
        state: *mut std::ffi::c_void, mut pc: usize, mut offset: usize, step: InterpBlock,
    ) {
        while pc != INTERP_STOP {
            CALLS.with(|count| count.set(count.get() + 1));
            // SAFETY: the activation remains borrowed until this synchronous driver returns.
            pc = unsafe { step(state, pc, offset) };
            offset = 0;
        }
    }
    let api = InterpreterApi {
        header: ApiHeader::of::<InterpreterApi>(InterpreterApi::VERSION),
        execute: drive,
    };
    for slices in [false, true] {
        CALLS.with(|count| count.set(0));
        let mut trace = Vec::new();
        let outcome = unsafe { z42_interp::driver::dispatch(&api, 9, 3, |pc, offset| {
            trace.push((pc, offset));
            match trace.len() {
                1 => Ok(2),
                2 => Ok(9),
                _ => Err(ExecOutcome::Suspended),
            }
        }, slices) }.unwrap();
        assert!(matches!(outcome, ExecOutcome::Suspended));
        assert_eq!(trace, [(9, 3), (2, 0), (9, 0)]);
        assert_eq!(CALLS.with(Cell::get), if slices { 1 } else { 3 });

        let result = std::panic::catch_unwind(|| {
            let _: Option<()> = unsafe { z42_interp::driver::dispatch(&api, 0, 0, |_, _| panic!("host panic"), slices) };
        });
        assert_eq!(result.unwrap_err().downcast_ref::<&str>(), Some(&"host panic"));
    }
}

#[test]
fn integer_dispatch_preserves_aliases_wraparound_and_mixed_fallback() {
    use crate::exec::stack::stack_tests::test_function;
    let mut body = block("entry");
    body.instructions = vec![
        Instruction::Add { dst: 1, a: 0, b: 1 },
        Instruction::ConstI32 { dst: 0, val: -1 },
        Instruction::Mul { dst: 1, a: 1, b: 0 },
        Instruction::ConstI64 { dst: 0, val: 1 },
        Instruction::Sub { dst: 0, a: 1, b: 0 },
    ];
    body.terminator = Terminator::Ret { reg: Some(0) };
    let mut f = test_function("T.Arithmetic", &["long", "long"], vec![]);
    f.ret_type = "long".into();
    f.blocks = vec![body];
    f.prepare();
    let module = Module::new(crate::zpkg::image::ModuleData {
        name: "T".into(), string_pool: vec![], classes: vec![], func_index: Default::default(),
    }, vec![f], Default::default());
    let ctx = VmContext::new();
    let call = |a| exec_function(&ctx, &module, &module.functions[0], &[a, Value::I64(1)]);
    assert!(matches!(call(Value::I64(i64::MAX)).unwrap(),
        ExecOutcome::Returned(Some(Value::I64(i64::MAX)))));
    assert!(matches!(call(Value::F64(1.5)).unwrap(),
        ExecOutcome::Returned(Some(Value::F64(-3.5)))));
    assert!(call(Value::Null).unwrap_err().to_string().contains("at T.Arithmetic"));
}

#[test]
fn registered_module_calls_do_not_require_foreign_function_support() {
    use crate::exec::stack::stack_tests::test_function;
    use std::sync::atomic::Ordering;
    let mut body = block("entry");
    body.instructions.push(Instruction::CallNative(Box::new(crate::zpkg::CallNativeInsn {
        dst: 0, module: "missing.provider".into(), type_name: String::new(),
        symbol: "missing_symbol".into(), args: Box::new([]),
    })));
    let mut f = test_function("T.Provider", &[], vec![]);
    f.blocks = vec![body];
    f.prepare();
    let module = Module::new(crate::zpkg::image::ModuleData {
        name: "T".into(), string_pool: vec![], classes: vec![], func_index: Default::default(),
    }, vec![f], Default::default());
    let ctx = VmContext::new();
    let result = exec_function(&ctx, &module, &module.functions[0], &[]);
    assert_eq!(ctx.counters().native_calls.load(Ordering::Relaxed), 1);
    assert!(!matches!(result, Ok(ExecOutcome::Returned(_))));
}

#[test]
fn fusion_plan_is_lazy_shared_and_invalidated_by_body_edits() {
    use crate::exec::stack::stack_tests::test_function;
    use crate::metadata::FusionInputs;
    use crate::zpkg::IrType;

    let mut f = test_function("T.Plan", &["long", "long"], vec![]);
    let mut entry = block("entry");
    entry.instructions.push(Instruction::Lt { dst: 2, a: 0, b: 1 });
    entry.terminator = Terminator::BrCond {
        cond: 2, true_label: "exit".into(), false_label: "exit".into(),
    };
    f.blocks = vec![entry, block("exit")];
    f.reg_types = Box::new([IrType::I64, IrType::I64, IrType::Bool]);
    f.prepare();
    let mut options = FusionInputs { no_fusion: false, no_typed_fusion: false, fusion_debug: false };
    f.fusion_inputs = Some(options);
    assert!(f.baseline_plan.get().is_none());
    std::thread::scope(|scope| {
        let other = scope.spawn(|| tails(&f));
        let local = tails(&f);
        assert!(std::ptr::eq(local, other.join().unwrap()));
        assert!(matches!(local[0], Some(SuperInstr::CmpBr { typed: true, .. })));
    });
    f.reg_types = Box::new([IrType::I64, IrType::I64, IrType::Bool]);
    assert!(f.baseline_plan.get().is_none());
    assert!(f.fusion_inputs.is_none());
    f.prepare();
    options.no_typed_fusion = true;
    f.fusion_inputs = Some(options);
    assert!(matches!(tails(&f)[0], Some(SuperInstr::CmpBr { typed: false, .. })));
    f.blocks[0].instructions.clear();
    f.prepare();
    options.no_fusion = true;
    f.fusion_inputs = Some(options);
    assert!(tails(&f).is_empty());
    assert!(f.baseline_plan.get().is_none());
}
