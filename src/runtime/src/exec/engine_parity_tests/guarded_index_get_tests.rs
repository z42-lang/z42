//! Cross-engine parity tests for shared `GuardedIndexGet` fast path in both
//! `z42-interp` and `z42-jit`.

use std::sync::Arc;

use super::test_support::{call_fn, default_config, install, invoke_baseline, resolve_id};
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Function, Module};
use crate::object::tokens::{alloc_type_id_block, TypeId};
use crate::object::{
    ArrayObject, FieldAccess, NativeData, ObjectLayout, TypeDesc, TypeDescCold, Value,
    STRUCT_LEAF_GCREF, STRUCT_LEAF_PRIM, TAG_I32, TAG_OBJECT,
};
use crate::vm::VmContext;
use crate::zpkg::ir::{
    BasicBlock, CallInsn, ExecMode, FieldGetInsn, Instruction, Terminator,
};
use crate::zpkg::IrType;

fn field_get(dst: u32, obj: u32, field: &str) -> Instruction {
    Instruction::FieldGet(Box::new(FieldGetInsn {
        dst,
        obj,
        field_name: field.into(),
    }))
}

fn make_get_item_func() -> Function {
    // Matches `List<T>.get_Item`: `if (idx < 0 || idx >= this._count) throw ...; return this._items[idx];`
    let blocks = vec![
        BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 3, val: 0 },
                Instruction::Lt { dst: 4, a: 1, b: 3 },
            ],
            terminator: Terminator::BrCond {
                cond: 4,
                true_label: "or_short".into(),
                false_label: "or_rhs".into(),
            },
        },
        BasicBlock {
            label: "or_rhs".into(),
            instructions: vec![
                field_get(5, 0, "_count"),
                Instruction::Ge { dst: 2, a: 1, b: 5 },
            ],
            terminator: Terminator::Br {
                label: "or_end".into(),
            },
        },
        BasicBlock {
            label: "or_short".into(),
            instructions: vec![Instruction::ConstBool { dst: 2, val: true }],
            terminator: Terminator::Br {
                label: "or_end".into(),
            },
        },
        BasicBlock {
            label: "or_end".into(),
            instructions: vec![],
            terminator: Terminator::BrCond {
                cond: 2,
                true_label: "throw_oob".into(),
                false_label: "load_elem".into(),
            },
        },
        BasicBlock {
            label: "throw_oob".into(),
            instructions: vec![Instruction::ConstStr { dst: 6, idx: 0 }],
            terminator: Terminator::Throw { reg: 6 },
        },
        BasicBlock {
            label: "load_elem".into(),
            instructions: vec![
                field_get(8, 0, "_items"),
                Instruction::ArrayGet {
                    dst: 9,
                    arr: 8,
                    idx: 1,
                },
            ],
            terminator: Terminator::Ret { reg: Some(9) },
        },
    ];
    let block_index = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_ref().to_owned(), i))
        .collect();
    Function::new(crate::zpkg::ir::Function {
        name: "Buf.GetItem".into(),
        param_count: 2,
        ret_type: "T".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks,
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 9,
        cold: None,
        reg_types: Box::new([
            IrType::Ref,
            IrType::I32,
            IrType::Bool,
            IrType::I32,
            IrType::Bool,
            IrType::I32,
            IrType::Str,
            IrType::Unknown,
            IrType::Ref,
            IrType::Unknown,
        ]),
        block_index,
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn make_driver_func() -> Function {
    // Calls `Buf.GetItem(buf, idx)` -> `Unknown` -> `Convert(I32)` -> `Ret`
    let blocks = vec![BasicBlock {
        label: "entry".into(),
        instructions: vec![
            Instruction::Call(Box::new(CallInsn {
                dst: 2,
                func: "Buf.GetItem".into(),
                args: Box::new([0, 1]),
                method_type_args: Box::default(),
            })),
            Instruction::Convert {
                dst: 3,
                src: 2,
                to_tag: TAG_I32,
            },
        ],
        terminator: Terminator::Ret { reg: Some(3) },
    }];
    let block_index = [("entry".to_string(), 0)].into_iter().collect();
    Function::new(crate::zpkg::ir::Function {
        name: "Driver".into(),
        param_count: 2,
        ret_type: "int".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks,
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 3,
        cold: None,
        reg_types: Box::new([IrType::Ref, IrType::I32, IrType::Unknown, IrType::I32]),
        block_index,
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn make_module() -> Module {
    let functions = vec![make_get_item_func(), make_driver_func()];
    let func_index = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "guarded_index_get_parity".into(),
            string_pool: vec!["out_of_range".to_string()],
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    )
}

fn buf_type_desc(name: &str) -> Arc<TypeDesc> {
    let fields: [(&str, bool); 2] = [("_count", false), ("_items", true)];
    let offs: Vec<u32> = vec![0, 8];
    let access: Vec<FieldAccess> = fields
        .iter()
        .zip(&offs)
        .map(|((_, is_ref), &o)| {
            if *is_ref {
                FieldAccess::ref_word(o, TAG_OBJECT)
            } else {
                FieldAccess::prim(o, 4, TAG_I32)
            }
        })
        .collect();
    let layout = Arc::new(ObjectLayout {
        size: 16,
        field_offsets: offs.into(),
        field_sizes: vec![4, 8].into(),
        field_kinds: vec![STRUCT_LEAF_PRIM, STRUCT_LEAF_GCREF].into(),
        ref_cells: Box::new([8]),
        union_refs: Box::new([]),
        tparam_cells: Box::new([]),
        field_access: access.into(),
    });
    let mut field_index = crate::zpkg::NameIndex::new();
    for (i, (fname, _)) in fields.iter().enumerate() {
        field_index.insert(fname.to_string(), i);
    }
    Arc::new(TypeDesc {
        id: TypeId(alloc_type_id_block(1)),
        name: name.into(),
        class_flags: 0,
        visibility: 0,
        base_name: None,
        fields: Vec::new(),
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: Some(Box::new(TypeDescCold {
            composed_object_layout: Some(layout),
            ..Default::default()
        })),
    })
}

fn run_sequence(use_jit: bool) -> (Vec<i64>, bool, bool, bool) {
    let module = make_module();
    let vm = VmContext::new();
    crate::metadata::resolve::resolve_module(&module, &vm.resolve_services());

    if use_jit {
        install(&vm, &module, default_config()).expect("install jit");
        assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1));
    }

    let td = buf_type_desc("Buf");
    let arr = ArrayObject::alloc_typed(
        vm.heap(),
        "int",
        vec![Value::I64(11), Value::I64(22), Value::I64(33), Value::I64(44)],
    );
    let buf = vm
        .heap()
        .alloc_object(td, vec![Value::I64(3), arr], NativeData::None);

    let invoke = |idx: i64| {
        if use_jit {
            call_fn(&vm, &module, &module.functions[1], &[buf, Value::I64(idx)])
        } else {
            invoke_baseline(&vm, &module, &module.functions[1], &[buf, Value::I64(idx)])
        }
    };

    let mut vals = Vec::new();
    for i in [0, 1, 2, 0, 2] {
        match invoke(i).unwrap() {
            ExecOutcome::Returned(Some(Value::I64(n))) => vals.push(n),
            other => panic!("expected I64, got {other:?}"),
        }
    }

    // Negative index must throw via slow path.
    let threw_neg = matches!(invoke(-1), Ok(ExecOutcome::Thrown(_)));
    // Index == count (< array.len) must still throw via slow path!
    let threw_at_count = matches!(invoke(3), Ok(ExecOutcome::Thrown(_)));
    // Negative `_count` must also throw (never wrap around unsigned compare).
    let Value::Object(obj_ref) = buf else {
        panic!("expected object");
    };
    obj_ref.borrow().set_field_value(0, &Value::I64(-1));
    let threw_neg_count = matches!(invoke(0), Ok(ExecOutcome::Thrown(_)));

    (vals, threw_neg, threw_at_count, threw_neg_count)
}

#[test]
fn guarded_index_get_parity_across_hits_bounds_and_negative_count() {
    let interp = run_sequence(false);
    let jit = run_sequence(true);
    assert_eq!(interp, (vec![11, 22, 33, 11, 33], true, true, true));
    assert_eq!(jit, interp);
}

#[test]
fn guarded_index_get_jit_inline_ic_skips_call_helper_in_steady_state() {
    let module = make_module();
    let vm = VmContext::new();
    crate::metadata::resolve::resolve_module(&module, &vm.resolve_services());
    install(&vm, &module, default_config()).expect("install jit");
    assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1));

    let td1 = buf_type_desc("BufA");
    let arr1 = ArrayObject::alloc_typed(
        vm.heap(),
        "int",
        vec![Value::I64(5), Value::I64(15), Value::I64(25), Value::I64(35)],
    );
    let buf1 = vm
        .heap()
        .alloc_object(td1, vec![Value::I64(4), arr1], NativeData::None);

    // Warm FieldIcs (call 0) and publish inline IC (call 1).
    for i in 0..2 {
        assert!(matches!(
            call_fn(&vm, &module, &module.functions[1], &[buf1, Value::I64(i)]).unwrap(),
            ExecOutcome::Returned(Some(Value::I64(_)))
        ));
    }

    // Subsequent in-bounds reads execute completely inline with zero `jit_call_append` hits.
    let hits_before = z42_jit::test_hooks::call_helper_hits();
    for (i, expected) in [(0, 5), (1, 15), (2, 25), (3, 35)] {
        assert!(matches!(
            call_fn(&vm, &module, &module.functions[1], &[buf1, Value::I64(i)]).unwrap(),
            ExecOutcome::Returned(Some(Value::I64(v))) if v == expected
        ));
    }
    assert_eq!(
        z42_jit::test_hooks::call_helper_hits(),
        hits_before,
        "steady-state monomorphic GuardedIndexGet must execute inline without call helper"
    );

    // Polymorphic second receiver type falls back cleanly and returns the right element.
    let td2 = buf_type_desc("BufB");
    let arr2 = ArrayObject::alloc_typed(vm.heap(), "int", vec![Value::I64(77), Value::I64(88)]);
    let buf2 = vm
        .heap()
        .alloc_object(td2, vec![Value::I64(2), arr2], NativeData::None);
    assert!(matches!(
        call_fn(&vm, &module, &module.functions[1], &[buf2, Value::I64(1)]).unwrap(),
        ExecOutcome::Returned(Some(Value::I64(88)))
    ));
}

