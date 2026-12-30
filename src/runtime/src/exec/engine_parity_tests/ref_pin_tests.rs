//! Cross-engine parity tests for JIT native `LoadLocalAddr`, `LoadElemAddr`,
//! `LoadFieldAddr`, `PinPtr`, `UnpinPtr`, and `ref` parameter `CopyIn`/`WriteBack`.

use std::sync::Arc;

use super::test_support::{call_fn, default_config, install, invoke_baseline, resolve_id};
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Function, Module};
use crate::object::tokens::TypeId;
use crate::object::{
    ArrayObject, FieldAccess, NativeData, ObjectLayout, TypeDesc, TypeDescCold, Value,
    STRUCT_LEAF_PRIM, TAG_I64,
};
use crate::vm::VmContext;
use crate::zpkg::ir::{
    BasicBlock, CallInsn, ExceptionEntry, ExecMode, FieldGetInsn, FieldSetInsn, FunctionCold,
    Instruction, LoadFieldAddrInsn, Terminator,
};
use crate::zpkg::IrType;

fn make_fn_with_exc(
    name: &str,
    param_count: usize,
    reg_types: Vec<IrType>,
    blocks: Vec<BasicBlock>,
    exc_table: Vec<ExceptionEntry>,
) -> Function {
    let max_reg = reg_types.len().saturating_sub(1) as u32;
    let block_index = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_ref().to_owned(), i))
        .collect();
    let cold = if exc_table.is_empty() {
        None
    } else {
        Some(Box::new(FunctionCold {
            exception_table: exc_table.into_boxed_slice(),
            ..Default::default()
        }))
    };
    let mut raw = crate::zpkg::ir::Function {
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
        cold,
        reg_types: reg_types.into_boxed_slice(),
        block_index,
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    };
    raw.prepare();
    Function::new(raw)
}

fn make_fn(
    name: &str,
    param_count: usize,
    reg_types: Vec<IrType>,
    blocks: Vec<BasicBlock>,
) -> Function {
    make_fn_with_exc(name, param_count, reg_types, blocks, Vec::new())
}

fn make_module(functions: Vec<Function>, types: Vec<Arc<TypeDesc>>) -> Module {
    let func_index = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "RefPinParity".into(),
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

fn expect_i64(out: ExecOutcome) -> i64 {
    match out {
        ExecOutcome::Returned(Some(Value::I64(n))) => n,
        other => panic!("expected Returned(Some(I64)), got {other:?}"),
    }
}

fn failed_or_threw(res: anyhow::Result<ExecOutcome>) -> bool {
    matches!(res, Err(_) | Ok(ExecOutcome::Thrown(_)))
}

fn box_i64_class() -> Arc<TypeDesc> {
    let layout = Arc::new(ObjectLayout {
        size: 8,
        field_offsets: vec![0].into(),
        field_sizes: vec![8].into(),
        field_kinds: vec![STRUCT_LEAF_PRIM].into(),
        ref_cells: Box::new([]),
        union_refs: Box::new([]),
        tparam_cells: Box::new([]),
        field_access: vec![FieldAccess::prim(0, 8, TAG_I64)].into(),
    });
    let mut field_index = crate::zpkg::NameIndex::new();
    field_index.insert("Val".to_string(), 0);
    Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: "BoxI64".into(),
        base_name: None,
        fields: Vec::new(),
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(),
        vtable_index: crate::zpkg::NameIndex::new(),
        cold: Some(Box::new(TypeDescCold {
            composed_object_layout: Some(layout),
            ..Default::default()
        })),
        id: TypeId(901),
    })
}

fn compile_all_and_run(vm: &VmContext, m: &Module, entry: &str, args: &[Value]) -> ExecOutcome {
    install(vm, m, default_config()).expect("install jit");
    for idx in 0..m.functions.len() {
        assert!(resolve_id(vm, idx), "function #{idx} ({}) compiles to JIT", m.functions[idx].name);
    }
    let f = &m.functions[m.func_index[entry]];
    call_fn(vm, m, f, args).expect("jit call succeeds")
}

#[test]
fn load_local_addr_same_block_const_mutation_matches_across_engines() {
    let bump = make_fn(
        "Ref.Bump",
        1,
        vec![IrType::I64, IrType::I64],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 1, val: 5 },
                Instruction::Add { dst: 0, a: 0, b: 1 },
            ],
            terminator: Terminator::Ret { reg: None },
        }],
    );
    let caller = make_fn(
        "Ref.Caller",
        0,
        vec![IrType::I64, IrType::Unknown, IrType::Void, IrType::I64, IrType::I64],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 0, val: 10 },
                Instruction::LoadLocalAddr { dst: 1, slot: 0 },
                call_insn(2, "Ref.Bump", &[1]),
                Instruction::ConstI64 { dst: 3, val: 1 },
                Instruction::Add { dst: 4, a: 0, b: 3 },
            ],
            terminator: Terminator::Ret { reg: Some(4) },
        }],
    );
    let m = make_module(vec![bump, caller], Vec::new());

    let vm_interp = VmContext::new();
    let interp_out = invoke_baseline(&vm_interp, &m, &m.functions[1], &[]).expect("interp runs");

    let vm_jit = VmContext::new();
    let jit_out = compile_all_and_run(&vm_jit, &m, "Ref.Caller", &[]);

    assert_eq!(expect_i64(interp_out), 16);
    assert_eq!(expect_i64(jit_out), 16);
}

