//! Cross-engine parity tests for shared `GuardedAppend` fast path in both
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
    ArrayNewInsn, BasicBlock, CallInsn, ExecMode, FieldGetInsn, FieldSetInsn, Instruction,
    Terminator,
};
use crate::zpkg::IrType;

fn field_get(dst: u32, obj: u32, field: &str) -> Instruction {
    Instruction::FieldGet(Box::new(FieldGetInsn {
        dst,
        obj,
        field_name: field.into(),
    }))
}

fn field_set(obj: u32, field: &str, val: u32) -> Instruction {
    Instruction::FieldSet(Box::new(FieldSetInsn {
        obj,
        field_name: field.into(),
        val,
    }))
}

fn make_push_func() -> Function {
    let blocks = vec![
        BasicBlock {
            label: "entry".into(),
            instructions: vec![
                field_get(2, 0, "used"),
                field_get(3, 0, "limit"),
                Instruction::Eq { dst: 4, a: 2, b: 3 },
            ],
            terminator: Terminator::BrCond {
                cond: 4,
                true_label: "grow".into(),
                false_label: "append".into(),
            },
        },
        BasicBlock {
            label: "grow".into(),
            instructions: vec![
                field_get(8, 0, "hits"),
                Instruction::ConstI64 { dst: 9, val: 1 },
                Instruction::Add {
                    dst: 10,
                    a: 8,
                    b: 9,
                },
                field_set(0, "hits", 10),
            ],
            terminator: Terminator::Br {
                label: "append".into(),
            },
        },
        BasicBlock {
            label: "append".into(),
            instructions: vec![
                field_get(5, 0, "data"),
                Instruction::ArraySet {
                    arr: 5,
                    idx: 2,
                    val: 1,
                },
                Instruction::ConstI64 { dst: 6, val: 1 },
                Instruction::Add { dst: 7, a: 2, b: 6 },
                field_set(0, "used", 7),
            ],
            terminator: Terminator::Ret { reg: None },
        },
    ];
    let block_index = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_ref().to_owned(), i))
        .collect();
    Function::new(crate::zpkg::ir::Function {
        name: "Buf.Push".into(),
        param_count: 2,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks,
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 10,
        cold: None,
        reg_types: Box::new([
            IrType::Ref,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::Bool,
            IrType::Ref,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::I32,
        ]),
        block_index,
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn make_driver_func() -> Function {
    let blocks = vec![BasicBlock {
        label: "entry".into(),
        instructions: vec![Instruction::Call(Box::new(CallInsn {
            dst: 2,
            func: "Buf.Push".into(),
            args: Box::new([0, 1]),
            method_type_args: Box::default(),
        }))],
        terminator: Terminator::Ret { reg: None },
    }];
    let block_index = [("entry".to_string(), 0)].into_iter().collect();
    Function::new(crate::zpkg::ir::Function {
        name: "Driver".into(),
        param_count: 2,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks,
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 2,
        cold: None,
        reg_types: Box::new([IrType::Ref, IrType::I32, IrType::Unknown]),
        block_index,
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn make_module() -> Module {
    let functions = vec![make_push_func(), make_driver_func()];
    let func_index = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "guarded_append_parity".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    )
}

fn buf_type_desc() -> Arc<TypeDesc> {
    let fields: [(&str, bool); 4] = [
        ("used", false),
        ("limit", false),
        ("hits", false),
        ("data", true),
    ];
    let offs: Vec<u32> = (0..4u32).map(|i| i * 8).collect();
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
        size: 32,
        field_offsets: offs.clone().into(),
        field_sizes: fields
            .iter()
            .map(|(_, is_ref)| if *is_ref { 8 } else { 4 })
            .collect(),
        field_kinds: fields
            .iter()
            .map(|(_, is_ref)| {
                if *is_ref {
                    STRUCT_LEAF_GCREF
                } else {
                    STRUCT_LEAF_PRIM
                }
            })
            .collect(),
        ref_cells: Box::new([24]),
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
        name: "Buf".into(),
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

fn run_sequence(use_jit: bool) -> (i64, i64, Vec<i64>, bool) {
    let module = make_module();
    let vm = VmContext::new();
    crate::metadata::resolve::resolve_module(&module, &vm.resolve_services());

    if use_jit {
        install(&vm, &module, default_config()).expect("install jit");
        assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1));
    }

    let td = buf_type_desc();
    let arr = ArrayObject::alloc_typed(vm.heap(), "int", vec![Value::I64(0); 4]);
    let buf = vm.heap().alloc_object(
        td.clone(),
        vec![Value::I64(0), Value::I64(3), Value::I64(0), arr],
        NativeData::None,
    );

    let invoke = |v: i64| {
        if use_jit {
            call_fn(&vm, &module, &module.functions[1], &[buf, Value::I64(v)])
        } else {
            invoke_baseline(&vm, &module, &module.functions[1], &[buf, Value::I64(v)])
        }
    };

    for i in 0..4 {
        assert!(matches!(invoke(i + 10).unwrap(), ExecOutcome::Returned(None)));
    }

    // Set limit > array len so the next push must fail bounds check without mutating `used`.
    let Value::Object(obj_ref) = buf else {
        panic!("expected object");
    };
    obj_ref.borrow().set_field_value(1, &Value::I64(10));
    let threw = match invoke(99) {
        Ok(ExecOutcome::Thrown(_)) => true,
        Err(e) => e.to_string().contains("IndexOutOfRangeException"),
        Ok(_) => false,
    };

    let used = match obj_ref.borrow().field_value(0) {
        Value::I64(n) => n,
        other => panic!("expected used i64, got {other:?}"),
    };
    let hits = match obj_ref.borrow().field_value(2) {
        Value::I64(n) => n,
        other => panic!("expected hits i64, got {other:?}"),
    };
    let Value::Array(arr_ref) = obj_ref.borrow().field_value(3) else {
        panic!("expected data array");
    };
    let arr_guard = arr_ref.borrow();
    let elems: Vec<i64> = (0..4)
        .map(|i| match arr_guard.get(i) {
            Some(Value::I64(n)) => n,
            other => panic!("expected int elem, got {other:?}"),
        })
        .collect();
    (used, hits, elems, threw)
}

#[test]
fn guarded_append_fast_path_matches_interp_in_jit_across_growth_and_bounds() {
    let interp = run_sequence(false);
    let jit = run_sequence(true);
    assert_eq!(interp, (4, 1, vec![10, 11, 12, 13], true));
    assert_eq!(jit, interp);
}

#[test]
fn guarded_append_jit_inline_ic_skips_call_helper_in_steady_state() {
    let module = make_module();
    let vm = VmContext::new();
    crate::metadata::resolve::resolve_module(&module, &vm.resolve_services());
    install(&vm, &module, default_config()).expect("install jit");
    assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1));

    let td1 = buf_type_desc();
    let arr1 = ArrayObject::alloc_typed(vm.heap(), "int", vec![Value::I64(0); 8]);
    let buf1 = vm.heap().alloc_object(
        td1.clone(),
        vec![Value::I64(0), Value::I64(6), Value::I64(0), arr1],
        NativeData::None,
    );

    // First two calls warm FieldIcs (call 0) and publish JitAppendIc (call 1).
    for i in 0..2 {
        assert!(matches!(
            call_fn(&vm, &module, &module.functions[1], &[buf1, Value::I64(100 + i)]).unwrap(),
            ExecOutcome::Returned(None)
        ));
    }

    // Subsequent in-capacity appends execute completely inline with zero `jit_call_append` hits.
    let hits_before = z42_jit::test_hooks::call_helper_hits();
    for i in 2..6 {
        assert!(matches!(
            call_fn(&vm, &module, &module.functions[1], &[buf1, Value::I64(100 + i)]).unwrap(),
            ExecOutcome::Returned(None)
        ));
    }
    assert_eq!(
        z42_jit::test_hooks::call_helper_hits(),
        hits_before,
        "steady-state monomorphic appends must execute inline without calling jit_call_append"
    );

    // Reaching limit triggers the slow path (growth branch).
    assert!(matches!(
        call_fn(&vm, &module, &module.functions[1], &[buf1, Value::I64(106)]).unwrap(),
        ExecOutcome::Returned(None)
    ));
    assert!(
        z42_jit::test_hooks::call_helper_hits() > hits_before,
        "capacity miss must fall back to jit_call_append"
    );

    // A second receiver type (different TypeId) cleanly falls back without corruption.
    let td2 = buf_type_desc();
    let arr2 = ArrayObject::alloc_typed(vm.heap(), "int", vec![Value::I64(0); 4]);
    let buf2 = vm.heap().alloc_object(
        td2,
        vec![Value::I64(0), Value::I64(4), Value::I64(0), arr2],
        NativeData::None,
    );
    for i in 0..3 {
        assert!(matches!(
            call_fn(&vm, &module, &module.functions[1], &[buf2, Value::I64(200 + i)]).unwrap(),
            ExecOutcome::Returned(None)
        ));
    }

    let Value::Object(o1) = buf1 else {
        panic!("expected buf1");
    };
    assert_eq!(o1.borrow().field_value(0), Value::I64(7));
    assert_eq!(o1.borrow().field_value(2), Value::I64(1));
    let Value::Array(a1) = o1.borrow().field_value(3) else {
        panic!("expected arr1");
    };
    let elems1: Vec<i64> = (0..7)
        .map(|i| match a1.borrow().get(i) {
            Some(Value::I64(n)) => n,
            other => panic!("expected int, got {other:?}"),
        })
        .collect();
    assert_eq!(elems1, vec![100, 101, 102, 103, 104, 105, 106]);

    let Value::Object(o2) = buf2 else {
        panic!("expected buf2");
    };
    assert_eq!(o2.borrow().field_value(0), Value::I64(3));
    let Value::Array(a2) = o2.borrow().field_value(3) else {
        panic!("expected arr2");
    };
    let elems2: Vec<i64> = (0..3)
        .map(|i| match a2.borrow().get(i) {
            Some(Value::I64(n)) => n,
            other => panic!("expected int, got {other:?}"),
        })
        .collect();
    assert_eq!(elems2, vec![200, 201, 202]);
}

#[test]
fn guarded_append_jit_inline_ic_ignores_unresolved_type_id_before_publish() {
    let module = make_module();
    let vm = VmContext::new();
    crate::metadata::resolve::resolve_module(&module, &vm.resolve_services());
    install(&vm, &module, default_config()).expect("install jit");
    assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1));

    // A receiver whose TypeDesc carries `unresolved_token` (`u32::MAX`) must not match the
    // uninitialized `JitAppendIc::mono == MONO_EMPTY (u64::MAX)` sentinel and dereference null
    // barrier pointers; it must cleanly fall back through `jit_call_append`.
    let mut td = (*buf_type_desc()).clone();
    td.id = TypeId(u32::MAX);
    let arr = ArrayObject::alloc_typed(vm.heap(), "int", vec![Value::I64(0); 4]);
    let buf = vm.heap().alloc_object(
        Arc::new(td),
        vec![Value::I64(0), Value::I64(4), Value::I64(0), arr],
        NativeData::None,
    );

    for i in 0..3 {
        assert!(matches!(
            call_fn(&vm, &module, &module.functions[1], &[buf, Value::I64(50 + i)]).unwrap(),
            ExecOutcome::Returned(None)
        ));
    }
    let Value::Object(obj) = buf else {
        panic!("expected object");
    };
    assert_eq!(obj.borrow().field_value(0), Value::I64(3));
}