#[test]
fn guarded_index_get_typed_dst_fast_path_and_mode_mismatch_fallback() {
    // Build a caller whose `dst` register has concrete `IrType::F64` (single-mode dispatch)
    // and another whose `dst` has concrete `IrType::Ref` (ref-mode dispatch).
    let make_typed_driver = |name: &str, ret_type: &str, dst_ty: IrType| {
        let blocks = vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![Instruction::Call(Box::new(CallInsn {
                dst: 2,
                func: "Buf.GetItem".into(),
                args: Box::new([0, 1]),
                method_type_args: Box::default(),
            }))],
            terminator: Terminator::Ret { reg: Some(2) },
        }];
        let block_index = [("entry".to_string(), 0)].into_iter().collect();
        Function::new(crate::zpkg::ir::Function {
            name: name.into(),
            param_count: 2,
            ret_type: ret_type.to_string(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg: 2,
            cold: None,
            reg_types: Box::new([IrType::Ref, IrType::I32, dst_ty]),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        })
    };

    let functions = vec![
        make_get_item_func(),
        make_typed_driver("DriverF64", "double", IrType::F64),
        make_typed_driver("DriverRef", "string", IrType::Ref),
    ];
    let func_index = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
    let module = Module::new(
        crate::zpkg::image::ModuleData {
            name: "guarded_index_get_typed".into(),
            string_pool: vec!["out_of_range".to_string()],
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    );
    let vm = VmContext::new();
    crate::metadata::resolve::resolve_module(&module, &vm.resolve_services());
    install(&vm, &module, default_config()).expect("install jit");
    assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1) && resolve_id(&vm, 2));

    let td_f64 = buf_type_desc("BufF64");
    let arr_f64 = ArrayObject::alloc_typed(
        vm.heap(),
        "double",
        vec![Value::F64(1.5), Value::F64(2.5), Value::F64(3.5)],
    );
    let buf_f64 = vm
        .heap()
        .alloc_object(td_f64.clone(), vec![Value::I64(3), arr_f64], NativeData::None);

    // Warm F64 driver and assert steady-state inline IC executes with zero helper hits.
    for i in 0..2 {
        assert!(matches!(
            call_fn(&vm, &module, &module.functions[1], &[buf_f64, Value::I64(i)]).unwrap(),
            ExecOutcome::Returned(Some(Value::F64(_)))
        ));
    }
    let hits_before = z42_jit::test_hooks::call_helper_hits();
    for (i, exp) in [(0, 1.5), (1, 2.5), (2, 3.5)] {
        assert!(matches!(
            call_fn(&vm, &module, &module.functions[1], &[buf_f64, Value::I64(i)]).unwrap(),
            ExecOutcome::Returned(Some(Value::F64(v))) if v == exp
        ));
    }
    assert_eq!(
        z42_jit::test_hooks::call_helper_hits(),
        hits_before,
        "typed F64 GuardedIndexGet must execute inline without call helper"
    );

    // Mode mismatch (int[] backing passed to F64-typed IC) must fall back cleanly to slow path.
    let arr_i32 = ArrayObject::alloc_typed(vm.heap(), "int", vec![Value::I64(99)]);
    let buf_mismatch = vm
        .heap()
        .alloc_object(td_f64, vec![Value::I64(1), arr_i32], NativeData::None);
    assert!(matches!(
        call_fn(&vm, &module, &module.functions[1], &[buf_mismatch, Value::I64(0)]).unwrap(),
        ExecOutcome::Returned(Some(Value::I64(99)))
    ));

    // Typed Ref driver on string[] (including Null element) executes inline with zero helper hits.
    let td_ref = buf_type_desc("BufRef");
    let s0 = Value::Str(vm.heap().alloc_str("alpha"));
    let arr_ref = ArrayObject::alloc_typed(vm.heap(), "string", vec![s0, Value::Null]);
    let buf_ref = vm
        .heap()
        .alloc_object(td_ref, vec![Value::I64(2), arr_ref], NativeData::None);
    for i in 0..2 {
        assert!(call_fn(&vm, &module, &module.functions[2], &[buf_ref, Value::I64(i)]).is_ok());
    }
    let hits_ref = z42_jit::test_hooks::call_helper_hits();
    assert!(matches!(
        call_fn(&vm, &module, &module.functions[2], &[buf_ref, Value::I64(0)]).unwrap(),
        ExecOutcome::Returned(Some(Value::Str(s))) if s.as_str() == "alpha"
    ));
    assert!(matches!(
        call_fn(&vm, &module, &module.functions[2], &[buf_ref, Value::I64(1)]).unwrap(),
        ExecOutcome::Returned(Some(Value::Null))
    ));
    assert_eq!(
        z42_jit::test_hooks::call_helper_hits(),
        hits_ref,
        "typed Ref GuardedIndexGet must execute inline without call helper"
    );
}