#[test]
fn ref_writeback_persists_when_compiled_callee_throws() {
    let mut_throw = make_fn(
        "Ref.MutThenThrow",
        1,
        vec![IrType::I64, IrType::I64],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 0, val: 77 },
                Instruction::ConstI64 { dst: 1, val: 999 },
            ],
            terminator: Terminator::Throw { reg: 1 },
        }],
    );
    let caller = make_fn_with_exc(
        "Ref.CatchWriteback",
        0,
        vec![IrType::I64, IrType::Unknown, IrType::Void, IrType::Ref],
        vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![Instruction::ConstI64 { dst: 0, val: 3 }],
                terminator: Terminator::Br { label: "try_b".into() },
            },
            BasicBlock {
                label: "try_b".into(),
                instructions: vec![
                    Instruction::LoadLocalAddr { dst: 1, slot: 0 },
                    call_insn(2, "Ref.MutThenThrow", &[1]),
                ],
                terminator: Terminator::Br { label: "done".into() },
            },
            BasicBlock {
                label: "handler".into(),
                instructions: Vec::new(),
                terminator: Terminator::Br { label: "done".into() },
            },
            BasicBlock {
                label: "done".into(),
                instructions: Vec::new(),
                terminator: Terminator::Ret { reg: Some(0) },
            },
        ],
        vec![ExceptionEntry {
            try_start: "try_b".into(),
            try_end: "handler".into(),
            catch_label: "handler".into(),
            catch_type: None,
            catch_reg: 3,
        }],
    );
    let m = make_module(vec![mut_throw, caller], Vec::new());

    let vm_interp = VmContext::new();
    let interp_out = invoke_baseline(&vm_interp, &m, &m.functions[1], &[]).expect("interp runs");

    let vm_jit = VmContext::new();
    let jit_out = compile_all_and_run(&vm_jit, &m, "Ref.CatchWriteback", &[]);

    assert_eq!(expect_i64(interp_out), 77);
    assert_eq!(expect_i64(jit_out), 77);
}

#[test]
fn load_elem_addr_mutates_array_and_matches_null_and_oob_exceptions() {
    let add_to = make_fn(
        "Ref.AddTen",
        1,
        vec![IrType::I64, IrType::I64],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 1, val: 10 },
                Instruction::Add { dst: 0, a: 0, b: 1 },
            ],
            terminator: Terminator::Ret { reg: None },
        }],
    );
    let elem_caller = make_fn(
        "Ref.MutElem",
        2,
        vec![IrType::Ref, IrType::I64, IrType::Unknown, IrType::Void, IrType::I64],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::LoadElemAddr { dst: 2, arr: 0, idx: 1 },
                call_insn(3, "Ref.AddTen", &[2]),
                Instruction::ArrayGet { dst: 4, arr: 0, idx: 1 },
            ],
            terminator: Terminator::Ret { reg: Some(4) },
        }],
    );
    let m = make_module(vec![add_to, elem_caller], Vec::new());

    let make_arr = |vm: &VmContext| {
        ArrayObject::alloc_typed(
            vm.heap(),
            "long",
            vec![Value::I64(100), Value::I64(200), Value::I64(300)],
        )
    };

    let vm_i = VmContext::new();
    let arr_i = make_arr(&vm_i);
    let out_i = invoke_baseline(&vm_i, &m, &m.functions[1], &[arr_i, Value::I64(1)]).unwrap();

    let vm_j = VmContext::new();
    let arr_j = make_arr(&vm_j);
    let out_j = compile_all_and_run(&vm_j, &m, "Ref.MutElem", &[arr_j, Value::I64(1)]);
    assert_eq!(expect_i64(out_i), 210);
    assert_eq!(expect_i64(out_j), 210);

    // Null array throws in both engines.
    assert!(failed_or_threw(invoke_baseline(&vm_i, &m, &m.functions[1], &[Value::Null, Value::I64(0)])));
    assert!(failed_or_threw(call_fn(&vm_j, &m, &m.functions[1], &[Value::Null, Value::I64(0)])));

    // OOB index (-1 and 3) throws in both engines.
    for bad_idx in [-1_i64, 3_i64] {
        let a_i = make_arr(&vm_i);
        let a_j = make_arr(&vm_j);
        assert!(
            failed_or_threw(invoke_baseline(&vm_i, &m, &m.functions[1], &[a_i, Value::I64(bad_idx)])),
            "interp OOB for {bad_idx}"
        );
        assert!(
            failed_or_threw(call_fn(&vm_j, &m, &m.functions[1], &[a_j, Value::I64(bad_idx)])),
            "jit OOB for {bad_idx}"
        );
    }
}

