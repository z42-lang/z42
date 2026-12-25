//! Cross-engine parity tests for packed `byte[]` (`ArrayMode::Bytes` / `PackedArrayMode::Bytes`)
//! inline fast paths in both `z42-interp` and `z42-jit`.

use super::test_support::{call_fn, default_config, install, invoke_baseline, resolve_id};
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Function, Module};
use crate::object::{ArrayObject, ElemType, Value};
use crate::vm::VmContext;
use crate::zpkg::ir::{BasicBlock, ExecMode, Instruction, Terminator};
use crate::zpkg::IrType;

fn make_fn(
    name: &str,
    param_count: usize,
    reg_types: Vec<IrType>,
    blocks: Vec<BasicBlock>,
) -> Function {
    let max_reg = reg_types.len().saturating_sub(1) as u32;
    let block_index = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_ref().to_owned(), i))
        .collect();
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count,
        ret_type: "long".to_string(),
        param_types: Box::new([]),
        param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks,
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: param_count as u16,
        params_from: 0xFF,
        max_reg,
        cold: None,
        reg_types: reg_types.into_boxed_slice(),
        block_index,
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn make_module(functions: Vec<Function>) -> Module {
    let func_index = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "PackedBytesParity".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    )
}

fn expect_i64(out: ExecOutcome) -> i64 {
    match out {
        ExecOutcome::Returned(Some(Value::I64(n))) => n,
        other => panic!("expected Returned(Some(I64)), got {other:?}"),
    }
}

fn run_both(vm: &VmContext, m: &Module, name: &str, args: &[Value]) -> (ExecOutcome, ExecOutcome) {
    let idx = m.func_index[name];
    let f = &m.functions[idx];
    let interp_out = invoke_baseline(vm, m, f, args).expect("interp runs");
    install(vm, m, default_config()).expect("install jit");
    assert!(resolve_id(vm, idx), "{name} compiles to JIT");
    let jit_out = call_fn(vm, m, f, args).expect("jit runs");
    (interp_out, jit_out)
}