#[test]
fn guarded_index_get_fused_convert_f64_char_and_narrowing_slow_path_parity() {
    use crate::object::{TAG_CHAR, TAG_F64};

    let make_convert_driver = |name: &str, ret_type: &str, to_tag: u8, dst_ty: IrType| {
        let blocks = vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::Call(Box::new(CallInsn {
                    dst: 2,
                    func: "Buf.GetItem".into(),
                    args: Box::new([0, 1]),
                    method_type_args: Box::default(),
                })),
                Instruction::Convert {
                    dst: 3,
                    src: 2,
                    to_tag,
                },
            ],
            terminator: Terminator::Ret { reg: Some(3) },
        }];
        let block_index = [("entry".to_string(), 0)].into_iter().collect();
        Function::new(crate::zpkg::ir::Function {
            name: name.into(),
            param_count: 2,
            ret_type: ret_type.to_string(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg: 3,
            cold: None,
            reg_types: Box::new([IrType::Ref, IrType::I32, IrType::Unknown, dst_ty]),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        })
    };

    let run = |use_jit: bool| {
        let functions = vec![
            make_get_item_func(),
            make_convert_driver("ConvF64", "double", TAG_F64, IrType::F64),
            make_convert_driver("ConvChar", "char", TAG_CHAR, IrType::Char),
            make_convert_driver("ConvI32", "int", TAG_I32, IrType::I32),
        ];
        let func_index = functions
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i))
            .collect();
        let module = Module::new(
            crate::zpkg::image::ModuleData {
                name: "guarded_index_get_fused_convert".into(),
                string_pool: vec!["out_of_range".to_string()],
                classes: Vec::new(),
                func_index,
            },
            functions,
            rustc_hash::FxHashMap::default(),
        );
        let vm = VmContext::new();
        crate::metadata::resolve::resolve_module(&module, &vm.resolve_services());
        if use_jit {
            install(&vm, &module, default_config()).expect("install jit");
            assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1) && resolve_id(&vm, 2) && resolve_id(&vm, 3));
        }
        let invoke = |fn_idx: usize, buf: Value, idx: i64| {
            if use_jit {
                call_fn(&vm, &module, &module.functions[fn_idx], &[buf, Value::I64(idx)])
            } else {
                invoke_baseline(&vm, &module, &module.functions[fn_idx], &[buf, Value::I64(idx)])
            }
        };

        // Fused Call + Convert(F64)
        let td_f = buf_type_desc("BufConvF64");
        let arr_f = ArrayObject::alloc_typed(
            vm.heap(),
            "double",
            vec![Value::F64(1.25), Value::F64(2.5), Value::F64(-3.75)],
        );
        let buf_f = vm
            .heap()
            .alloc_object(td_f, vec![Value::I64(3), arr_f], NativeData::None);
        for i in 0..2 {
            assert!(invoke(1, buf_f, i).is_ok());
        }
        let hits_f = z42_jit::test_hooks::call_helper_hits();
        let mut f_vals = Vec::new();
        for i in 0..3 {
            match invoke(1, buf_f, i).unwrap() {
                ExecOutcome::Returned(Some(Value::F64(v))) => f_vals.push(v),
                other => panic!("expected F64, got {other:?}"),
            }
        }
        if use_jit {
            assert_eq!(
                z42_jit::test_hooks::call_helper_hits(),
                hits_f,
                "fused Call+Convert(F64) must execute inline without call helper"
            );
        }

        // Fused Call + Convert(Char)
        let td_c = buf_type_desc("BufConvChar");
        let arr_c = ArrayObject::alloc_typed(
            vm.heap(),
            "char",
            vec![Value::Char('z'), Value::Char('4'), Value::Char('2')],
        );
        let buf_c = vm
            .heap()
            .alloc_object(td_c, vec![Value::I64(3), arr_c], NativeData::None);
        for i in 0..2 {
            assert!(invoke(2, buf_c, i).is_ok());
        }
        let hits_c = z42_jit::test_hooks::call_helper_hits();
        let mut c_vals = Vec::new();
        for i in 0..3 {
            match invoke(2, buf_c, i).unwrap() {
                ExecOutcome::Returned(Some(Value::Char(c))) => c_vals.push(c),
                other => panic!("expected Char, got {other:?}"),
            }
        }
        if use_jit {
            assert_eq!(
                z42_jit::test_hooks::call_helper_hits(),
                hits_c,
                "fused Call+Convert(Char) must execute inline without call helper"
            );
        }

        // Fused Call + Convert(I32) on an i64[] backing array must fall back to slow path
        // and narrow 64-bit values to signed 32-bit (`0x1_0000_0007i64 as i32 == 7`).
        let td_i = buf_type_desc("BufConvI64ToI32");
        let arr_i64 = ArrayObject::alloc_typed(
            vm.heap(),
            "long",
            vec![Value::I64(0x1_0000_0007i64), Value::I64(0x1_FFFF_FFFEi64)],
        );
        let buf_i = vm
            .heap()
            .alloc_object(td_i, vec![Value::I64(2), arr_i64], NativeData::None);
        let mut narrowed = Vec::new();
        for i in [0, 1, 0, 1] {
            match invoke(3, buf_i, i).unwrap() {
                ExecOutcome::Returned(Some(Value::I64(n))) => narrowed.push(n),
                other => panic!("expected narrowed I64, got {other:?}"),
            }
        }
        (f_vals, c_vals, narrowed)
    };

    let interp = run(false);
    let jit = run(true);
    assert_eq!(interp, (vec![1.25, 2.5, -3.75], vec!['z', '4', '2'], vec![7, -2, 7, -2]));
    assert_eq!(jit, interp);
}