#[test]
fn load_field_addr_mutates_object_field_and_matches_null_exception() {
    let td = box_i64_class();
    let mul3 = make_fn(
        "Ref.Mul3",
        1,
        vec![IrType::I64, IrType::I64],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 1, val: 3 },
                Instruction::Mul { dst: 0, a: 0, b: 1 },
            ],
            terminator: Terminator::Ret { reg: None },
        }],
    );
    let field_caller = make_fn(
        "Ref.MutField",
        1,
        vec![IrType::Ref, IrType::I64, IrType::Unknown, IrType::Void, IrType::I64],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 1, val: 14 },
                Instruction::FieldSet(Box::new(FieldSetInsn {
                    obj: 0,
                    field_name: "Val".into(),
                    val: 1,
                })),
                Instruction::LoadFieldAddr(Box::new(LoadFieldAddrInsn {
                    dst: 2,
                    obj: 0,
                    field_name: "Val".into(),
                })),
                call_insn(3, "Ref.Mul3", &[2]),
                Instruction::FieldGet(Box::new(FieldGetInsn {
                    dst: 4,
                    obj: 0,
                    field_name: "Val".into(),
                })),
            ],
            terminator: Terminator::Ret { reg: Some(4) },
        }],
    );
    let m = make_module(vec![mul3, field_caller], vec![Arc::clone(&td)]);

    let vm_i = VmContext::new();
    let obj_i = vm_i.heap().alloc_object(Arc::clone(&td), vec![Value::I64(0)], NativeData::None);
    let out_i = invoke_baseline(&vm_i, &m, &m.functions[1], &[obj_i]).unwrap();

    let vm_j = VmContext::new();
    let obj_j = vm_j.heap().alloc_object(Arc::clone(&td), vec![Value::I64(0)], NativeData::None);
    let out_j = compile_all_and_run(&vm_j, &m, "Ref.MutField", &[obj_j]);
    assert_eq!(expect_i64(out_i), 42);
    assert_eq!(expect_i64(out_j), 42);

    let null_only = make_fn(
        "Ref.NullFieldAddr",
        1,
        vec![IrType::Ref, IrType::Unknown],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![Instruction::LoadFieldAddr(Box::new(LoadFieldAddrInsn {
                dst: 1,
                obj: 0,
                field_name: "Val".into(),
            }))],
            terminator: Terminator::Ret { reg: None },
        }],
    );
    let m_null = make_module(vec![null_only], vec![td]);
    let ni = invoke_baseline(&vm_i, &m_null, &m_null.functions[0], &[Value::Null]);
    let vm_jn = VmContext::new();
    install(&vm_jn, &m_null, default_config()).unwrap();
    assert!(resolve_id(&vm_jn, 0));
    let nj = call_fn(&vm_jn, &m_null, &m_null.functions[0], &[Value::Null]);
    assert!(failed_or_threw(ni));
    assert!(failed_or_threw(nj));
}

#[test]
fn pin_ptr_and_unpin_ptr_match_across_engines() {
    let pin_fn = make_fn(
        "Pin.Roundtrip",
        1,
        vec![IrType::Ref, IrType::Unknown, IrType::I64],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::PinPtr { dst: 1, src: 0 },
                Instruction::UnpinPtr { pinned: 1 },
                Instruction::ConstI64 { dst: 2, val: 1 },
            ],
            terminator: Terminator::Ret { reg: Some(2) },
        }],
    );
    let m = make_module(vec![pin_fn], Vec::new());

    // 1. byte[] pins and unpins cleanly in both engines.
    let vm_i = VmContext::new();
    let bytes_i = ArrayObject::alloc_typed(
        vm_i.heap(),
        "byte",
        vec![Value::I64(10), Value::I64(20), Value::I64(30), Value::I64(40)],
    );
    let out_bi = invoke_baseline(&vm_i, &m, &m.functions[0], &[bytes_i]).unwrap();

    let vm_j = VmContext::new();
    let bytes_j = ArrayObject::alloc_typed(
        vm_j.heap(),
        "byte",
        vec![Value::I64(10), Value::I64(20), Value::I64(30), Value::I64(40)],
    );
    let out_bj = compile_all_and_run(&vm_j, &m, "Pin.Roundtrip", &[bytes_j]);
    assert_eq!(expect_i64(out_bi), 1);
    assert_eq!(expect_i64(out_bj), 1);

    // 2. string pins and unpins cleanly in both engines.
    let str_i = Value::Str(vm_i.heap().alloc_str("hello z42"));
    let str_j = Value::Str(vm_j.heap().alloc_str("hello z42"));
    let out_si = invoke_baseline(&vm_i, &m, &m.functions[0], &[str_i]).unwrap();
    let out_sj = call_fn(&vm_j, &m, &m.functions[0], &[str_j]).unwrap();
    assert_eq!(expect_i64(out_si), 1);
    assert_eq!(expect_i64(out_sj), 1);

    // 3. null, non-u8 array, and integer targets throw/fail in both engines.
    let bad_arr_i = ArrayObject::alloc_typed(vm_i.heap(), "long", vec![Value::I64(300)]);
    let bad_arr_j = ArrayObject::alloc_typed(vm_j.heap(), "long", vec![Value::I64(300)]);
    for (vi, vj) in [
        (Value::Null, Value::Null),
        (bad_arr_i, bad_arr_j),
        (Value::I64(5), Value::I64(5)),
    ] {
        assert!(failed_or_threw(invoke_baseline(&vm_i, &m, &m.functions[0], &[vi])));
        assert!(failed_or_threw(call_fn(&vm_j, &m, &m.functions[0], &[vj])));
    }
}

