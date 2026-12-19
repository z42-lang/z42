//! Cross-engine parity and fast-path tests for JIT `JitDirectCallIc` and inline
//! `AbiFrameStack` push/pop (`z42-jit` vs `z42-interp`).

use std::sync::Arc;

use super::test_support::{call_fn, install_with_threshold, invoke_baseline};
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Function, Module};
use crate::object::tokens::TypeId;
use crate::object::{StructFieldLayout, StructTypeLayout, TypeDesc, TypeDescCold, Value};
use crate::vm::VmContext;
use crate::zpkg::index::name::NameIndex;
use crate::zpkg::ir::{
    BasicBlock, CallInsn, ExecMode, Instruction, ObjNewInsn, Terminator, CLASS_FLAG_STRUCT,
};
use crate::zpkg::IrType;

fn make_func(
    name: &str,
    param_count: usize,
    reg_types: &[IrType],
    blocks: Vec<BasicBlock>,
) -> Function {
    let block_index = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_ref().to_owned(), i))
        .collect();
    Function::new(crate::zpkg::ir::Function {
        name: name.into(),
        param_count,
        ret_type: "int".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks,
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: param_count as u16,
        params_from: 0xFF,
        max_reg: reg_types.len().saturating_sub(1) as u32,
        cold: None,
        reg_types: reg_types.to_vec().into_boxed_slice(),
        block_index,
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn make_module(functions: Vec<Function>, types: Vec<Arc<TypeDesc>>) -> Module {
    let func_index = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "direct_call_parity".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        types.into_iter().map(|t| (t.name.clone(), t)).collect(),
    )
}

fn call_insn(dst: u32, func: &str, args: &[u32]) -> Instruction {
    Instruction::Call(Box::new(CallInsn {
        dst,
        func: func.into(),
        args: args.to_vec().into_boxed_slice(),
        method_type_args: Box::default(),
    }))
}

fn expect_returned_i64(out: ExecOutcome) -> i64 {
    match out {
        ExecOutcome::Returned(Some(Value::I64(v))) => v,
        other => panic!("expected Returned(I64), got {other:?}"),
    }
}

fn expect_thrown_i64(out: ExecOutcome) -> i64 {
    match out {
        ExecOutcome::Thrown(Value::I64(v)) => v,
        other => panic!("expected Thrown(I64), got {other:?}"),
    }
}

fn fib_and_step_module() -> Module {
    // Fib(n): if n < 2 return n else return Fib(n-1) + Fib(n-2)
    let fib = make_func(
        "Direct.Fib",
        1,
        &[
            IrType::I32,  // r0: n
            IrType::I32,  // r1: 2
            IrType::Bool, // r2: n < 2
            IrType::I32,  // r3: 1
            IrType::I32,  // r4: n - 1
            IrType::I32,  // r5: Fib(n - 1)
            IrType::I32,  // r6: n - 2
            IrType::I32,  // r7: Fib(n - 2)
            IrType::I32,  // r8: sum
        ],
        vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 1, val: 2 },
                    Instruction::Lt { dst: 2, a: 0, b: 1 },
                ],
                terminator: Terminator::BrCond {
                    cond: 2,
                    true_label: "base".into(),
                    false_label: "rec".into(),
                },
            },
            BasicBlock {
                label: "base".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(0) },
            },
            BasicBlock {
                label: "rec".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 3, val: 1 },
                    Instruction::Sub { dst: 4, a: 0, b: 3 },
                    call_insn(5, "Direct.Fib", &[4]),
                    Instruction::Sub { dst: 6, a: 0, b: 1 },
                    call_insn(7, "Direct.Fib", &[6]),
                    Instruction::Add { dst: 8, a: 5, b: 7 },
                ],
                terminator: Terminator::Ret { reg: Some(8) },
            },
        ],
    );

    // Step(a, b): 2-arg numeric direct call (must hit JitDirectCallIc, not append/index-get)
    let step = make_func(
        "Direct.Step",
        2,
        &[IrType::I32, IrType::I32, IrType::I32, IrType::I32, IrType::I32],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::Add { dst: 2, a: 0, b: 1 },
                Instruction::ConstI64 { dst: 3, val: 3 },
                Instruction::BitXor { dst: 4, a: 2, b: 3 },
            ],
            terminator: Terminator::Ret { reg: Some(4) },
        }],
    );

    // Driver(n): returns Fib(n) + Step(n, 7)
    let driver = make_func(
        "Direct.Driver",
        1,
        &[IrType::I32, IrType::I32, IrType::I32, IrType::I32, IrType::I32],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                call_insn(1, "Direct.Fib", &[0]),
                Instruction::ConstI64 { dst: 2, val: 7 },
                call_insn(3, "Direct.Step", &[0, 2]),
                Instruction::Add { dst: 4, a: 1, b: 3 },
            ],
            terminator: Terminator::Ret { reg: Some(4) },
        }],
    );

    make_module(vec![fib, step, driver], Vec::new())
}

