use super::{resume_continuation_step, ContinuationStep, Suspension};
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Function, Module};
use crate::object::{continuation_next, ObjRef, Value};
use crate::vm::VmContext;
use crate::zpkg::ir::{
    BasicBlock, BuiltinInsn, CallInsn, ExceptionEntry, ExecMode, FunctionCold, Instruction,
    Terminator,
};

fn build_fn(
    name: &str,
    param_count: usize,
    max_reg: u32,
    blocks: Vec<BasicBlock>,
    exceptions: Vec<ExceptionEntry>,
) -> Function {
    let mut def = crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count,
        ret_type: "int".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks,
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: param_count as u16,
        params_from: 0xFF,
        max_reg,
        cold: (!exceptions.is_empty()).then(|| {
            Box::new(FunctionCold {
                exception_table: exceptions.into_boxed_slice(),
                ..Default::default()
            })
        }),
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    };
    def.prepare();
    Function::new(def)
}

fn build_module(functions: Vec<Function>) -> Module {
    let func_index = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "AsyncContTest".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    )
}

#[test]
fn inner_loop_yields_preserve_outer_continuation_pointer_o1() {
    // Inner(rounds): loops `rounds` times calling `__async_yield` + `__async_suspend`, summing 1..=rounds.
    let inner = build_fn(
        "Demo.Inner",
        1,
        8,
        vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 1, val: 0 }, // sum
                    Instruction::ConstI64 { dst: 2, val: 0 }, // i
                    Instruction::ConstI64 { dst: 3, val: 1 }, // one
                ],
                terminator: Terminator::Br { label: "cond".into() },
            },
            BasicBlock {
                label: "cond".into(),
                instructions: vec![Instruction::Lt { dst: 4, a: 2, b: 0 }],
                terminator: Terminator::BrCond {
                    cond: 4,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            },
            BasicBlock {
                label: "body".into(),
                instructions: vec![
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 5,
                        name: "__async_yield".into(),
                        args: Box::new([]),
                    })),
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 6,
                        name: "__async_suspend".into(),
                        args: Box::new([5]),
                    })),
                    Instruction::Add { dst: 2, a: 2, b: 3 },
                    Instruction::Add { dst: 1, a: 1, b: 2 },
                ],
                terminator: Terminator::Br { label: "cond".into() },
            },
            BasicBlock {
                label: "exit".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(1) },
            },
        ],
        vec![],
    );

    // Outer(): keeps %0 = 100 live across `await Inner(4)` and returns 100 + Inner(4) = 110.
    let outer = build_fn(
        "Demo.Outer",
        0,
        6,
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 0, val: 100 },
                Instruction::ConstI64 { dst: 1, val: 4 },
                Instruction::Call(Box::new(CallInsn {
                    dst: 2,
                    func: "Demo.Inner".into(),
                    args: Box::new([1]),
                    method_type_args: Box::new([]),
                })),
                Instruction::Builtin(Box::new(BuiltinInsn {
                    dst: 3,
                    name: "__async_suspend".into(),
                    args: Box::new([2]),
                })),
                Instruction::Add { dst: 4, a: 0, b: 3 },
            ],
            terminator: Terminator::Ret { reg: Some(4) },
        }],
        vec![],
    );

    let m = build_module(vec![inner, outer]);
    let vm = VmContext::new();
    let initial = crate::exec::engine::invoke(&vm, &m, &m.functions[1], &[]).unwrap();
    assert!(matches!(initial, ExecOutcome::Suspended));

    // Chain on first suspend: Inner -> Outer (no leading sentinel object).
    let (mut head, initial_outer) = vm.exec().take_async_cont().expect("pending cont");
    let mut yields = 0usize;
    let final_outcome = loop {
        match resume_continuation_step(&vm, &m, head).unwrap() {
            ContinuationStep::Completed(out) => break out,
            ContinuationStep::Yielded { head: Some(next_head), .. } => {
                yields += 1;
                // Verify `Outer`'s continuation block was NOT reallocated — exact same ObjRef!
                let outer_cont = continuation_next(&next_head).expect("outer cont");
                assert!(
                    ObjRef::ptr_eq(&outer_cont, &initial_outer),
                    "O(1) resume invariant: outer continuation must remain untouched in place"
                );
                head = next_head;
            }
            ContinuationStep::Yielded { head: None, .. } => panic!("expected Inner -> Outer chain"),
        }
    };
    assert_eq!(yields, 3, "4 total yields: 1 on initial call + 3 on resumed steps");
    assert!(matches!(final_outcome, ExecOutcome::Returned(Some(Value::I64(110)))));
}

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
#[test]
fn jit_suspend_inside_try_catch_bypasses_catch_and_resumes_cleanly() {

    // GuardedAsync(): inside a `try` block with a wildcard `catch` returning -999,
    // yields once and returns 42 + 35 = 77. Suspending must return `ExecOutcome::Suspended`,
    // NEVER entering `catch_blk`!
    let guarded = build_fn(
        "Demo.Guarded",
        0,
        6,
        vec![
            BasicBlock {
                label: "try_blk".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 0, val: 42 },
                    // A synchronous completion and a later yield reuse the
                    // same operand and destination in this protected block.
                    Instruction::ConstI64 { dst: 1, val: 0 },
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 2,
                        name: "__async_suspend".into(),
                        args: Box::new([1]),
                    })),
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 1,
                        name: "__async_yield".into(),
                        args: Box::new([]),
                    })),
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 2,
                        name: "__async_suspend".into(),
                        args: Box::new([1]),
                    })),
                    Instruction::ConstI64 { dst: 3, val: 35 },
                    Instruction::Add { dst: 4, a: 0, b: 3 },
                ],
                terminator: Terminator::Ret { reg: Some(4) },
            },
            BasicBlock {
                label: "catch_blk".into(),
                instructions: vec![Instruction::ConstI64 { dst: 5, val: -999 }],
                terminator: Terminator::Ret { reg: Some(5) },
            },
        ],
        vec![ExceptionEntry {
            try_start: "try_blk".into(),
            try_end: "catch_blk".into(),
            catch_label: "catch_blk".into(),
            catch_reg: 5,
            catch_type: None,
        }],
    );

    let m = build_module(vec![guarded]);
    let vm = VmContext::new();
    unsafe {
        crate::components::bridge::test_bind_execution(
            &vm,
            Some((crate::components::abi::Z42_COMPONENT_ID_JIT, z42_jit::z42_jit_init)),
        )
        .expect("bind optimizing engine");
    }
    let tier = crate::exec::engine::install_optimizing_tier(
        &vm,
        &m,
        crate::config::runtime_config().jit_config(),
    )
    .expect("install JIT tier");
    let out = tier
        .invoke_entry(&vm, &m, &m.functions[0], &[])
        .expect("invoke Guarded");
    assert!(
        matches!(out, ExecOutcome::Suspended),
        "JIT frame inside try/catch must unwind with status=2, not enter catch handler"
    );
    let (head, tail) = vm.exec().take_async_cont().unwrap();
    let saved = crate::object::continuation_meta(&tail).unwrap();
    assert_eq!((saved.resume_block, saved.resume_instr), (0, 5));
    vm.exec().set_async_cont(head, tail);
    let resumed = super::block_on_continuation(&vm, &m).expect("resumes to completion");
    assert!(matches!(resumed, ExecOutcome::Returned(Some(Value::I64(77)))));
}