#[test]
fn write_only_ref_param_survives_warm_direct_call_ic() {
    // Regression for `ClassDescBuilder._classHeader`: a `ref` parameter slot (`%0`)
    // that is written directly as the `dst` of a non-trivial compiled call (`Ref.Produce`)
    // and never read again inside `Ref.FillOut` must still be treated as live-out so
    // `emit_direct_call_ic` stores `nf.ret` into `frame.regs[0]` on warm IC hits.
    let produce = make_fn(
        "Ref.Produce",
        1,
        vec![IrType::I64, IrType::I64, IrType::I64],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 1, val: 10 },
                Instruction::Mul { dst: 2, a: 0, b: 1 },
            ],
            terminator: Terminator::Ret { reg: Some(2) },
        }],
    );
    let fill_out = make_fn(
        "Ref.FillOut",
        2,
        vec![IrType::Ref, IrType::I64],
        vec![BasicBlock {
            label: "entry".into(),
            // Write `dst = 0` (`ref` parameter) via `Call` and never read `%0` in `FillOut`.
            instructions: vec![call_insn(0, "Ref.Produce", &[1])],
            terminator: Terminator::Ret { reg: None },
        }],
    );
    let loop_caller = make_fn(
        "Ref.WarmIcCaller",
        0,
        vec![
            IrType::I64,     // %0 sum
            IrType::I64,     // %1 i
            IrType::I64,     // %2 limit (5)
            IrType::Bool,    // %3 cond
            IrType::Ref,     // %4 outSlot (boxed I64/object-typed slot)
            IrType::Unknown, // %5 &outSlot
            IrType::Void,    // %6 call void
            IrType::I64,     // %7 one
        ],
        vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 0, val: 0 },
                    Instruction::ConstI64 { dst: 1, val: 1 },
                    Instruction::ConstI64 { dst: 2, val: 5 },
                    Instruction::ConstI64 { dst: 7, val: 1 },
                ],
                terminator: Terminator::Br { label: "hdr".into() },
            },
            BasicBlock {
                label: "hdr".into(),
                instructions: vec![Instruction::Le { dst: 3, a: 1, b: 2 }],
                terminator: Terminator::BrCond {
                    cond: 3,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            },
            BasicBlock {
                label: "body".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 4, val: 0 },
                    Instruction::LoadLocalAddr { dst: 5, slot: 4 },
                    call_insn(6, "Ref.FillOut", &[5, 1]),
                    Instruction::Add { dst: 0, a: 0, b: 4 },
                    Instruction::Add { dst: 1, a: 1, b: 7 },
                ],
                terminator: Terminator::Br { label: "hdr".into() },
            },
            BasicBlock {
                label: "exit".into(),
                instructions: Vec::new(),
                terminator: Terminator::Ret { reg: Some(0) },
            },
        ],
    );
    let m = make_module(vec![produce, fill_out, loop_caller], Vec::new());

    let vm_i = VmContext::new();
    let out_i = invoke_baseline(&vm_i, &m, &m.functions[2], &[]).unwrap();

    let vm_j = VmContext::new();
    install(&vm_j, &m, default_config()).unwrap();
    for id in 0..m.functions.len() {
        assert!(resolve_id(&vm_j, id));
    }
    let out_j = call_fn(&vm_j, &m, &m.functions[2], &[]).unwrap();

    // 10 + 20 + 30 + 40 + 50 = 150
    assert_eq!(expect_i64(out_i), 150);
    assert_eq!(expect_i64(out_j), 150);
}