#[test]
fn direct_call_ic_hits_fast_path_for_1arg_recursion_and_2arg_numeric_calls() {
    let module = fib_and_step_module();
    let driver = module.function_row("Direct.Driver").unwrap().1;
    let args = [Value::I64(10)];

    let vm_interp = VmContext::new();
    let expected = expect_returned_i64(invoke_baseline(&vm_interp, &module, driver, &args).unwrap());

    let vm_jit = VmContext::new();
    install_with_threshold(&vm_jit, &module, 0);

    // Warm up Driver, Fib (1-arg recursive), and Step (2-arg numeric).
    let warm = expect_returned_i64(call_fn(&vm_jit, &module, driver, &args).unwrap());
    assert_eq!(warm, expected);

    // Steady state: every call inside Driver -> Fib / Step must stay on JitDirectCallIc.
    let hits_before = z42_jit::test_hooks::call_helper_hits();
    let steady = expect_returned_i64(call_fn(&vm_jit, &module, driver, &args).unwrap());
    let hits_after = z42_jit::test_hooks::call_helper_hits();
    assert_eq!(steady, expected);
    assert_eq!(
        hits_after - hits_before,
        0,
        "steady-state 1-arg recursive + 2-arg numeric calls must not hit jit_call_direct helper"
    );
    assert_eq!(vm_jit.exec().frame_stack_depth(), 0);
}

#[test]
fn direct_call_ic_deep_recursion_grows_frame_stack_and_reg_slab() {
    // SumDown(n): if n <= 0 return 0 else return n + SumDown(n - 1)
    let sum_down = make_func(
        "Direct.SumDown",
        1,
        &[
            IrType::I32,  // r0: n
            IrType::I32,  // r1: 0
            IrType::Bool, // r2: n <= 0
            IrType::I32,  // r3: 1
            IrType::I32,  // r4: n - 1
            IrType::I32,  // r5: SumDown(n - 1)
            IrType::I32,  // r6: n + r5
        ],
        vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 1, val: 0 },
                    Instruction::Le { dst: 2, a: 0, b: 1 },
                ],
                terminator: Terminator::BrCond {
                    cond: 2,
                    true_label: "done".into(),
                    false_label: "rec".into(),
                },
            },
            BasicBlock {
                label: "done".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(1) },
            },
            BasicBlock {
                label: "rec".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 3, val: 1 },
                    Instruction::Sub { dst: 4, a: 0, b: 3 },
                    call_insn(5, "Direct.SumDown", &[4]),
                    Instruction::Add { dst: 6, a: 0, b: 5 },
                ],
                terminator: Terminator::Ret { reg: Some(6) },
            },
        ],
    );
    let module = make_module(vec![sum_down], Vec::new());
    let func = module.function_row("Direct.SumDown").unwrap().1;
    // Depth 96 exceeds INITIAL_FRAME_CAP (64) to exercise frame-stack growth.
    let args = [Value::I64(96)];

    let vm_interp = VmContext::new();
    let expected = expect_returned_i64(invoke_baseline(&vm_interp, &module, func, &args).unwrap());
    assert_eq!(expected, 96 * 97 / 2);

    let vm_jit = VmContext::new();
    install_with_threshold(&vm_jit, &module, 0);

    // First call grows AbiFrameStack (> 64) and RegSlab.
    let first = expect_returned_i64(call_fn(&vm_jit, &module, func, &args).unwrap());
    assert_eq!(first, expected);
    assert_eq!(vm_jit.exec().frame_stack_depth(), 0);

    // Second call at the same depth must run with zero helper fallbacks.
    let hits_before = z42_jit::test_hooks::call_helper_hits();
    let second = expect_returned_i64(call_fn(&vm_jit, &module, func, &args).unwrap());
    let hits_after = z42_jit::test_hooks::call_helper_hits();
    assert_eq!(second, expected);
    assert_eq!(hits_after - hits_before, 0);
    assert_eq!(vm_jit.exec().frame_stack_depth(), 0);
}