#[test]
fn call_uses_stamp_or_previous_instruction_and_first_argument_only() {
    let regs = [Value::Null, Value::StructRef { idx: 0, frame_id: 1 }];
    let offset = |i: usize| 100 + i as u32;
    let call = Suspension::Call(&[1]);
    assert_eq!(call.resume_info(0, 4, 0, &regs, |_| unreachable!()), (0, true));
    assert_eq!(call.resume_info(u32::MAX, 4, 0, &regs, offset), (103, true));
    for args in [&[][..], &[0, 1], &[2]] {
        assert_eq!(Suspension::Call(args).resume_info(u32::MAX, 0, 0, &regs, offset), (100, false));
    }
    assert_eq!(Suspension::AwaitTask.resume_info(7, 4, 0, &regs, offset), (104, false));
    assert_eq!(Suspension::DirectCall.resume_info(u32::MAX, 4, 1, &regs, offset), (104, true));
    assert_eq!(Suspension::DirectCall.resume_info(u32::MAX, 4, 0, &regs, offset), (104, false));
}

#[test]
fn entry_preserves_fatal_status_when_a_resumed_builtin_fails() {
    use crate::exec::{EntryError, invoke_entry};
    let builtin = |dst, name: &str, args: &[u32]| Instruction::Builtin(Box::new(BuiltinInsn {
        dst, name: name.into(), args: args.into(),
    }));
    let function = build_fn("Demo.ResumeFailure", 0, 3, vec![BasicBlock {
        label: "entry".into(),
        instructions: vec![
            builtin(0, "__async_yield", &[]),
            builtin(1, "__async_suspend", &[0]),
            builtin(2, "__test_abi_internal", &[]),
        ],
        terminator: Terminator::Ret { reg: Some(2) },
    }], vec![]);
    let module = build_module(vec![function]);
    let vm = VmContext::new();
    let result = invoke_entry(&vm, &module, ExecMode::Interp, 0, &[], || {});
    let Err(EntryError::Fatal(report)) = result else { panic!("expected a fatal entry error") };
    assert!(report.contains("broken invariant (test)"), "{report}");
    assert!(vm.exec().take_async_cont().is_none());
}