#[test]
fn guarded_index_get_fused_add_and_convert_add_parity() {
    let make_add_driver = |name: &str, with_convert: bool| {
        let mut insns = vec![Instruction::Call(Box::new(CallInsn {
            dst: 3,
            func: "Buf.GetItem".into(),
            args: Box::new([0, 1]),
            method_type_args: Box::default(),
        }))];
        let (add_rhs, max_reg, reg_types) = if with_convert {
            insns.push(Instruction::Convert {
                dst: 4,
                src: 3,
                to_tag: TAG_I32,
            });
            (
                4,
                4,
                Box::new([IrType::Ref, IrType::I32, IrType::I32, IrType::Unknown, IrType::I32])
                    as Box<[IrType]>,
            )
        } else {
            (
                3,
                3,
                Box::new([IrType::Ref, IrType::I32, IrType::I32, IrType::Unknown]) as Box<[IrType]>,
            )
        };
        insns.push(Instruction::Add {
            dst: 2,
            a: 2,
            b: add_rhs,
        });
        let blocks = vec![BasicBlock {
            label: "entry".into(),
            instructions: insns,
            terminator: Terminator::Ret { reg: Some(2) },
        }];
        let block_index = [("entry".to_string(), 0)].into_iter().collect();
        Function::new(crate::zpkg::ir::Function {
            name: name.into(),
            param_count: 3,
            ret_type: "int".to_string(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg,
            cold: None,
            reg_types,
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        })
    };

    let run = |use_jit: bool| {
        let functions = vec![
            make_get_item_func(),
            make_add_driver("DirectAdd", false),
            make_add_driver("ConvertAdd", true),
        ];
        let func_index = functions
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i))
            .collect();
        let module = Module::new(
            crate::zpkg::image::ModuleData {
                name: "guarded_index_get_fused_add".into(),
                string_pool: vec!["out_of_range".to_string()],
                classes: Vec::new(),
                func_index,
            },
            functions,
            rustc_hash::FxHashMap::default(),
        );
        let vm = VmContext::new();
        crate::metadata::resolve::resolve_module(&module, &vm.resolve_services());
        if use_jit {
            install(&vm, &module, default_config()).expect("install jit");
            assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1) && resolve_id(&vm, 2));
        }
        let invoke = |fn_idx: usize, buf: Value, idx: i64, acc: i64| {
            let args = [buf, Value::I64(idx), Value::I64(acc)];
            if use_jit {
                call_fn(&vm, &module, &module.functions[fn_idx], &args)
            } else {
                invoke_baseline(&vm, &module, &module.functions[fn_idx], &args)
            }
        };

        let td = buf_type_desc("BufFusedAdd");
        let arr = ArrayObject::alloc_typed(
            vm.heap(),
            "int",
            vec![Value::I64(10), Value::I64(-4), Value::I64(25)],
        );
        let buf = vm
            .heap()
            .alloc_object(td, vec![Value::I64(3), arr], NativeData::None);

        let mut direct_sum = 100i64;
        let mut conv_sum = 100i64;
        for _ in 0..4 {
            for i in 0..3 {
                match invoke(1, buf, i, direct_sum).unwrap() {
                    ExecOutcome::Returned(Some(Value::I64(n))) => direct_sum = n,
                    other => panic!("expected I64, got {other:?}"),
                }
                match invoke(2, buf, i, conv_sum).unwrap() {
                    ExecOutcome::Returned(Some(Value::I64(n))) => conv_sum = n,
                    other => panic!("expected I64, got {other:?}"),
                }
            }
        }
        // Out-of-bounds must still throw instead of executing the fused Add.
        let oob_direct = matches!(invoke(1, buf, 3, direct_sum).unwrap(), ExecOutcome::Thrown(_));
        let oob_conv = matches!(invoke(2, buf, -1, conv_sum).unwrap(), ExecOutcome::Thrown(_));

        // Slow-path narrowing Convert(I32) + Add on an i64[] backing array.
        let td_i64 = buf_type_desc("BufFusedAddI64");
        let arr_i64 = ArrayObject::alloc_typed(
            vm.heap(),
            "long",
            vec![Value::I64(0x1_0000_0007i64), Value::I64(0x1_FFFF_FFFEi64)],
        );
        let buf_i64 = vm
            .heap()
            .alloc_object(td_i64, vec![Value::I64(2), arr_i64], NativeData::None);
        let mut narrowed_sum = 10i64;
        for i in [0, 1, 0, 1] {
            match invoke(2, buf_i64, i, narrowed_sum).unwrap() {
                ExecOutcome::Returned(Some(Value::I64(n))) => narrowed_sum = n,
                other => panic!("expected narrowed I64 sum, got {other:?}"),
            }
        }
        (direct_sum, conv_sum, oob_direct, oob_conv, narrowed_sum)
    };

    let interp = run(false);
    let jit = run(true);
    assert_eq!(interp, (224, 224, true, true, 20));
    assert_eq!(jit, interp);
}