#[test]
fn direct_call_ic_exception_unwinds_frames_and_matches_interpreter() {
    // Inner(n, do_throw): if n == 0 { if do_throw != 0 throw 99 else return 42 } else Inner(n - 1, do_throw)
    let inner = make_func(
        "Direct.Inner",
        2,
        &[
            IrType::I32,  // r0: n
            IrType::I32,  // r1: do_throw
            IrType::I32,  // r2: 0
            IrType::Bool, // r3: n == 0
            IrType::Bool, // r4: do_throw != 0
            IrType::I32,  // r5: 99 / 42
            IrType::I32,  // r6: 1
            IrType::I32,  // r7: n - 1
            IrType::I32,  // r8: rec result
        ],
        vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 2, val: 0 },
                    Instruction::Eq { dst: 3, a: 0, b: 2 },
                ],
                terminator: Terminator::BrCond {
                    cond: 3,
                    true_label: "leaf".into(),
                    false_label: "rec".into(),
                },
            },
            BasicBlock {
                label: "leaf".into(),
                instructions: vec![Instruction::Ne { dst: 4, a: 1, b: 2 }],
                terminator: Terminator::BrCond {
                    cond: 4,
                    true_label: "do_throw".into(),
                    false_label: "ok".into(),
                },
            },
            BasicBlock {
                label: "do_throw".into(),
                instructions: vec![Instruction::ConstI64 { dst: 5, val: 99 }],
                terminator: Terminator::Throw { reg: 5 },
            },
            BasicBlock {
                label: "ok".into(),
                instructions: vec![Instruction::ConstI64 { dst: 5, val: 42 }],
                terminator: Terminator::Ret { reg: Some(5) },
            },
            BasicBlock {
                label: "rec".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 6, val: 1 },
                    Instruction::Sub { dst: 7, a: 0, b: 6 },
                    call_insn(8, "Direct.Inner", &[7, 1]),
                ],
                terminator: Terminator::Ret { reg: Some(8) },
            },
        ],
    );
    let module = make_module(vec![inner], Vec::new());
    let func = module.function_row("Direct.Inner").unwrap().1;

    let vm_interp = VmContext::new();
    let expected = expect_thrown_i64(
        invoke_baseline(&vm_interp, &module, func, &[Value::I64(4), Value::I64(1)]).unwrap(),
    );
    assert_eq!(expected, 99);

    let vm_jit = VmContext::new();
    install_with_threshold(&vm_jit, &module, 0);

    // Warm the direct-call IC via the non-throwing path first.
    let ok = expect_returned_i64(
        call_fn(&vm_jit, &module, func, &[Value::I64(4), Value::I64(0)]).unwrap(),
    );
    assert_eq!(ok, 42);

    // Now throw through the warmed inline direct-call chain.
    let hits_before = z42_jit::test_hooks::call_helper_hits();
    let thrown = expect_thrown_i64(
        call_fn(&vm_jit, &module, func, &[Value::I64(4), Value::I64(1)]).unwrap(),
    );
    let hits_after = z42_jit::test_hooks::call_helper_hits();
    assert_eq!(thrown, expected);
    assert_eq!(hits_after - hits_before, 0);
    assert_eq!(vm_jit.exec().frame_stack_depth(), 0);
}