#[test]
fn fatal_boundary_discards_an_unresumable_yield() {
    let vm = VmContext::new();
    super::push_yield_sentinel(&vm).unwrap();
    let _ = crate::exec::stack_guard::fatal_error(&vm, "stop before resume");
    let error = super::block_on_continuation(&vm, &build_module(vec![])).unwrap_err();
    assert!(error.to_string().contains("stop before resume"));
    assert!(!vm.exec().has_async_cont());
    assert!(crate::exec::stack_guard::report(&vm).is_some());
}

#[test]
fn fatal_boundary_rejects_both_interpreter_entry_forms() {
    let vm = VmContext::new();
    let function = build_fn("Demo.Return", 0, 1, vec![BasicBlock {
        label: "entry".into(),
        instructions: vec![Instruction::ConstI64 { dst: 0, val: 5 }],
        terminator: Terminator::Ret { reg: Some(0) },
    }], vec![]);
    let module = build_module(vec![function]);
    let f = &module.functions[0];
    let _ = crate::exec::stack_guard::fatal_error(&vm, "stop before invoke");
    let error = crate::exec::engine::run_returning(&vm, &module, f, &[]).unwrap_err();
    assert!(error.to_string().contains("stop before invoke"));
    assert!(crate::exec::engine::run(&vm, &module, f, &[]).is_err());
}

#[test]
fn blocking_boundary_preserves_managed_throws_but_fatal_wins_over_suspension() {
    use crate::exec::outcome::invoke_blocking;
    let vm = VmContext::new();
    let module = build_module(vec![]);
    let exception = vm.heap().alloc_array(vec![Value::I64(42)]);
    let outcome = invoke_blocking(&vm, &module, || Ok(ExecOutcome::Thrown(exception))).unwrap();
    assert!(matches!(outcome, ExecOutcome::Thrown(value) if value == exception));
    let error = invoke_blocking(&vm, &module, || {
        super::push_yield_sentinel(&vm)?;
        let _ = crate::exec::stack_guard::fatal_error(&vm, "failed during dispatch");
        Ok(ExecOutcome::Suspended)
    }).unwrap_err();
    assert!(error.to_string().contains("failed during dispatch"));
    assert!(!vm.exec().has_async_cont());
}

fn resume_target(reg: Option<u32>) -> Module {
    build_module(vec![build_fn("Restore", 0, 4, vec![BasicBlock {
        label: "entry".into(),
        instructions: vec![],
        terminator: Terminator::Ret { reg },
    }], vec![])])
}

fn restored_structs(vm: &VmContext, values: &[Value], sret: bool) -> ObjRef {
    let mut struct_bits = 0u64;
    for i in 0..values.len().min(64) {
        struct_bits |= 1u64 << i;
    }
    let overflow = (values.len() > 64).then(|| vec![true; values.len() - 64].into_boxed_slice());
    let meta = crate::object::ContinuationInfo::new_frame(
        None, "Restore".into(), 0, 0, 3, 0, sret, None,
        (0..values.len() as u16).collect(), struct_bits, overflow, &[],
    );
    let Value::Object(head) = crate::object::alloc_continuation(vm.heap(), meta.into(), values)
        else { panic!("missing continuation") };
    head
}

fn resume_box(vm: &VmContext) -> Value {
    let td = crate::exec::ops::structs::boxing_tests::register_struct(vm, "Demo.Restored", 8, &[]);
    crate::object::box_struct(vm.heap(), td, &[7; 8], &[]).unwrap()
}