#[test]
fn guarded_append_pure_loop_preheader_hoist_growth_refresh_and_fallbacks() {
    let make_push_grow = || {
        let blocks = vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    field_get(2, 0, "used"),
                    field_get(3, 0, "limit"),
                    Instruction::Eq { dst: 4, a: 2, b: 3 },
                ],
                terminator: Terminator::BrCond {
                    cond: 4,
                    true_label: "grow".into(),
                    false_label: "append".into(),
                },
            },
            BasicBlock {
                label: "grow".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 10, val: 0 },
                    Instruction::Eq {
                        dst: 11,
                        a: 3,
                        b: 10,
                    },
                ],
                terminator: Terminator::BrCond {
                    cond: 11,
                    true_label: "grow_init".into(),
                    false_label: "grow_double".into(),
                },
            },
            BasicBlock {
                label: "grow_init".into(),
                instructions: vec![Instruction::ConstI64 { dst: 12, val: 4 }],
                terminator: Terminator::Br {
                    label: "grow_alloc".into(),
                },
            },
            BasicBlock {
                label: "grow_double".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 13, val: 2 },
                    Instruction::Mul {
                        dst: 12,
                        a: 3,
                        b: 13,
                    },
                ],
                terminator: Terminator::Br {
                    label: "grow_alloc".into(),
                },
            },
            BasicBlock {
                label: "grow_alloc".into(),
                instructions: vec![
                    Instruction::ArrayNew(Box::new(ArrayNewInsn {
                        dst: 14,
                        size: 12,
                        elem_tag: TAG_I32,
                        element_type: "int".into(),
                        stack_alloc: false,
                        type_param_kind: 0,
                        type_param_index: -1,
                    })),
                    field_get(15, 0, "data"),
                    Instruction::ConstI64 { dst: 16, val: 0 },
                ],
                terminator: Terminator::Br {
                    label: "copy_head".into(),
                },
            },
            BasicBlock {
                label: "copy_head".into(),
                instructions: vec![Instruction::Lt {
                    dst: 17,
                    a: 16,
                    b: 2,
                }],
                terminator: Terminator::BrCond {
                    cond: 17,
                    true_label: "copy_body".into(),
                    false_label: "copy_done".into(),
                },
            },
            BasicBlock {
                label: "copy_body".into(),
                instructions: vec![
                    Instruction::ArrayGet {
                        dst: 18,
                        arr: 15,
                        idx: 16,
                    },
                    Instruction::ArraySet {
                        arr: 14,
                        idx: 16,
                        val: 18,
                    },
                    Instruction::ConstI64 { dst: 6, val: 1 },
                    Instruction::Add {
                        dst: 16,
                        a: 16,
                        b: 6,
                    },
                ],
                terminator: Terminator::Br {
                    label: "copy_head".into(),
                },
            },
            BasicBlock {
                label: "copy_done".into(),
                instructions: vec![
                    field_set(0, "data", 14),
                    field_set(0, "limit", 12),
                    field_get(8, 0, "hits"),
                    Instruction::ConstI64 { dst: 6, val: 1 },
                    Instruction::Add {
                        dst: 9,
                        a: 8,
                        b: 6,
                    },
                    field_set(0, "hits", 9),
                ],
                terminator: Terminator::Br {
                    label: "append".into(),
                },
            },
            BasicBlock {
                label: "append".into(),
                instructions: vec![
                    field_get(5, 0, "data"),
                    Instruction::ArraySet {
                        arr: 5,
                        idx: 2,
                        val: 1,
                    },
                    Instruction::ConstI64 { dst: 6, val: 1 },
                    Instruction::Add {
                        dst: 7,
                        a: 2,
                        b: 6,
                    },
                    field_set(0, "used", 7),
                ],
                terminator: Terminator::Ret { reg: None },
            },
        ];
        let block_index = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.as_ref().to_owned(), i))
            .collect();
        Function::new(crate::zpkg::ir::Function {
            name: "Buf.PushGrow".into(),
            param_count: 2,
            ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks,
            is_static: false,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg: 18,
            cold: None,
            reg_types: Box::new([
                IrType::Ref,
                IrType::I32,
                IrType::I32,
                IrType::I32,
                IrType::Bool,
                IrType::Ref,
                IrType::I32,
                IrType::I32,
                IrType::I32,
                IrType::I32,
                IrType::I32,
                IrType::Bool,
                IrType::I32,
                IrType::I32,
                IrType::Ref,
                IrType::Ref,
                IrType::I32,
                IrType::Bool,
                IrType::I32,
            ]),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        })
    };

    let make_loop_fn = |name: &str, mutate_in_loop: bool| {
        let mut body_insns = vec![
            Instruction::ConstI64 { dst: 4, val: 10 },
            Instruction::Add {
                dst: 5,
                a: 2,
                b: 4,
            },
            Instruction::Call(Box::new(CallInsn {
                dst: 6,
                func: "Buf.PushGrow".into(),
                args: Box::new([0, 5]),
                method_type_args: Box::default(),
            })),
        ];
        if mutate_in_loop {
            body_insns.push(field_set(0, "hits", 2));
        }
        body_insns.push(Instruction::ConstI64 { dst: 7, val: 1 });
        body_insns.push(Instruction::Add {
            dst: 2,
            a: 2,
            b: 7,
        });

        let blocks = vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![Instruction::ConstI64 { dst: 2, val: 0 }],
                terminator: Terminator::Br {
                    label: "head".into(),
                },
            },
            BasicBlock {
                label: "head".into(),
                instructions: vec![Instruction::Lt {
                    dst: 3,
                    a: 2,
                    b: 1,
                }],
                terminator: Terminator::BrCond {
                    cond: 3,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            },
            BasicBlock {
                label: "body".into(),
                instructions: body_insns,
                terminator: Terminator::Br {
                    label: "head".into(),
                },
            },
            BasicBlock {
                label: "exit".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: None },
            },
        ];
        let block_index = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.as_ref().to_owned(), i))
            .collect();
        Function::new(crate::zpkg::ir::Function {
            name: name.into(),
            param_count: 2,
            ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg: 7,
            cold: None,
            reg_types: Box::new([
                IrType::Ref,
                IrType::I32,
                IrType::I32,
                IrType::Bool,
                IrType::I32,
                IrType::I32,
                IrType::Void,
                IrType::I32,
            ]),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        })
    };

    let make_mod = || {
        let functions = vec![
            make_push_grow(),
            make_loop_fn("LoopPush", false),
            make_loop_fn("MutLoopPush", true),
        ];
        let func_index = functions
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i))
            .collect();
        Module::new(
            crate::zpkg::image::ModuleData {
                name: "guarded_append_hoist_parity".into(),
                string_pool: Vec::new(),
                classes: Vec::new(),
                func_index,
            },
            functions,
            rustc_hash::FxHashMap::default(),
        )
    };

    let inspect = |val: Value| -> (i64, i64, i64, Vec<i64>) {
        let Value::Object(o) = val else {
            panic!("expected object");
        };
        let b = o.borrow();
        let used = match b.field_value(0) {
            Value::I64(n) => n,
            other => panic!("expected used, got {other:?}"),
        };
        let limit = match b.field_value(1) {
            Value::I64(n) => n,
            other => panic!("expected limit, got {other:?}"),
        };
        let hits = match b.field_value(2) {
            Value::I64(n) => n,
            other => panic!("expected hits, got {other:?}"),
        };
        let Value::Array(arr) = b.field_value(3) else {
            panic!("expected data array");
        };
        let elems = (0..used as usize)
            .map(|i| match arr.borrow().get(i) {
                Some(Value::I64(n)) => n,
                other => panic!("expected int elem, got {other:?}"),
            })
            .collect();
        (used, limit, hits, elems)
    };

    let run = |use_jit: bool| {
        let module = make_mod();
        let vm = VmContext::new();
        crate::metadata::resolve::resolve_module(&module, &vm.resolve_services());
        if use_jit {
            install(&vm, &module, default_config()).expect("install jit");
            assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1) && resolve_id(&vm, 2));
        }
        let invoke = |fn_idx: usize, args: &[Value]| {
            if use_jit {
                call_fn(&vm, &module, &module.functions[fn_idx], args)
            } else {
                invoke_baseline(&vm, &module, &module.functions[fn_idx], args)
            }
        };

        let td1 = buf_type_desc();
        let empty1 = ArrayObject::alloc_typed(vm.heap(), "int", vec![]);
        let buf1 = vm.heap().alloc_object(
            td1.clone(),
            vec![Value::I64(0), Value::I64(0), Value::I64(0), empty1],
            NativeData::None,
        );
        // Cold call: warms IC and grows 0->4->8->16->32 across 20 iterations.
        assert!(matches!(
            invoke(1, &[buf1, Value::I64(20)]).unwrap(),
            ExecOutcome::Returned(None)
        ));
        let r1 = inspect(buf1);

        // Warm call on fresh empty buffer of same TypeDesc: only the 4 growth iterations
        // should take the slow path; all 16 non-growth appends must execute on the hoisted
        // fast path via slow-path refresh.
        let empty2 = ArrayObject::alloc_typed(vm.heap(), "int", vec![]);
        let buf2 = vm.heap().alloc_object(
            td1.clone(),
            vec![Value::I64(0), Value::I64(0), Value::I64(0), empty2],
            NativeData::None,
        );
        let hits_before_grow = z42_jit::test_hooks::call_helper_hits();
        assert!(matches!(
            invoke(1, &[buf2, Value::I64(20)]).unwrap(),
            ExecOutcome::Returned(None)
        ));
        if use_jit {
            let delta = z42_jit::test_hooks::call_helper_hits() - hits_before_grow;
            assert_eq!(
                delta, 4,
                "warm hoisted loop should only hit jit_call_append on the 4 growth iterations (got {delta})"
            );
        }

        // Pre-warmed buffer with remaining capacity (used=20, limit=32): 10 more appends
        // must hit jit_call_append ZERO times thanks to preheader hoisting.
        let hits_before_pre = z42_jit::test_hooks::call_helper_hits();
        assert!(matches!(
            invoke(1, &[buf2, Value::I64(10)]).unwrap(),
            ExecOutcome::Returned(None)
        ));
        if use_jit {
            assert_eq!(
                z42_jit::test_hooks::call_helper_hits(),
                hits_before_pre,
                "preheader-hoisted in-capacity appends must execute with zero jit_call_append hits"
            );
        }

        // Bumping the cctor barrier epoch must invalidate the hoisted fast path (which
        // loads ready_ptr/epoch_ptr from the constant JitAppendIc slot), settle on the
        // first append via jit_call_append, and stay native for the remaining iteration.
        vm.core().runtime().cctors.register("Other.AppendBarrier", "Other.AppendBarrier..cctor");
        let hits_before_epoch = z42_jit::test_hooks::call_helper_hits();
        assert!(matches!(
            invoke(1, &[buf2, Value::I64(2)]).unwrap(),
            ExecOutcome::Returned(None)
        ));
        if use_jit {
            assert_eq!(
                z42_jit::test_hooks::call_helper_hits() - hits_before_epoch,
                1,
                "barrier epoch bump must fall back once to settle and refresh the hoisted fast path"
            );
        }
        vm.core().runtime().cctors.finish("Other.AppendBarrier", None);
        let r2 = inspect(buf2);

        // Polymorphic receiver (different TypeDesc) cleanly falls back without corruption.
        let td2 = buf_type_desc();
        let empty3 = ArrayObject::alloc_typed(vm.heap(), "int", vec![]);
        let buf3 = vm.heap().alloc_object(
            td2,
            vec![Value::I64(0), Value::I64(0), Value::I64(0), empty3],
            NativeData::None,
        );
        assert!(matches!(
            invoke(1, &[buf3, Value::I64(6)]).unwrap(),
            ExecOutcome::Returned(None)
        ));
        let r3 = inspect(buf3);

        // Negative `used` triggers fallback and throws identically.
        let neg_arr = ArrayObject::alloc_typed(vm.heap(), "int", vec![Value::I64(0); 4]);
        let buf_neg = vm.heap().alloc_object(
            td1.clone(),
            vec![Value::I64(-1), Value::I64(4), Value::I64(0), neg_arr],
            NativeData::None,
        );
        let neg_threw = matches!(
            invoke(1, &[buf_neg, Value::I64(1)]),
            Err(_) | Ok(ExecOutcome::Thrown(_))
        );

        // Mutating loop (FieldSet inside loop) must remain sound and match interpreter.
        let empty4 = ArrayObject::alloc_typed(vm.heap(), "int", vec![]);
        let buf4 = vm.heap().alloc_object(
            td1,
            vec![Value::I64(0), Value::I64(0), Value::I64(0), empty4],
            NativeData::None,
        );
        assert!(matches!(
            invoke(2, &[buf4, Value::I64(9)]).unwrap(),
            ExecOutcome::Returned(None)
        ));
        let r4 = inspect(buf4);

        (r1, r2, r3, neg_threw, r4)
    };

    let interp = run(false);
    let jit = run(true);
    assert_eq!(interp, jit);
    assert_eq!(interp.0 .0, 20);
    assert_eq!(interp.0 .1, 32);
    assert_eq!(interp.0 .2, 4);
    assert_eq!(interp.1 .0, 32);
    assert!(interp.3);
}

