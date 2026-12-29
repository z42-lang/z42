//! Parity and native-path tests for `JitTypeCheckIc` (`IsInstance` + `BrCond` fusion,
//! `AsCast`, erased generics, dynamic `$mta:` markers) and the ctorless `ObjNew` fast path.

use super::test_support::{call_fn, default_config, install, invoke_baseline, resolve_id};
use crate::exec::args::CallArgs;
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Function, Module};
use crate::object::tokens::TypeId;
use crate::object::{
    FieldAccess, ObjectLayout, TypeArgs, TypeDesc, TypeDescCold, Value, STRUCT_LEAF_PRIM, TAG_I64,
};
use crate::vm::VmContext;
use crate::zpkg::ir::{
    AsCastInsn, BasicBlock, ExecMode, Instruction, IsInstanceInsn, ObjNewInsn, Terminator,
};
use crate::zpkg::IrType;
use rustc_hash::FxHashMap;
use std::sync::Arc;
use z42_jit::test_hooks::type_check_helper_calls;

fn make_class(
    name: &str,
    id: u32,
    base_name: Option<&str>,
    interfaces: &[&str],
    fields: &[&str],
) -> Arc<TypeDesc> {
    let n = fields.len();
    let offs: Vec<u32> = (0..n as u32).map(|i| i * 8).collect();
    let access: Vec<FieldAccess> = offs
        .iter()
        .map(|&o| FieldAccess::prim(o, 8, TAG_I64))
        .collect();
    let layout = Arc::new(ObjectLayout {
        size: n * 8,
        field_offsets: offs.into(),
        field_sizes: vec![8; n].into(),
        field_kinds: vec![STRUCT_LEAF_PRIM; n].into(),
        ref_cells: Box::new([]),
        union_refs: Box::new([]),
        tparam_cells: Box::new([]),
        field_access: access.into(),
    });
    let mut field_index = crate::zpkg::NameIndex::new();
    for (i, fname) in fields.iter().enumerate() {
        field_index.insert((*fname).to_string(), i);
    }
    Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: name.to_string(),
        base_name: base_name.map(str::to_string),
        fields: Vec::new(),
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: Some(Box::new(TypeDescCold {
            interfaces: interfaces.iter().map(|s| (*s).to_owned().into_boxed_str()).collect(),
            composed_object_layout: Some(layout),
            ..Default::default()
        })),
        id: TypeId(id),
    })
}

fn make_func(name: &str, params: usize, regs: &[IrType], blocks: Vec<BasicBlock>) -> Function {
    let block_index = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_ref().to_owned(), i))
        .collect();
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: params,
        ret_type: "i64".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks,
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: regs.len().saturating_sub(1) as u32,
        cold: None,
        reg_types: regs.into(),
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
    let mut type_registry = FxHashMap::default();
    for td in types {
        type_registry.insert(td.name.clone(), td);
    }
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "TypeCheckTest".to_string(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        type_registry,
    )
}

fn blk(label: &str, instructions: Vec<Instruction>, terminator: Terminator) -> BasicBlock {
    BasicBlock {
        label: label.to_owned().into(),
        instructions,
        terminator,
    }
}

fn run_jit(vm: &VmContext, m: &Module, idx: usize, args: &[Value]) -> (Value, usize) {
    let before = type_check_helper_calls();
    let out = match call_fn(vm, m, &m.functions[idx], args) {
        Ok(ExecOutcome::Returned(v)) => v.unwrap_or(Value::Null),
        other => panic!("jit: {other:?}"),
    };
    (out, type_check_helper_calls() - before)
}

fn run_interp(vm: &VmContext, m: &Module, idx: usize, args: &[Value]) -> Value {
    match invoke_baseline(vm, m, &m.functions[idx], args) {
        Ok(ExecOutcome::Returned(v)) => v.unwrap_or(Value::Null),
        other => panic!("interp: {other:?}"),
    }
}