#[test]
fn resume_scratch_releases_unboxed_aliases_without_popping_caller_slots() {
    let vm = VmContext::new();
    let m = resume_target(None);
    let value = resume_box(&vm);
    let _pin = vm.heap().pin_all([value]);
    let _caller = crate::exec::ops::structs::struct_alloc_val(&vm, 1, "Demo.Restored", 8);
    let mark = vm.exec().struct_arena_mark();
    for _ in 0..16 {
        let head = restored_structs(&vm, &[value, value], false);
        assert!(matches!(resume_continuation_step(&vm, &m, head).unwrap(),
            ContinuationStep::Completed(ExecOutcome::Returned(None))));
        assert_eq!(vm.exec().struct_arena_mark(), mark);
    }
}

#[test]
fn resume_scratch_rolls_back_partial_unboxing_on_bad_live_slot() {
    let vm = VmContext::new();
    let head = restored_structs(&vm, &[resume_box(&vm), Value::Null], false);
    assert!(resume_continuation_step(&vm, &resume_target(None), head).is_err());
    assert_eq!(vm.exec().struct_arena_mark(), 0);
}

#[test]
fn resume_scratch_rolls_back_when_struct_delivery_fails() {
    let vm = VmContext::new();
    let head = restored_structs(&vm, &[resume_box(&vm)], true);
    assert!(resume_continuation_step(&vm, &resume_target(None), head).is_err());
    assert_eq!(vm.exec().struct_arena_mark(), 0);
}

#[test]
fn resume_scratch_thrown_input_survives_the_first_safepoint() {
    let vm = VmContext::new();
    let m = resume_target(None);
    let head = restored_structs(&vm, &[], false);
    // No handler and no object fields: observe liveness only via the weak handle.
    let thrown = vm.heap().alloc_array(vec![]);
    let weak = vm.heap().make_weak(&thrown).unwrap();
    let before = vm.heap().stats().gc_cycles;
    vm.core().threads().request_auto_collect_for_test();
    vm.threads().force_safepoint();
    let step = super::resume_continuation_with_input(
        &vm, &m, head, super::StepInput::Thrown(thrown),
    ).unwrap();
    assert!(vm.heap().stats().gc_cycles > before);
    assert!(vm.heap().upgrade_weak(&weak).is_some());
    assert!(matches!(step, ContinuationStep::Completed(ExecOutcome::Thrown(v)) if v == thrown));

    // After propagation no interpreter root should retain the exception.
    let next = restored_structs(&vm, &[], false);
    vm.core().threads().request_auto_collect_for_test();
    vm.threads().force_safepoint();
    resume_continuation_step(&vm, &m, next).unwrap();
    assert!(vm.heap().upgrade_weak(&weak).is_none());
}

#[test]
fn resume_scratch_boxes_escaping_local_and_delivered_struct() {
    for sret in [false, true] {
        let vm = VmContext::new();
        let m = resume_target(Some(if sret { 3 } else { 0 }));
        let value = resume_box(&vm);
        let head = restored_structs(&vm, &[value], sret);
        let step = super::resume_continuation_with_input(
            &vm, &m, head, super::StepInput::Value(value),
        ).unwrap();
        let ContinuationStep::Completed(ExecOutcome::Returned(Some(Value::BoxedStruct(obj)))) = step
            else { panic!("returned a stale slot instead of a boxed value") };
        assert_eq!(vm.exec().struct_arena_mark(), 0);
        assert_eq!(crate::object::snapshot_struct_box(&obj).1, [7; 8]);
    }
}

#[test]
fn resume_scratch_preserves_caller_owned_return_slot() {
    let vm = VmContext::new();
    let value = resume_box(&vm);
    let caller = crate::exec::ops::structs::struct_alloc_val(&vm, 1, "Demo.Restored", 8);
    let head = restored_structs(&vm, &[value], false);
    let step = super::resume_continuation_with_input(
        &vm, &resume_target(Some(3)), head, super::StepInput::Value(caller),
    ).unwrap();
    let ContinuationStep::Completed(ExecOutcome::Returned(Some(result))) = step
        else { panic!("expected caller slot") };
    use crate::exec::ops::object::struct_leaf::as_struct_ref;
    assert_eq!(as_struct_ref(&result, "result").unwrap(), as_struct_ref(&caller, "caller").unwrap());
    assert_eq!(vm.exec().struct_arena_mark(), 1);
}