#[test]
fn fused_array_get_append_call_matches_baseline_on_growth_oob_and_non_append() {
    // 1. Loop `for (i = 0; i < n; i++) buf.Push(src[i])` triggers ArrayGet+Call fusion:
    //    - steady-state appends hit CALL_FAST_HAS_ARRAY_ARG + CALL_FAST_APPEND
    //    - capacity-full iteration (`used == limit`) hits exec_call_bc ArrayGet prelude + slow path
    //    - OOB (`n > src.Length`) throws BEFORE calling Push (preserving prior appends)
    // 2. Non-append 2-arg call `DoubleAdd(acc, src[i])` stays `mono == MONO_EMPTY` and runs
    //    the exec_call_bc ArrayGet prelude cleanly.
    let make_copy_loop = || {
        let blocks = vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![Instruction::ConstI64 { dst: 3, val: 0 }],
                terminator: Terminator::Br {
                    label: "cond".into(),
                },
            },
            BasicBlock {
                label: "cond".into(),
                instructions: vec![Instruction::Lt { dst: 4, a: 3, b: 2 }],
                terminator: Terminator::BrCond {
                    cond: 4,
                    true_label: "body".into(),
                    false_label: "done".into(),
                },
            },
            BasicBlock {
                label: "body".into(),
                instructions: vec![
                    Instruction::ArrayGet {
                        dst: 5,
                        arr: 1,
                        idx: 3,
                    },
                    Instruction::Call(Box::new(CallInsn {
                        dst: 6,
                        func: "Buf.Push".into(),
                        args: vec![0, 5].into(),
                        method_type_args: Vec::new().into(),
                    })),
                    Instruction::ConstI64 { dst: 7, val: 1 },
                    Instruction::Add { dst: 3, a: 3, b: 7 },
                ],
                terminator: Terminator::Br {
                    label: "cond".into(),
                },
            },
            BasicBlock {
                label: "done".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: None },
            },
        ];
        let block_index = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.as_ref().to_owned(), i))
            .collect();
        Function::new(crate::zpkg::ir::Function {
            name: "CopyArrayToBuf".into(),
            param_count: 3,
            ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg: 7,
            cold: None,
            reg_types: Box::new([
                IrType::Ref,
                IrType::Ref,
                IrType::I32,
                IrType::I32,
                IrType::Bool,
                IrType::I32,
                IrType::Void,
                IrType::I32,
            ]),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        })
    };

    let make_double_add = || {
        let blocks = vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::Add { dst: 2, a: 1, b: 1 },
                Instruction::Add { dst: 3, a: 0, b: 2 },
            ],
            terminator: Terminator::Ret { reg: Some(3) },
        }];
        let block_index = [("entry".to_string(), 0)].into_iter().collect();
        Function::new(crate::zpkg::ir::Function {
            name: "DoubleAdd".into(),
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
            reg_types: Box::new([IrType::I32, IrType::I32, IrType::I32, IrType::I32]),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        })
    };

    let make_non_append_caller = || {
        let blocks = vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ArrayGet {
                    dst: 3,
                    arr: 1,
                    idx: 2,
                },
                Instruction::Call(Box::new(CallInsn {
                    dst: 4,
                    func: "DoubleAdd".into(),
                    args: vec![0, 3].into(),
                    method_type_args: Vec::new().into(),
                })),
            ],
            terminator: Terminator::Ret { reg: Some(4) },
        }];
        let block_index = [("entry".to_string(), 0)].into_iter().collect();
        Function::new(crate::zpkg::ir::Function {
            name: "CallDoubleAddWithElem".into(),
            param_count: 3,
            ret_type: "int".to_string(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg: 4,
            cold: None,
            reg_types: Box::new([
                IrType::I32,
                IrType::Ref,
                IrType::I32,
                IrType::I32,
                IrType::I32,
            ]),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        })
    };

    let run = |use_jit: bool| {
        let functions = vec![
            make_push_func(),
            make_copy_loop(),
            make_double_add(),
            make_non_append_caller(),
        ];
        let func_index = functions
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i))
            .collect();
        let module = Module::new(
            crate::zpkg::image::ModuleData {
                name: "fused_array_get_call_parity".into(),
                string_pool: Vec::new(),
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
            for idx in 0..4 {
                assert!(resolve_id(&vm, idx));
            }
        }
        let invoke = |fn_idx: usize, args: &[Value]| {
            if use_jit {
                call_fn(&vm, &module, &module.functions[fn_idx], args)
            } else {
                invoke_baseline(&vm, &module, &module.functions[fn_idx], args)
            }
        };

        let td = buf_type_desc();
        let src = ArrayObject::alloc_typed(
            vm.heap(),
            "int",
            vec![
                Value::I64(11),
                Value::I64(22),
                Value::I64(33),
                Value::I64(44),
                Value::I64(55),
            ],
        );
        // limit=3 on a 5-slot backing array: iters 0..3 hit fast path (warming + steady),
        // iter 3 hits limit==used (slow path increments `hits`), iter 4 hits fast path again.
        let backing = ArrayObject::alloc_typed(vm.heap(), "int", vec![Value::I64(0); 6]);
        let buf = vm.heap().alloc_object(
            td.clone(),
            vec![Value::I64(0), Value::I64(3), Value::I64(0), backing],
            NativeData::None,
        );
        assert!(matches!(
            invoke(1, &[buf, src, Value::I64(5)]).unwrap(),
            ExecOutcome::Returned(None)
        ));
        let Value::Object(o) = buf else { unreachable!() };
        let b = o.borrow();
        let used = match b.field_value(0) {
            Value::I64(n) => n,
            other => panic!("unexpected used: {other:?}"),
        };
        let hits = match b.field_value(2) {
            Value::I64(n) => n,
            other => panic!("unexpected hits: {other:?}"),
        };
        let Value::Array(arr) = b.field_value(3) else { unreachable!() };
        let copied: Vec<i64> = (0..used as usize)
            .map(|i| match arr.borrow().get(i) {
                Some(Value::I64(v)) => v,
                other => panic!("unexpected elem: {other:?}"),
            })
            .collect();

        // OOB on src[5] throws before calling Push a 6th time.
        let backing2 = ArrayObject::alloc_typed(vm.heap(), "int", vec![Value::I64(0); 8]);
        let buf2 = vm.heap().alloc_object(
            td,
            vec![Value::I64(0), Value::I64(8), Value::I64(0), backing2],
            NativeData::None,
        );
        let oob_threw = matches!(
            invoke(1, &[buf2, src, Value::I64(6)]),
            Err(_) | Ok(ExecOutcome::Thrown(_))
        );
        let Value::Object(o2) = buf2 else { unreachable!() };
        let used_before_oob = match o2.borrow().field_value(0) {
            Value::I64(n) => n,
            other => panic!("unexpected used2: {other:?}"),
        };

        // Non-append 2-arg call with fused ArrayGet argument.
        let non_append = match invoke(3, &[Value::I64(100), src, Value::I64(3)]).unwrap() {
            ExecOutcome::Returned(Some(Value::I64(v))) => v,
            other => panic!("unexpected non_append: {other:?}"),
        };

        (used, hits, copied, oob_threw, used_before_oob, non_append)
    };

    let interp = run(false);
    let jit = run(true);
    assert_eq!(interp, jit);
    assert_eq!(interp.0, 5);
    assert_eq!(interp.1, 1);
    assert_eq!(interp.2, vec![11, 22, 33, 44, 55]);
    assert!(interp.3);
    assert_eq!(interp.4, 5);
    assert_eq!(interp.5, 188);
}