#[test]
fn packed_bytes_direct_and_hoisted_loops_match_across_engines() {
    // 1. Direct (non-hoisted) U8 write + I32 truncated write + U8 unsigned read.
    let direct = make_fn(
        "direct_rw",
        2,
        vec![
            IrType::Ref, // r0: byte[]
            IrType::I32, // r1: idx
            IrType::U8,  // r2: u8 val 0xFF
            IrType::I32, // r3: i32 val 0x1A5 -> truncates to 0xA5 (165)
            IrType::I32, // r4: idx + 1
            IrType::I32, // r5: const 1
            IrType::U8,  // r6: read back r0[idx]
            IrType::U8,  // r7: read back r0[idx+1]
            IrType::I64, // r8: r6 * 1000 + r7
            IrType::I64, // r9: const 1000
        ],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI32 { dst: 2, val: 255 },
                Instruction::ConstI32 { dst: 3, val: 0x1A5 },
                Instruction::ConstI32 { dst: 5, val: 1 },
                Instruction::Add { dst: 4, a: 1, b: 5 },
                Instruction::ArraySet { arr: 0, idx: 1, val: 2 },
                Instruction::ArraySet { arr: 0, idx: 4, val: 3 },
                Instruction::ArrayGet { dst: 6, arr: 0, idx: 1 },
                Instruction::ArrayGet { dst: 7, arr: 0, idx: 4 },
                Instruction::ConstI64 { dst: 9, val: 1000 },
                Instruction::Mul { dst: 8, a: 6, b: 9 },
                Instruction::Add { dst: 8, a: 8, b: 7 },
            ],
            terminator: Terminator::Ret { reg: Some(8) },
        }],
    );

    // 2. Hoisted non-BCE loop writing IrType::I32 values into byte[] and reading via IrType::U8.
    let hoisted_i32_store = make_fn(
        "hoisted_i32_store",
        1,
        vec![
            IrType::Ref,  // r0: byte[]
            IrType::I32,  // r1: i
            IrType::I32,  // r2: len
            IrType::I32,  // r3: step 1
            IrType::Bool, // r4: cond
            IrType::I32,  // r5: i32 value (0x100 + i * 37)
            IrType::I32,  // r6: const 37
            IrType::I32,  // r7: const 256
            IrType::U8,   // r8: read back byte
            IrType::I64,  // r9: checksum
        ],
        vec![
            BasicBlock {
                label: "pre".into(),
                instructions: vec![
                    Instruction::ConstI32 { dst: 1, val: 0 },
                    Instruction::ArrayLen { dst: 2, arr: 0 },
                    Instruction::ConstI32 { dst: 3, val: 1 },
                    Instruction::ConstI32 { dst: 6, val: 37 },
                    Instruction::ConstI32 { dst: 7, val: 256 },
                    Instruction::ConstI64 { dst: 9, val: 0 },
                    Instruction::Lt { dst: 4, a: 1, b: 2 },
                ],
                terminator: Terminator::BrCond {
                    cond: 4,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            },
            BasicBlock {
                label: "body".into(),
                instructions: vec![
                    Instruction::Mul { dst: 5, a: 1, b: 6 },
                    Instruction::Add { dst: 5, a: 5, b: 7 },
                    Instruction::ArraySet { arr: 0, idx: 1, val: 5 },
                    Instruction::ArrayGet { dst: 8, arr: 0, idx: 1 },
                    Instruction::Add { dst: 9, a: 9, b: 8 },
                    Instruction::Add { dst: 1, a: 1, b: 3 },
                    Instruction::Lt { dst: 4, a: 1, b: 2 },
                ],
                terminator: Terminator::BrCond {
                    cond: 4,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            },
            BasicBlock {
                label: "exit".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(9) },
            },
        ],
    );

    // 3. Hoisted BCE read-only sum loop expecting IrType::U8 (tests both byte[] and int[] mismatch).
    let sum_u8 = make_fn(
        "sum_u8",
        1,
        vec![
            IrType::Ref,  // r0: array (byte[] or mismatched int[])
            IrType::I64,  // r1: sum
            IrType::I32,  // r2: i
            IrType::I32,  // r3: len
            IrType::I32,  // r4: step 1
            IrType::Bool, // r5: cond
            IrType::U8,   // r6: elem
        ],
        vec![
            BasicBlock {
                label: "pre".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 1, val: 0 },
                    Instruction::ConstI32 { dst: 2, val: 0 },
                    Instruction::ArrayLen { dst: 3, arr: 0 },
                    Instruction::ConstI32 { dst: 4, val: 1 },
                    Instruction::Lt { dst: 5, a: 2, b: 3 },
                ],
                terminator: Terminator::BrCond {
                    cond: 5,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            },
            BasicBlock {
                label: "body".into(),
                instructions: vec![
                    Instruction::ArrayGet { dst: 6, arr: 0, idx: 2 },
                    Instruction::Add { dst: 1, a: 1, b: 6 },
                    Instruction::Add { dst: 2, a: 2, b: 4 },
                    Instruction::Lt { dst: 5, a: 2, b: 3 },
                ],
                terminator: Terminator::BrCond {
                    cond: 5,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            },
            BasicBlock {
                label: "exit".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(1) },
            },
        ],
    );

    let m = make_module(vec![direct, hoisted_i32_store, sum_u8]);
    let vm = VmContext::new();
    let heap = vm.heap();

    // Direct read/write & truncation + OOB parity
    let b_direct_i = ArrayObject::alloc_typed_filled(heap, ElemType::intern("byte"), 4, Value::I64(0));
    let b_direct_j = ArrayObject::alloc_typed_filled(heap, ElemType::intern("byte"), 4, Value::I64(0));
    let idx_direct = m.func_index["direct_rw"];
    let direct_interp =
        invoke_baseline(&vm, &m, &m.functions[idx_direct], &[b_direct_i, Value::I64(1)]).unwrap();
    install(&vm, &m, default_config()).unwrap();
    assert!(resolve_id(&vm, idx_direct));
    let direct_jit =
        call_fn(&vm, &m, &m.functions[idx_direct], &[b_direct_j, Value::I64(1)]).unwrap();
    assert_eq!(expect_i64(direct_interp), 255_165);
    assert_eq!(expect_i64(direct_jit), 255_165);

    // OOB index must raise IndexOutOfRangeException identically in both engines.
    let oob_i = invoke_baseline(&vm, &m, &m.functions[idx_direct], &[b_direct_i, Value::I64(3)])
        .expect_err("interp OOB must fail");
    let oob_j = call_fn(&vm, &m, &m.functions[idx_direct], &[b_direct_j, Value::I64(3)])
        .expect_err("jit OOB must fail");
    assert!(oob_i.to_string().contains("IndexOutOfRangeException"), "interp err: {oob_i}");
    assert!(oob_j.to_string().contains("IndexOutOfRangeException"), "jit err: {oob_j}");

    // Hoisted I32 store into byte[] + U8 readback parity.
    let b_loop_i = ArrayObject::alloc_typed_filled(heap, ElemType::intern("byte"), 16, Value::I64(0));
    let b_loop_j = ArrayObject::alloc_typed_filled(heap, ElemType::intern("byte"), 16, Value::I64(0));
    let idx_loop = m.func_index["hoisted_i32_store"];
    let expected_sum: i64 = (0..16).map(|i| ((256 + i * 37) & 0xFF) as i64).sum();
    let loop_interp = invoke_baseline(&vm, &m, &m.functions[idx_loop], &[b_loop_i]).unwrap();
    assert!(resolve_id(&vm, idx_loop));
    let loop_jit = call_fn(&vm, &m, &m.functions[idx_loop], &[b_loop_j]).unwrap();
    assert_eq!(expect_i64(loop_interp), expected_sum);
    assert_eq!(expect_i64(loop_jit), expected_sum);

    // BCE sum_u8 on byte[] (fast path) AND on int[] (width mismatch fallback).
    let (sum_byte_i, sum_byte_j) = run_both(&vm, &m, "sum_u8", &[b_loop_j]);
    assert_eq!(expect_i64(sum_byte_i), expected_sum);
    assert_eq!(expect_i64(sum_byte_j), expected_sum);

    let int_arr = ArrayObject::alloc_typed(
        heap,
        "int",
        vec![Value::I64(10), Value::I64(300), Value::I64(-5), Value::I64(42)],
    );
    let (sum_int_i, sum_int_j) = run_both(&vm, &m, "sum_u8", &[int_arr]);
    assert_eq!(expect_i64(sum_int_i), 347);
    assert_eq!(expect_i64(sum_int_j), 347);
}