#[test]
fn resume_scratch_recaptures_restored_struct_before_yielding_again() {
    let vm = VmContext::new();
    let builtin = |dst, name: &str, args: &[u32]| Instruction::Builtin(Box::new(BuiltinInsn {
        dst, name: name.into(), args: args.into(),
    }));
    let m = build_module(vec![build_fn("Restore", 0, 4, vec![BasicBlock {
        label: "entry".into(),
        instructions: vec![
            builtin(1, "__async_yield", &[]),
            builtin(2, "__async_suspend", &[1]),
        ],
        terminator: Terminator::Ret { reg: Some(0) },
    }], vec![])]);
    let head = restored_structs(&vm, &[resume_box(&vm)], false);
    let ContinuationStep::Yielded { head: Some(head), .. } = resume_continuation_step(&vm, &m, head).unwrap()
        else { panic!("expected a second suspension") };
    assert_eq!(vm.exec().struct_arena_mark(), 0);
    let step = resume_continuation_step(&vm, &m, head).unwrap();
    let ContinuationStep::Completed(ExecOutcome::Returned(Some(Value::BoxedStruct(obj)))) = step
        else { panic!("lost the restored value after yielding again") };
    assert_eq!(crate::object::snapshot_struct_box(&obj).1, [7; 8]);
    assert_eq!(vm.exec().struct_arena_mark(), 0);
}

#[test]
fn logical_stack_and_samples_include_only_active_async_parents() {
    let vm = VmContext::new();
    let module = resume_target(None);
    let regs = Vec::new();
    crate::exec::push_frame(&vm, crate::exec::frames::VmFrame::new(&module.functions[0], &regs));
    let parent = restored_structs(&vm, &[], false);
    vm.exec().push_active_async_parent(Some(parent), 0);
    assert_eq!(vm.exec().logical_stack()[0].func_name.as_ref(), "Restore");
    assert_eq!(vm.exec().sample_frame_names()[0].as_ref(), "Restore");
    assert_eq!(vm.exec().sample_frame_names().len(), 2);
    vm.exec().pop_active_async_parent();
    assert_eq!(vm.exec().logical_stack().len(), 1);
    vm.exec().pop_frame();
    assert!(vm.exec().logical_stack().is_empty());
}

