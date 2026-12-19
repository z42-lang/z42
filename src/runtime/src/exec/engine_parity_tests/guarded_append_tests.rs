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
    BasicBlock, CallInsn, ExecMode, FieldGetInsn, FieldSetInsn, Instruction, Terminator,
};
use crate::zpkg::IrType;

fn field_get(dst: u32, obj: u32, field: &str) -> Instruction {
    Instruction::FieldGet(Box::new(FieldGetInsn {
        dst,
        obj,
        field_name: field.to_string(),
    }))
}

fn field_set(obj: u32, field: &str, val: u32) -> Instruction {
    Instruction::FieldSet(Box::new(FieldSetInsn {
        obj,
        field_name: field.to_string(),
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
        name: "Buf.Push".to_string(),
        param_count: 2,
        ret_type: "void".to_string(),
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
        frame_meta: None,
    })
}

fn make_driver_func() -> Function {
    let blocks = vec![BasicBlock {
        label: "entry".into(),
        instructions: vec![Instruction::Call(Box::new(CallInsn {
            dst: 2,
            func: "Buf.Push".to_string(),
            args: Box::new([0, 1]),
            method_type_args: Box::default(),
        }))],
        terminator: Terminator::Ret { reg: None },
    }];
    let block_index = [("entry".to_string(), 0)].into_iter().collect();
    Function::new(crate::zpkg::ir::Function {
        name: "Driver".to_string(),
        param_count: 2,
        ret_type: "void".to_string(),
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
        frame_meta: None,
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
            name: "guarded_append_parity".to_string(),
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
        vtable_index: crate::zpkg::NameIndex::new(),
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