#[test]
fn is_instance_plain_classes_and_interface_go_native_with_brcond_fusion() {
    let a = make_class("Demo.A", 0x7200_0001, None, &["Demo.ITag"], &["v"]);
    let b = make_class("Demo.B", 0x7200_0002, Some("Demo.A"), &[], &["v"]);
    let c = make_class("Demo.C", 0x7200_0003, None, &[], &["v"]);
    let iface = make_class("Demo.ITag", 0x7200_0004, None, &[], &[]);

    // Fused `IsInstance` -> `BrCond` (returns 10 if `o is Demo.ITag`, else 20).
    let f_br = make_func(
        "Demo.CheckTagBr",
        1,
        &[IrType::Ref, IrType::Bool, IrType::I64],
        vec![
            blk(
                "entry",
                vec![Instruction::IsInstance(Box::new(IsInstanceInsn {
                    dst: 1,
                    obj: 0,
                    class_name: "Demo.ITag".into(),
                }))],
                Terminator::BrCond {
                    cond: 1,
                    true_label: "yes".into(),
                    false_label: "no".into(),
                },
            ),
            blk(
                "yes",
                vec![Instruction::ConstI64 { dst: 2, val: 10 }],
                Terminator::Ret { reg: Some(2) },
            ),
            blk(
                "no",
                vec![Instruction::ConstI64 { dst: 2, val: 20 }],
                Terminator::Ret { reg: Some(2) },
            ),
        ],
    );
    // Materialized `IsInstance` returned directly as `Bool`.
    let f_val = make_func(
        "Demo.CheckVal",
        1,
        &[IrType::Ref, IrType::Bool],
        vec![blk(
            "entry",
            vec![Instruction::IsInstance(Box::new(IsInstanceInsn {
                dst: 1,
                obj: 0,
                class_name: "Demo.A".into(),
            }))],
            Terminator::Ret { reg: Some(1) },
        )],
    );

    let m = make_module(
        vec![f_br, f_val],
        vec![Arc::clone(&a), Arc::clone(&b), Arc::clone(&c), iface],
    );
    let vm = VmContext::new();
    for i in 0..m.functions.len() {
        crate::metadata::resolve::resolve_function_tokens(&m.functions[i], &m, &vm.resolve_services());
    }
    install(&vm, &m, default_config()).expect("install");
    assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1));

    let oa = vm.heap().alloc_instance(Arc::clone(&a), TypeArgs::empty());
    let ob = vm.heap().alloc_instance(Arc::clone(&b), TypeArgs::empty());
    let oc = vm.heap().alloc_instance(Arc::clone(&c), TypeArgs::empty());

    // Cold misses warm the 16-slot plain IC.
    for (v, expected_br, expected_a) in [
        (oa, Value::I64(10), Value::Bool(true)),
        (ob, Value::I64(10), Value::Bool(true)),
        (oc, Value::I64(20), Value::Bool(false)),
    ] {
        assert_eq!(run_jit(&vm, &m, 0, &[v]), (expected_br, 1));
        assert_eq!(run_jit(&vm, &m, 1, &[v]), (expected_a, 1));
        assert_eq!(run_interp(&vm, &m, 0, &[v]), expected_br);
        assert_eq!(run_interp(&vm, &m, 1, &[v]), expected_a);
    }

    // Warm runs stay 100% native (including `Null` fast path).
    for (v, expected_br, expected_a) in [
        (oa, Value::I64(10), Value::Bool(true)),
        (ob, Value::I64(10), Value::Bool(true)),
        (oc, Value::I64(20), Value::Bool(false)),
        (Value::Null, Value::I64(20), Value::Bool(false)),
    ] {
        assert_eq!(run_jit(&vm, &m, 0, &[v]), (expected_br, 0));
        assert_eq!(run_jit(&vm, &m, 1, &[v]), (expected_a, 0));
    }
}