#[cfg(feature = "jit")]
#[test]
fn jit_promoted_int_and_float_regs_survive_async_suspend_and_copy() {
    use crate::zpkg::ir::reg_type::IrType;

    // Function with typed I64 & F64 registers (promoted by 2C) plus Copy:
    // r0 = 10L; r1 = r0 (Copy); r0 = r0 + r1 (20L);
    // r2 = 2.5; r3 = r2 (Copy); r2 = r2 + r3 (5.0);
    // r4 = __async_yield(); r5 = __async_suspend(r4);
    // r0 = r0 + r1 (30L); r2 = r2 + r3 (7.5);
    // r6 = (long)r2 (7L); r0 = r0 + r6 (37L); return r0.
    let mut def = crate::zpkg::ir::Function {
        name: "Demo.PromotedSuspend".to_string(),
        param_count: 0,
        ret_type: "long".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 0, val: 10 },
                Instruction::Copy { dst: 1, src: 0 },
                Instruction::Add { dst: 0, a: 0, b: 1 },
                Instruction::ConstF64 { dst: 2, val: 2.5 },
                Instruction::Copy { dst: 3, src: 2 },
                Instruction::Add { dst: 2, a: 2, b: 3 },
                Instruction::Builtin(Box::new(BuiltinInsn {
                    dst: 4,
                    name: "__async_yield".into(),
                    args: Box::new([]),
                })),
                Instruction::Builtin(Box::new(BuiltinInsn {
                    dst: 5,
                    name: "__async_suspend".into(),
                    args: Box::new([4]),
                })),
                Instruction::Add { dst: 0, a: 0, b: 1 },
                Instruction::Add { dst: 2, a: 2, b: 3 },
                Instruction::Convert { dst: 6, src: 2, to_tag: 0x05 },
                Instruction::Add { dst: 0, a: 0, b: 6 },
            ],
            terminator: Terminator::Ret { reg: Some(0) },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 6,
        cold: None,
        reg_types: Box::new([
            IrType::I64,
            IrType::I64,
            IrType::F64,
            IrType::F64,
            IrType::Unknown,
            IrType::Unknown,
            IrType::I64,
        ]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    };
    def.prepare();
    let m = build_module(vec![Function::new(def)]);
    let vm = VmContext::new();
    unsafe {
        crate::components::bridge::test_bind_execution(
            &vm,
            Some((crate::components::abi::Z42_COMPONENT_ID_JIT, z42_jit::z42_jit_init)),
        )
        .expect("bind optimizing engine");
    }
    let tier = crate::exec::engine::install_optimizing_tier(
        &vm,
        &m,
        crate::config::runtime_config().jit_config(),
    )
    .expect("install jit");
    let out = tier
        .invoke_entry(&vm, &m, &m.functions[0], &[])
        .expect("invoke PromotedSuspend");
    assert!(matches!(out, ExecOutcome::Suspended));
    let resumed = super::block_on_continuation(&vm, &m).expect("resumes to completion");
    assert!(
        matches!(resumed, ExecOutcome::Returned(Some(Value::I64(37)))),
        "expected 37 (30L + (long)7.5), got {resumed:?}"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_resume_entry_handles_multi_site_loop_and_re_suspend() {
    use crate::zpkg::ir::reg_type::IrType;

    // Loops `rounds` times (r0), suspending at TWO distinct __async_suspend sites per iteration
    // so the Cranelift `Switch` (br_table) resume entry is exercised across both sites while
    // keeping promoted integer accumulator (r1) and loop index (r2) intact across every resume.
    let mut def = crate::zpkg::ir::Function {
        name: "Demo.MultiSiteResume".to_string(),
        param_count: 1,
        ret_type: "long".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 1, val: 0 }, // acc
                    Instruction::ConstI64 { dst: 2, val: 0 }, // i
                    Instruction::ConstI64 { dst: 3, val: 1 }, // one
                ],
                terminator: Terminator::Br { label: "cond".into() },
            },
            BasicBlock {
                label: "cond".into(),
                instructions: vec![Instruction::Lt { dst: 4, a: 2, b: 0 }],
                terminator: Terminator::BrCond {
                    cond: 4,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            },
            BasicBlock {
                label: "body".into(),
                instructions: vec![
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 5,
                        name: "__async_yield".into(),
                        args: Box::new([]),
                    })),
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 6,
                        name: "__async_suspend".into(),
                        args: Box::new([5]),
                    })),
                    Instruction::Add { dst: 1, a: 1, b: 2 },
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 5,
                        name: "__async_yield".into(),
                        args: Box::new([]),
                    })),
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 6,
                        name: "__async_suspend".into(),
                        args: Box::new([5]),
                    })),
                    Instruction::Add { dst: 2, a: 2, b: 3 },
                    Instruction::Add { dst: 1, a: 1, b: 2 },
                ],
                terminator: Terminator::Br { label: "cond".into() },
            },
            BasicBlock {
                label: "exit".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(1) },
            },
        ],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 1,
        params_from: 0xFF,
        max_reg: 6,
        cold: None,
        reg_types: Box::new([
            IrType::I64,
            IrType::I64,
            IrType::I64,
            IrType::I64,
            IrType::Bool,
            IrType::Unknown,
            IrType::Unknown,
        ]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    };
    def.prepare();
    let m = build_module(vec![Function::new(def)]);
    let vm = VmContext::new();
    unsafe {
        crate::components::bridge::test_bind_execution(
            &vm,
            Some((crate::components::abi::Z42_COMPONENT_ID_JIT, z42_jit::z42_jit_init)),
        )
        .expect("bind optimizing engine");
    }
    let tier = crate::exec::engine::install_optimizing_tier(
        &vm,
        &m,
        crate::config::runtime_config().jit_config(),
    )
    .expect("install jit");
    // 5 iterations: for i in 0..5, acc += i + (i + 1) = sum(2i+1) = 25.
    let out = tier
        .invoke_entry(&vm, &m, &m.functions[0], &[Value::I64(5)])
        .expect("invoke MultiSiteResume");
    assert!(matches!(out, ExecOutcome::Suspended));
    let compiled_before = vm.counters().jit_methods_compiled.load(std::sync::atomic::Ordering::Relaxed);
    let resumed = super::block_on_continuation(&vm, &m).expect("resumes to completion");
    let compiled_after = vm.counters().jit_methods_compiled.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        matches!(resumed, ExecOutcome::Returned(Some(Value::I64(25)))),
        "expected 25, got {resumed:?}"
    );
    assert!(
        compiled_after > compiled_before,
        "expected native resume_entry to compile during repeated resumes ({compiled_before} -> {compiled_after})"
    );
}