#[test]
fn guarded_index_get_pure_loop_preheader_hoist_and_fallbacks() {
    use crate::zpkg::ir::FieldSetInsn;

    // Pure rotated loop: `sum = 0; for (i = 0; i < n; i++) sum += (int)buf.GetItem(i);`
    // Exercises both Call scalar promotion (`i`, `n`, `sum`, `cv`) and `b0_loops` preheader hoisting.
    let make_pure_loop = || {
        let blocks = vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 2, val: 0 }, // sum
                    Instruction::ConstI64 { dst: 3, val: 0 }, // i
                    Instruction::ConstI64 { dst: 4, val: 1 }, // step
                    Instruction::Lt { dst: 5, a: 3, b: 1 },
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
                    Instruction::Call(Box::new(CallInsn {
                        dst: 6,
                        func: "Buf.GetItem".into(),
                        args: Box::new([0, 3]),
                        method_type_args: Box::new([]),
                    })),
                    Instruction::Convert {
                        dst: 7,
                        src: 6,
                        to_tag: 0x04, // I32
                    },
                    Instruction::Add { dst: 2, a: 2, b: 7 },
                    Instruction::Add { dst: 3, a: 3, b: 4 },
                    Instruction::Lt { dst: 5, a: 3, b: 1 },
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
                terminator: Terminator::Ret { reg: Some(2) },
            },
        ];
        let block_index = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.as_ref().to_owned(), i))
            .collect();
        Function::new(crate::zpkg::ir::Function {
            name: "PureSumLoop".into(),
            param_count: 2,
            ret_type: "i32".to_string(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Jit,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg: 7,
            cold: None,
            reg_types: vec![
                IrType::Ref,
                IrType::I32,
                IrType::I32,
                IrType::I32,
                IrType::I32,
                IrType::Bool,
                IrType::Unknown,
                IrType::I32,
            ]
            .into(),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        })
    };

    // Mutating loop: reads `buf.GetItem(i)` and then sets `buf._count = 1`, so iter `i = 1`
    // must observe the updated `_count` and throw OOB (must NOT hoist stale `eff_len`).
    let make_mutating_loop = || {
        let blocks = vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 2, val: 0 }, // sum
                    Instruction::ConstI64 { dst: 3, val: 0 }, // i
                    Instruction::ConstI64 { dst: 4, val: 1 }, // step / new _count = 1
                    Instruction::Lt { dst: 5, a: 3, b: 1 },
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
                    Instruction::Call(Box::new(CallInsn {
                        dst: 6,
                        func: "Buf.GetItem".into(),
                        args: Box::new([0, 3]),
                        method_type_args: Box::new([]),
                    })),
                    Instruction::Convert {
                        dst: 7,
                        src: 6,
                        to_tag: 0x04,
                    },
                    Instruction::Add { dst: 2, a: 2, b: 7 },
                    Instruction::FieldSet(Box::new(FieldSetInsn {
                        obj: 0,
                        field_name: "_count".into(),
                        val: 4,
                    })),
                    Instruction::Add { dst: 3, a: 3, b: 4 },
                    Instruction::Lt { dst: 5, a: 3, b: 1 },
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
                terminator: Terminator::Ret { reg: Some(2) },
            },
        ];
        let block_index = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.as_ref().to_owned(), i))
            .collect();
        Function::new(crate::zpkg::ir::Function {
            name: "MutatingSumLoop".into(),
            param_count: 2,
            ret_type: "i32".to_string(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Jit,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg: 7,
            cold: None,
            reg_types: vec![
                IrType::Ref,
                IrType::I32,
                IrType::I32,
                IrType::I32,
                IrType::I32,
                IrType::Bool,
                IrType::Unknown,
                IrType::I32,
            ]
            .into(),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        })
    };

    let run_engine = |use_jit: bool| {
        let functions = vec![make_get_item_func(), make_pure_loop(), make_mutating_loop()];
        let func_index = functions
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i))
            .collect();
        let module = Module::new(
            crate::zpkg::image::ModuleData {
                name: "Test.GuardedIndexGetHoist".into(),
                string_pool: vec!["index out of range".to_string()],
                classes: Vec::new(),
                func_index,
            },
            functions,
            rustc_hash::FxHashMap::default(),
        );
        let vm = VmContext::new();
        crate::metadata::resolve::resolve_module(&module, &vm.resolve_services());
        if use_jit {
            install(&vm, &module, default_config()).expect("install jit");
            assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1) && resolve_id(&vm, 2));
        }
        let invoke = |fn_idx: usize, buf: Value, n: i64| {
            if use_jit {
                call_fn(&vm, &module, &module.functions[fn_idx], &[buf, Value::I64(n)])
            } else {
                invoke_baseline(&vm, &module, &module.functions[fn_idx], &[buf, Value::I64(n)])
            }
        };

        let td = buf_type_desc("BufHoistI32");
        let arr = ArrayObject::alloc_typed(
            vm.heap(),
            "int",
            vec![Value::I64(10), Value::I64(20), Value::I64(30), Value::I64(40)],
        );
        let buf = vm
            .heap()
            .alloc_object(td.clone(), vec![Value::I64(4), arr], NativeData::None);

        // Cold call warms IC; warm call executes entire loop with 0 helper hits.
        assert!(matches!(invoke(1, buf, 4).unwrap(), ExecOutcome::Returned(Some(Value::I64(100)))));
        let hits_before = z42_jit::test_hooks::call_helper_hits();
        let warm = invoke(1, buf, 4).unwrap();
        assert!(matches!(warm, ExecOutcome::Returned(Some(Value::I64(100)))));
        if use_jit {
            assert_eq!(
                z42_jit::test_hooks::call_helper_hits(),
                hits_before,
                "hoisted pure GuardedIndexGet loop must execute with zero helper hits once warm"
            );
        }

        // OOB on hoisted loop throws cleanly via slow path.
        let oob_thrown = matches!(invoke(1, buf, 5).unwrap(), ExecOutcome::Thrown(_));
        assert!(oob_thrown, "OOB in hoisted loop must throw");

        // Mode mismatch (i64[] backing on I32 hoisted site) falls back cleanly and narrows.
        let arr64 = ArrayObject::alloc_typed(
            vm.heap(),
            "long",
            vec![Value::I64(0x1_0000_0003i64), Value::I64(0x1_0000_0004i64)],
        );
        let buf64 = vm
            .heap()
            .alloc_object(td.clone(), vec![Value::I64(2), arr64], NativeData::None);
        let mismatch = invoke(1, buf64, 2).unwrap();
        assert!(matches!(mismatch, ExecOutcome::Returned(Some(Value::I64(7)))));

        // Epoch bump invalidates hoisted barrier check and falls back to helper.
        if use_jit {
            let cctors = &vm.core().runtime().cctors;
            cctors.register("Other.Type", "Other.Type..cctor");
            let hits_epoch = z42_jit::test_hooks::call_helper_hits();
            assert!(matches!(invoke(1, buf, 4).unwrap(), ExecOutcome::Returned(Some(Value::I64(100)))));
            assert!(
                z42_jit::test_hooks::call_helper_hits() > hits_epoch,
                "epoch bump must leave hoisted fast path"
            );
            cctors.finish("Other.Type", None);
        }

        // Mutating loop shrinks `_count` from 3 -> 1 on iter 0; iter 1 MUST throw OOB.
        let arr_m = ArrayObject::alloc_typed(
            vm.heap(),
            "int",
            vec![Value::I64(5), Value::I64(6), Value::I64(7)],
        );
        let buf_m = vm
            .heap()
            .alloc_object(td, vec![Value::I64(3), arr_m], NativeData::None);
        // Warm with n=1 (no OOB), reset `_count = 3`, then run with n=2.
        assert!(matches!(invoke(2, buf_m, 1).unwrap(), ExecOutcome::Returned(Some(Value::I64(5)))));
        let Value::Object(r) = buf_m else { unreachable!() };
        r.borrow().set_field_value(0, &Value::I64(3));
        let mut_thrown = matches!(invoke(2, buf_m, 2).unwrap(), ExecOutcome::Thrown(_));
        assert!(mut_thrown, "loop with FieldSet must observe updated _count and throw OOB");
        (oob_thrown, mut_thrown)
    };

    assert_eq!(run_engine(false), (true, true));
    assert_eq!(run_engine(true), (true, true));
}