#[test]
fn as_cast_plain_classes_and_null_go_native_and_match_interp() {
    let a = make_class("Demo.A", 0x7200_0011, None, &["Demo.ITag"], &["v"]);
    let c = make_class("Demo.C", 0x7200_0012, None, &[], &["v"]);
    let iface = make_class("Demo.ITag", 0x7200_0013, None, &[], &[]);

    // In-place `o = o as Demo.ITag; return o;` verifies `dst == obj` safety too.
    let f_cast = make_func(
        "Demo.CastTag",
        1,
        &[IrType::Ref],
        vec![blk(
            "entry",
            vec![Instruction::AsCast(Box::new(AsCastInsn {
                dst: 0,
                obj: 0,
                class_name: "Demo.ITag".into(),
            }))],
            Terminator::Ret { reg: Some(0) },
        )],
    );
    let m = make_module(vec![f_cast], vec![Arc::clone(&a), Arc::clone(&c), iface]);
    let vm = VmContext::new();
    crate::metadata::resolve::resolve_function_tokens(&m.functions[0], &m, &vm.resolve_services());
    install(&vm, &m, default_config()).expect("install");
    assert!(resolve_id(&vm, 0));

    let oa = vm.heap().alloc_instance(Arc::clone(&a), TypeArgs::empty());
    let oc = vm.heap().alloc_instance(Arc::clone(&c), TypeArgs::empty());

    assert_eq!(run_jit(&vm, &m, 0, &[oa]), (oa, 1));
    assert_eq!(run_jit(&vm, &m, 0, &[oc]), (Value::Null, 1));
    assert_eq!(run_interp(&vm, &m, 0, &[oa]), oa);
    assert_eq!(run_interp(&vm, &m, 0, &[oc]), Value::Null);
    assert_eq!(run_interp(&vm, &m, 0, &[Value::Null]), Value::Null);

    assert_eq!(run_jit(&vm, &m, 0, &[oa]), (oa, 0));
    assert_eq!(run_jit(&vm, &m, 0, &[oc]), (Value::Null, 0));
    assert_eq!(run_jit(&vm, &m, 0, &[Value::Null]), (Value::Null, 0));
}