#[test]
fn colorless_direct_call_and_builtin_suspend_without_async_suspend_interp() {
    use crate::zpkg::ir::CallInsn;

    // Leaf(x): directly executes `__async_yield` with NO `__async_suspend` follower, then returns x + 10.
    let mut leaf = crate::zpkg::ir::Function {
        name: "Demo.ColorlessLeaf".to_string(),
        param_count: 1,
        ret_type: "long".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::Builtin(Box::new(BuiltinInsn {
                    dst: 1,
                    name: "__async_yield".into(),
                    args: Box::new([]),
                })),
                Instruction::ConstI64 { dst: 2, val: 10 },
                Instruction::Add { dst: 3, a: 0, b: 2 },
            ],
            terminator: Terminator::Ret { reg: Some(3) },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 1,
        params_from: 0xFF,
        max_reg: 3,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    };
    leaf.prepare();

    // Caller(x): calls Demo.ColorlessLeaf(x) directly with NO `__async_suspend`, then adds x.
    let mut caller = crate::zpkg::ir::Function {
        name: "Demo.ColorlessCaller".to_string(),
        param_count: 1,
        ret_type: "long".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::Call(Box::new(CallInsn {
                    dst: 1,
                    func: "Demo.ColorlessLeaf".into(),
                    args: Box::new([0]),
                    method_type_args: Box::new([]),
                })),
                Instruction::Add { dst: 2, a: 1, b: 0 },
            ],
            terminator: Terminator::Ret { reg: Some(2) },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 1,
        params_from: 0xFF,
        max_reg: 2,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    };
    caller.prepare();

    let m = build_module(vec![Function::new(leaf), Function::new(caller)]);
    let vm = VmContext::new();
    let out = crate::exec::invoke_mode(&vm, ExecMode::Interp, &m, &m.functions[1], &[Value::I64(7)])
        .expect("invoke ColorlessCaller");
    assert!(matches!(out, ExecOutcome::Suspended), "expected Suspended, got {out:?}");
    let resumed = super::block_on_continuation(&vm, &m).expect("resume to completion");
    // (7 + 10) + 7 = 24
    assert!(
        matches!(resumed, ExecOutcome::Returned(Some(Value::I64(24)))),
        "expected 24, got {resumed:?}"
    );
}

#[cfg(feature = "jit")]
#[test]
fn colorless_jit_call_and_loop_resume_entry_without_async_suspend() {
    use crate::zpkg::ir::reg_type::IrType;
    use crate::zpkg::ir::CallInsn;

    // ColorlessLeaf(x): directly executes `__async_yield` with NO `__async_suspend`, returns x * 2.
    let mut leaf = crate::zpkg::ir::Function {
        name: "Demo.JitColorlessLeaf".to_string(),
        param_count: 1,
        ret_type: "long".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::Builtin(Box::new(BuiltinInsn {
                    dst: 1,
                    name: "__async_yield".into(),
                    args: Box::new([]),
                })),
                Instruction::Add { dst: 2, a: 0, b: 0 },
            ],
            terminator: Terminator::Ret { reg: Some(2) },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 1,
        params_from: 0xFF,
        max_reg: 2,
        cold: None,
        reg_types: Box::new([IrType::I64, IrType::Unknown, IrType::I64]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    };
    leaf.prepare();

    // Loops `rounds` (r0) times, calling ColorlessLeaf(i) directly (NO `__async_suspend`)
    // while keeping promoted accumulator (r1) and loop index (r2) in Cranelift variables.
    let mut loop_fn = crate::zpkg::ir::Function {
        name: "Demo.JitColorlessLoop".to_string(),
        param_count: 1,
        ret_type: "long".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 1, val: 0 }, // acc
                    Instruction::ConstI64 { dst: 2, val: 0 }, // i
                    Instruction::ConstI64 { dst: 3, val: 1 }, // one
                ],
                terminator: Terminator::Br { label: "cond".into() },
            },
            BasicBlock {
                label: "cond".into(),
                instructions: vec![Instruction::Lt { dst: 4, a: 2, b: 0 }],
                terminator: Terminator::BrCond {
                    cond: 4,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            },
            BasicBlock {
                label: "body".into(),
                instructions: vec![
                    Instruction::Copy { dst: 5, src: 2 },
                    Instruction::Call(Box::new(CallInsn {
                        dst: 6,
                        func: "Demo.JitColorlessLeaf".into(),
                        args: Box::new([5]),
                        method_type_args: Box::new([]),
                    })),
                    Instruction::Add { dst: 1, a: 1, b: 6 },
                    Instruction::Add { dst: 2, a: 2, b: 3 },
                ],
                terminator: Terminator::Br { label: "cond".into() },
            },
            BasicBlock {
                label: "exit".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(1) },
            },
        ],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 1,
        params_from: 0xFF,
        max_reg: 6,
        cold: None,
        reg_types: Box::new([
            IrType::I64,
            IrType::I64,
            IrType::I64,
            IrType::I64,
            IrType::Bool,
            IrType::I64,
            IrType::I64,
        ]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    };
    loop_fn.prepare();

    let m = build_module(vec![Function::new(leaf), Function::new(loop_fn)]);
    let vm = VmContext::new();
    unsafe {
        crate::components::bridge::test_bind_execution(
            &vm,
            Some((crate::components::abi::Z42_COMPONENT_ID_JIT, z42_jit::z42_jit_init)),
        )
        .expect("bind optimizing engine");
    }
    let tier = crate::exec::engine::install_optimizing_tier(
        &vm,
        &m,
        crate::config::runtime_config().jit_config(),
    )
    .expect("install jit");
    // 6 iterations: sum_{i=0..6} (2*i) = 30.
    let out = tier
        .invoke_entry(&vm, &m, &m.functions[1], &[Value::I64(6)])
        .expect("invoke JitColorlessLoop");
    assert!(matches!(out, ExecOutcome::Suspended), "expected Suspended, got {out:?}");
    let compiled_before =
        vm.counters().jit_methods_compiled.load(std::sync::atomic::Ordering::Relaxed);
    let resumed = super::block_on_continuation(&vm, &m).expect("resumes to completion");
    let compiled_after =
        vm.counters().jit_methods_compiled.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        matches!(resumed, ExecOutcome::Returned(Some(Value::I64(30)))),
        "expected 30, got {resumed:?}"
    );
    assert!(
        compiled_after > compiled_before,
        "expected native resume_entry to compile during repeated colorless resumes ({compiled_before} -> {compiled_after})"
    );
}