#[test]
fn direct_call_ic_arena_dirty_callee_truncates_struct_arena() {
    // AllocStruct(): allocates a value-type struct on struct_arena (bumping arena_seq),
    // returns 7. Inline direct-call pop detects arena_seq mismatch and calls jit_pop_frame.
    let alloc_struct = make_func(
        "Direct.AllocStruct",
        0,
        &[IrType::Unknown, IrType::I32],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ObjNew(Box::new(ObjNewInsn {
                    dst: 0,
                    class_name: "Direct.Pair".into(),
                    ctor_name: "".into(),
                    args: Box::default(),
                    type_args: Box::default(),
                    stack_alloc: false,
                    ctor_known: false,
                })),
                Instruction::ConstI64 { dst: 1, val: 7 },
            ],
            terminator: Terminator::Ret { reg: Some(1) },
        }],
    );
    let caller = make_func(
        "Direct.CallAllocStruct",
        0,
        &[IrType::I32],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![call_insn(0, "Direct.AllocStruct", &[])],
            terminator: Terminator::Ret { reg: Some(0) },
        }],
    );

    let td = Arc::new(TypeDesc {
        name: "Direct.Pair".into(),
        class_flags: CLASS_FLAG_STRUCT,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        vtable_index: NameIndex::new(),
        base_name: None,
        visibility: 0,
        cold: Some(Box::new(TypeDescCold {
            struct_layout: Some(Arc::new(StructTypeLayout {
                union_layout: None,
                embedded_unions: Box::new([]),
                float_field_ranges: Default::default(),
                size: 8,
                ref_offsets: Box::new([]),
                ref_kinds: Box::new([]),
                fields: Box::new([StructFieldLayout {
                    offset: 0,
                    size: 4,
                    kind: 0,
                }]),
            })),
            ..Default::default()
        })),
        id: TypeId::UNRESOLVED,
    });

    let module = make_module(vec![alloc_struct, caller], vec![td]);
    let entry = module.function_row("Direct.CallAllocStruct").unwrap().1;

    let vm_interp = VmContext::new();
    let expected = expect_returned_i64(invoke_baseline(&vm_interp, &module, entry, &[]).unwrap());
    assert_eq!(expected, 7);
    assert_eq!(vm_interp.exec().struct_arena_mark(), 0);

    let vm_jit = VmContext::new();
    install_with_threshold(&vm_jit, &module, 0);

    // Warm IC, then run multiple iterations verifying struct_arena is reclaimed every time
    // and steady-state direct call does not fall back to jit_call_direct.
    let first = expect_returned_i64(call_fn(&vm_jit, &module, entry, &[]).unwrap());
    assert_eq!(first, expected);
    assert_eq!(vm_jit.exec().struct_arena_mark(), 0);

    let hits_before = z42_jit::test_hooks::call_helper_hits();
    for _ in 0..8 {
        let out = expect_returned_i64(call_fn(&vm_jit, &module, entry, &[]).unwrap());
        assert_eq!(out, expected);
        assert_eq!(
            vm_jit.exec().struct_arena_mark(),
            0,
            "arena-dirty direct callee must truncate struct_arena on pop"
        );
    }
    let hits_after = z42_jit::test_hooks::call_helper_hits();
    assert_eq!(hits_after - hits_before, 0);
}