#[test]
fn type_check_ic_handles_erased_generic_instances() {
    let stack = make_class("Demo.Stack", 0x7200_0021, None, &[], &["v"]);

    let f_is = make_func(
        "Demo.IsStackLong",
        1,
        &[IrType::Ref, IrType::Bool],
        vec![blk(
            "entry",
            vec![Instruction::IsInstance(Box::new(IsInstanceInsn {
                dst: 1,
                obj: 0,
                class_name: "Demo.Stack<long>".into(),
            }))],
            Terminator::Ret { reg: Some(1) },
        )],
    );
    let f_as = make_func(
        "Demo.AsStackLong",
        1,
        &[IrType::Ref, IrType::Ref],
        vec![blk(
            "entry",
            vec![Instruction::AsCast(Box::new(AsCastInsn {
                dst: 1,
                obj: 0,
                class_name: "Demo.Stack<long>".into(),
            }))],
            Terminator::Ret { reg: Some(1) },
        )],
    );

    let m = make_module(vec![f_is, f_as], vec![Arc::clone(&stack)]);
    let vm = VmContext::new();
    for i in 0..m.functions.len() {
        crate::metadata::resolve::resolve_function_tokens(&m.functions[i], &m, &vm.resolve_services());
    }
    install(&vm, &m, default_config()).expect("install");
    assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1));

    let s_long = vm.heap().alloc_instance(Arc::clone(&stack), TypeArgs::intern(&["long".to_string()]));
    let s_str = vm.heap().alloc_instance(Arc::clone(&stack), TypeArgs::intern(&["string".to_string()]));

    // Cold warm-up on both distinct type-arg instantiations sharing one TypeDesc.
    assert_eq!(run_jit(&vm, &m, 0, &[s_long]), (Value::Bool(true), 1));
    assert_eq!(run_jit(&vm, &m, 0, &[s_str]), (Value::Bool(false), 1));
    assert_eq!(run_jit(&vm, &m, 1, &[s_long]), (s_long, 1));
    assert_eq!(run_jit(&vm, &m, 1, &[s_str]), (Value::Null, 1));

    // Parity with interpreter.
    assert_eq!(run_interp(&vm, &m, 0, &[s_long]), Value::Bool(true));
    assert_eq!(run_interp(&vm, &m, 0, &[s_str]), Value::Bool(false));
    assert_eq!(run_interp(&vm, &m, 1, &[s_long]), s_long);
    assert_eq!(run_interp(&vm, &m, 1, &[s_str]), Value::Null);

    // Warm runs hit `generic_slots` natively with zero helper calls.
    assert_eq!(run_jit(&vm, &m, 0, &[s_long]), (Value::Bool(true), 0));
    assert_eq!(run_jit(&vm, &m, 0, &[s_str]), (Value::Bool(false), 0));
    assert_eq!(run_jit(&vm, &m, 1, &[s_long]), (s_long, 0));
    assert_eq!(run_jit(&vm, &m, 1, &[s_str]), (Value::Null, 0));

    // Populate the remaining 14 slots (16 distinct `TypeArgs` total on one `TypeDesc`),
    // forcing multi-slot linear probing across colliding 4-bit hash buckets.
    let mut extras = Vec::with_capacity(14);
    for k in 0..14 {
        let inst = vm
            .heap()
            .alloc_instance(Arc::clone(&stack), TypeArgs::intern(&[format!("Demo.T{k}")]));
        assert_eq!(run_jit(&vm, &m, 0, &[inst]), (Value::Bool(false), 1));
        assert_eq!(run_jit(&vm, &m, 1, &[inst]), (Value::Null, 1));
        extras.push(inst);
    }

    assert_eq!(run_jit(&vm, &m, 0, &[s_long]), (Value::Bool(true), 0));
    assert_eq!(run_jit(&vm, &m, 0, &[s_str]), (Value::Bool(false), 0));
    assert_eq!(run_jit(&vm, &m, 1, &[s_long]), (s_long, 0));
    assert_eq!(run_jit(&vm, &m, 1, &[s_str]), (Value::Null, 0));
    for &inst in &extras {
        assert_eq!(run_jit(&vm, &m, 0, &[inst]), (Value::Bool(false), 0));
        assert_eq!(run_jit(&vm, &m, 1, &[inst]), (Value::Null, 0));
    }
}

#[test]
fn dynamic_type_param_marker_skips_ic_and_binds_per_call() {
    let a = make_class("Demo.A", 0x7200_0031, None, &[], &[]);
    let b = make_class("Demo.B", 0x7200_0032, None, &[], &[]);

    let f_dyn = make_func(
        "Demo.IsMta",
        1,
        &[IrType::Ref, IrType::Bool],
        vec![blk(
            "entry",
            vec![Instruction::IsInstance(Box::new(IsInstanceInsn {
                dst: 1,
                obj: 0,
                class_name: "$mta:0".into(),
            }))],
            Terminator::Ret { reg: Some(1) },
        )],
    );
    let m = make_module(vec![f_dyn], vec![Arc::clone(&a), Arc::clone(&b)]);
    let vm = VmContext::new();
    crate::metadata::resolve::resolve_function_tokens(&m.functions[0], &m, &vm.resolve_services());
    install(&vm, &m, default_config()).expect("install");
    assert!(resolve_id(&vm, 0));

    let oa = vm.heap().alloc_instance(Arc::clone(&a), TypeArgs::empty());
    let tier = crate::exec::current_tier(&vm).expect("tier");
    let r1 = tier
        .invoke(
            &vm,
            crate::exec::TierTarget::Site(0),
            CallArgs::Values(&[oa]),
            &[std::sync::Arc::from("Demo.A")],
        )
        .expect("invoke 1")
        .expect("ok 1");
    let r2 = tier
        .invoke(
            &vm,
            crate::exec::TierTarget::Site(0),
            CallArgs::Values(&[oa]),
            &[std::sync::Arc::from("Demo.B")],
        )
        .expect("invoke 2")
        .expect("ok 2");
    assert!(matches!(r1, ExecOutcome::Returned(Some(Value::Bool(true)))), "r1={r1:?}");
    assert!(matches!(r2, ExecOutcome::Returned(Some(Value::Bool(false)))), "r2={r2:?}");
}