#[test]
fn ref_parameters_survive_repeated_suspension_and_write_back_on_return() {
    let suspend = || Instruction::Builtin(Box::new(BuiltinInsn {
        dst: 2, name: "__async_yield".into(), args: Box::new([]),
    }));
    let callee = build_fn("Demo.Fill", 2, 2, vec![BasicBlock {
        label: "entry".into(),
        instructions: vec![
            Instruction::ConstI64 { dst: 0, val: 40 },
            suspend(),
            suspend(),
            Instruction::ConstI64 { dst: 1, val: 2 },
        ],
        terminator: Terminator::Ret { reg: None },
    }], vec![]);
    let caller = build_fn("Demo.Read", 0, 4, vec![BasicBlock {
        label: "entry".into(),
        instructions: vec![
            Instruction::ConstI64 { dst: 0, val: 0 },
            Instruction::ConstI64 { dst: 1, val: 0 },
            Instruction::LoadLocalAddr { dst: 2, slot: 0 },
            Instruction::LoadLocalAddr { dst: 3, slot: 1 },
            Instruction::Call(Box::new(CallInsn {
                dst: 4, func: "Demo.Fill".into(), args: Box::new([2, 3]),
                method_type_args: Box::new([]),
            })),
            Instruction::Add { dst: 4, a: 0, b: 1 },
        ],
        terminator: Terminator::Ret { reg: Some(4) },
    }], vec![]);
    let m = build_module(vec![callee, caller]);
    let vm = VmContext::new();
    let out = crate::exec::invoke_mode(&vm, ExecMode::Interp, &m, &m.functions[1], &[]).unwrap();
    assert!(matches!(out, ExecOutcome::Suspended));
    let out = super::block_on_continuation(&vm, &m).unwrap();
    assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(42)))), "{out:?}");

    #[cfg(all(
        feature = "jit",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    {
        let vm_jit = VmContext::new();
        unsafe {
            crate::components::bridge::test_bind_execution(
                &vm_jit,
                Some((crate::components::abi::Z42_COMPONENT_ID_JIT, z42_jit::z42_jit_init)),
            )
            .expect("bind optimizing engine");
        }
        let mut cfg = crate::config::runtime_config().jit_config();
        cfg.threshold = 1;
        let tier = crate::exec::engine::install_optimizing_tier(&vm_jit, &m, cfg)
            .expect("install jit");
        let out_jit = tier.invoke_entry(&vm_jit, &m, &m.functions[1], &[]).unwrap();
        assert!(matches!(out_jit, ExecOutcome::Suspended), "expected JIT Suspended, got {out_jit:?}");
        let resumed_jit = super::block_on_continuation(&vm_jit, &m).unwrap();
        assert!(
            matches!(resumed_jit, ExecOutcome::Returned(Some(Value::I64(42)))),
            "expected 42 from JIT ref+suspend, got {resumed_jit:?}"
        );
    }
}