#[test]
fn obj_new_ctorless_fast_path_parity_and_strict_oom_fallback() {
    let node = make_class("Demo.Node", 0x7200_0041, None, &[], &["a", "b"]);

    // Allocate `n` ctorless `Demo.Node` instances in a loop and return the last one.
    let f_alloc = make_func(
        "Demo.AllocLoop",
        1,
        &[IrType::I64, IrType::I64, IrType::I64, IrType::Bool, IrType::Ref],
        vec![
            blk(
                "entry",
                vec![
                    Instruction::ConstI64 { dst: 1, val: 0 },
                    Instruction::ConstI64 { dst: 2, val: 1 },
                    Instruction::ConstNull { dst: 4 },
                ],
                Terminator::Br { label: "head".into() },
            ),
            blk(
                "head",
                vec![Instruction::Lt { dst: 3, a: 1, b: 0 }],
                Terminator::BrCond {
                    cond: 3,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            ),
            blk(
                "body",
                vec![
                    Instruction::ObjNew(Box::new(ObjNewInsn {
                        dst: 4,
                        class_name: "Demo.Node".into(),
                        ctor_name: "Demo.Node..ctor$0".into(),
                        args: Box::new([]),
                        type_args: Box::new([]),
                        ctor_known: false,
                        stack_alloc: false,
                    })),
                    Instruction::Add { dst: 1, a: 1, b: 2 },
                ],
                Terminator::Br { label: "head".into() },
            ),
            blk("exit", vec![], Terminator::Ret { reg: Some(4) }),
        ],
    );

    let m = make_module(vec![f_alloc], vec![Arc::clone(&node)]);
    let vm = VmContext::new();
    crate::metadata::resolve::resolve_function_tokens(&m.functions[0], &m, &vm.resolve_services());
    install(&vm, &m, default_config()).expect("install");
    assert!(resolve_id(&vm, 0));

    // Warm and run 200 allocations through `obj_new_ctorless_fast`.
    let out = match call_fn(&vm, &m, &m.functions[0], &[Value::I64(200)]) {
        Ok(ExecOutcome::Returned(Some(v))) => v,
        other => panic!("unexpected jit outcome: {other:?}"),
    };
    let Value::Object(obj) = out else {
        panic!("expected Object, got {out:?}");
    };
    assert_eq!(obj.type_desc().name, "Demo.Node");
    assert_eq!(obj.borrow().field_value(0), Value::I64(0));
    assert_eq!(obj.borrow().field_value(1), Value::I64(0));

    // Interpreter parity.
    let interp_out = run_interp(&vm, &m, 0, &[Value::I64(5)]);
    assert!(matches!(interp_out, Value::Object(r) if r.type_desc().name == "Demo.Node"));

    // Enabling strict OOM with a tight heap limit must fall back from `obj_new_ctorless_fast`
    // and throw `OutOfMemoryException` cleanly instead of bypassing the limit.
    vm.heap().set_strict_oom(true);
    vm.heap().set_max_heap_bytes(Some(vm.heap().used_bytes()));
    let oom = call_fn(&vm, &m, &m.functions[0], &[Value::I64(10)]);
    assert!(
        matches!(oom, Ok(ExecOutcome::Thrown(_))),
        "strict OOM must throw instead of succeeding on TLAB fast path: {oom:?}"
    );
}
