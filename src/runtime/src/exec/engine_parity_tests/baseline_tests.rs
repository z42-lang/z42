//! End-to-end tests for the baseline interpreter component (`z42-interp`) executed through
//! Core's `exec::engine` + `BaselineEngineApi` + Core service tables.
//!
//! Migrated from the former Core `src/exec/interp/*_tests.rs` suite when the interpreter
//! moved out of Core into `crates/z42-interp`.

use crate::exec::args::CallArgs;
use crate::exec::engine::{invoke, invoke_args};
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Function, Module};
use crate::object::tokens::{FnId, TypeId, UNRESOLVED};
use crate::object::{FieldSlot, NativeData, TypeDesc, Value};
use crate::vm::VmContext;
use crate::zpkg::ir::{
    ArrayNewInsn, BasicBlock, CallInsn, ExceptionEntry, ExecMode, FunctionCold, Instruction,
    LoadFnInsn, MkClosInsn, Terminator,
};
use crate::zpkg::{IrType, NameIndex};
use std::sync::atomic::Ordering;
use std::sync::Arc;

fn func(name: &str, param_count: usize, instructions: Vec<Instruction>, ret: Option<u32>) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.into(),
        param_count,
        ret_type: "long".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions,
            terminator: Terminator::Ret { reg: ret },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 8,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn call_insn(dst: u32, callee: &str, args: &[u32]) -> Instruction {
    Instruction::Call(Box::new(CallInsn {
        dst,
        func: callee.into(),
        args: args.into(),
        method_type_args: Box::new([]),
    }))
}

fn load_fn_insn(dst: u32, name: &str) -> Instruction {
    Instruction::LoadFn(Box::new(LoadFnInsn { dst, func: name.into() }))
}

fn mk_clos_insn(dst: u32, name: &str, captures: &[u32]) -> Instruction {
    Instruction::MkClos(Box::new(MkClosInsn {
        dst,
        fn_name: name.into(),
        captures: captures.into(),
    }))
}

fn const_fn(name: &str, val: i32) -> Function {
    func(name, 0, vec![Instruction::ConstI32 { dst: 0, val }], Some(0))
}

fn module(name: &str, functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: name.into(),
            string_pool: vec![],
            classes: vec![],
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    )
}

fn register_lazy(ctx: &VmContext, f: Function) -> Arc<Function> {
    let f = Arc::new(f);
    let mut state = ctx.core().loader().lazy_loader.write();
    assert!(state.as_mut().unwrap().insert_function(f.name.clone(), Arc::clone(&f)));
    f
}

fn tokens(f: &Function) -> Vec<u32> {
    f.resolved.get().unwrap().method_tokens.iter().map(|t| t.load(Ordering::Relaxed)).collect()
}

fn fn_ref_tokens(f: &Function) -> Vec<u32> {
    f.resolved.get().unwrap().fn_ref_tokens.iter().map(|t| t.load(Ordering::Relaxed)).collect()
}

fn returned(outcome: ExecOutcome) -> Value {
    match outcome {
        ExecOutcome::Returned(Some(v)) => v,
        ExecOutcome::Returned(None) => panic!("returned nothing"),
        ExecOutcome::Thrown(v) => panic!("threw {v:?}"),
        ExecOutcome::Suspended => panic!("unexpected suspend"),
    }
}

fn thrown_message(ctx: &VmContext, module: &Module, v: &Value) -> String {
    crate::exec::exception::read_message(v, ctx, module)
        .unwrap_or_else(|| crate::object::value::value_to_str(v))
}

fn block(label: &str) -> BasicBlock {
    BasicBlock {
        label: label.to_owned().into(),
        instructions: Vec::new(),
        terminator: Terminator::Ret { reg: None },
    }
}

// ── Direct Call & FnId token binding ─────────────────────────────────────────

#[test]
fn lazy_package_calls_bind_to_fn_ids_at_resolve_time() {
    let ctx = VmContext::with_module(module("Entry", vec![const_fn("Entry.H$0", 7)]));
    ctx.loader().install_lazy_loader(None, 0);
    let g = register_lazy(&ctx, const_fn("Lazy.G$0", 7));
    let f = register_lazy(
        &ctx,
        func(
            "Lazy.F$0",
            0,
            vec![
                call_insn(0, "Lazy.G$0", &[]),
                call_insn(1, "Entry.H$0", &[]),
                call_insn(2, "Lazy.G$0", &[0]),
                call_insn(3, "Lazy.Missing$0", &[]),
            ],
            Some(0),
        ),
    );
    let entry = Arc::clone(ctx.module().unwrap());
    crate::metadata::resolve::resolve_function_tokens(&f, &entry, &ctx.resolve_services());

    let g_id = g.id.get().expect("registered");
    assert_eq!(g_id, FnId(1));
    assert_eq!(tokens(&f), vec![g_id.0, 0, UNRESOLVED, UNRESOLVED]);
}

#[test]
fn interp_call_runs_and_binds_lazy_targets_by_fn_id() {
    let ctx = VmContext::with_module(module(
        "Entry",
        vec![func("Entry.Main$0", 0, vec![call_insn(0, "Late.G$0", &[])], Some(0))],
    ));
    ctx.loader().install_lazy_loader(None, 0);
    let entry = Arc::clone(ctx.module().unwrap());
    let main = &entry.functions[0];
    crate::metadata::resolve::resolve_function_tokens(main, &entry, &ctx.resolve_services());
    assert_eq!(tokens(main), vec![UNRESOLVED]);

    let g = register_lazy(&ctx, const_fn("Late.G$0", 7));
    let v = returned(invoke(&ctx, &entry, main, &[]).unwrap());
    assert!(matches!(v, Value::I64(7)));
    assert_eq!(tokens(main), vec![g.id.get().unwrap().0]);
    let v = returned(invoke(&ctx, &entry, main, &[]).unwrap());
    assert!(matches!(v, Value::I64(7)));
}

#[test]
fn non_entry_module_never_caches_a_lazy_fn_id() {
    let ctx = VmContext::new();
    ctx.loader().install_lazy_loader(None, 0);
    let g = register_lazy(&ctx, const_fn("Lazy.G$0", 7));
    assert_eq!(g.id.get(), Some(FnId(0)));
    let m = module(
        "M",
        vec![
            func(
                "M.A$0",
                0,
                vec![call_insn(0, "Lazy.G$0", &[]), call_insn(1, "M.B$0", &[])],
                Some(0),
            ),
            const_fn("M.B$0", 7),
        ],
    );
    let a = &m.functions[0];
    crate::metadata::resolve::resolve_function_tokens(a, &m, &ctx.resolve_services());
    assert_eq!(tokens(a), vec![UNRESOLVED, 1]);

    let v = returned(invoke(&ctx, &m, a, &[]).unwrap());
    assert!(matches!(v, Value::I64(7)));
    assert_eq!(tokens(a), vec![UNRESOLVED, 1]);
}

#[test]
fn entry_function_wins_over_a_same_named_lazy_one() {
    let ctx = VmContext::with_module(module(
        "Entry",
        vec![
            func("Entry.Main$0", 0, vec![call_insn(0, "Shared.F$0", &[])], Some(0)),
            const_fn("Shared.F$0", 7),
        ],
    ));
    ctx.loader().install_lazy_loader(None, 0);
    let lazy = register_lazy(&ctx, const_fn("Shared.F$0", 9));
    assert_eq!(lazy.id.get(), Some(FnId(2)));
    let entry = Arc::clone(ctx.module().unwrap());
    let main = &entry.functions[0];
    crate::metadata::resolve::resolve_function_tokens(main, &entry, &ctx.resolve_services());
    assert_eq!(tokens(main), vec![1]);
    let v = returned(invoke(&ctx, &entry, main, &[]).unwrap());
    assert!(matches!(v, Value::I64(7)));
}

#[test]
fn reinstalled_loader_does_not_see_old_names() {
    let ctx = VmContext::with_module(module("Entry", vec![const_fn("Entry.H$0", 7)]));
    ctx.loader().install_lazy_loader(None, 0);
    register_lazy(&ctx, const_fn("Lazy.G$0", 7));
    assert!(ctx.funcs().id_of("Lazy.G$0").is_some());
    ctx.loader().install_lazy_loader(None, 0);
    assert!(ctx.funcs().id_of("Lazy.G$0").is_none());
    assert!(ctx.loader().try_lookup_function("Lazy.G$0").is_none());
    let g2 = register_lazy(&ctx, const_fn("Lazy.G$0", 7));
    assert_eq!(g2.id.get(), Some(FnId(2)));
}

// ── LoadFn / MkClos / CallIndirect ───────────────────────────────────────────

#[test]
fn resolver_prefills_and_first_execution_binds_fn_ref() {
    let ctx = VmContext::with_module(module(
        "Entry",
        vec![
            func(
                "Entry.Main$0",
                0,
                vec![
                    load_fn_insn(0, "Lazy.G$0"),
                    mk_clos_insn(1, "Entry.H$0", &[]),
                    load_fn_insn(2, "Late.F$0"),
                    Instruction::CallIndirect { dst: 3, callee: 2, args: Box::new([]) },
                ],
                Some(3),
            ),
            const_fn("Entry.H$0", 1),
        ],
    ));
    ctx.loader().install_lazy_loader(None, 0);
    let g = register_lazy(&ctx, const_fn("Lazy.G$0", 7));
    let entry = Arc::clone(ctx.module().unwrap());
    let main = &entry.functions[0];
    crate::metadata::resolve::resolve_function_tokens(main, &entry, &ctx.resolve_services());
    assert_eq!(fn_ref_tokens(main), vec![g.id.get().unwrap().0, 1, UNRESOLVED]);

    let late = register_lazy(&ctx, const_fn("Late.F$0", 9));
    let v = returned(invoke(&ctx, &entry, main, &[]).unwrap());
    assert_eq!(v, Value::I64(9));
    assert_eq!(fn_ref_tokens(main)[2], late.id.get().unwrap().0);
}

#[test]
fn closure_binds_its_fn_id_and_passes_the_env() {
    let add = func(
        "Lazy.Add$0",
        2,
        vec![
            Instruction::ConstI32 { dst: 2, val: 0 },
            Instruction::ArrayGet { dst: 3, arr: 0, idx: 2 },
            Instruction::Add { dst: 4, a: 3, b: 1 },
        ],
        Some(4),
    );
    let main = func(
        "Entry.Main$0",
        0,
        vec![
            Instruction::ConstI64 { dst: 5, val: 40 },
            Instruction::ConstI64 { dst: 6, val: 2 },
            mk_clos_insn(0, "Lazy.Add$0", &[5]),
            Instruction::CallIndirect { dst: 1, callee: 0, args: Box::new([6]) },
        ],
        Some(1),
    );
    let ctx = VmContext::with_module(module("Entry", vec![main]));
    ctx.loader().install_lazy_loader(None, 0);
    let add = register_lazy(&ctx, add);
    let entry = Arc::clone(ctx.module().unwrap());
    let v = returned(invoke(&ctx, &entry, &entry.functions[0], &[]).unwrap());
    assert_eq!(v, Value::I64(42));
    assert_eq!(fn_ref_tokens(&entry.functions[0])[0], add.id.get().unwrap().0);
}

#[test]
fn undefined_load_fn_and_mk_clos_throw_at_creation() {
    let f1 = func("Entry.F1$0", 0, vec![load_fn_insn(0, "Nowhere.F$0")], Some(0));
    let f2 = func("Entry.F2$0", 0, vec![mk_clos_insn(0, "Nowhere.G$0", &[])], Some(0));
    let ctx = VmContext::with_module(module("Entry", vec![f1, f2]));
    ctx.loader().install_lazy_loader(None, 0);
    let entry = Arc::clone(ctx.module().unwrap());
    let ExecOutcome::Thrown(exc1) = invoke(&ctx, &entry, &entry.functions[0], &[]).unwrap() else {
        panic!("expected throw");
    };
    assert!(thrown_message(&ctx, &entry, &exc1).contains("undefined function `Nowhere.F$0`"));
    let ExecOutcome::Thrown(exc2) = invoke(&ctx, &entry, &entry.functions[1], &[]).unwrap() else {
        panic!("expected throw");
    };
    assert!(thrown_message(&ctx, &entry, &exc2).contains("undefined function `Nowhere.G$0`"));
}

#[test]
fn invalid_entry_row_does_not_bind_an_unrelated_package_function() {
    let mut m = module(
        "Entry",
        vec![func(
            "Entry.Main",
            0,
            vec![
                load_fn_insn(0, "Pkg.Target"),
                Instruction::CallIndirect { dst: 1, callee: 0, args: Box::new([]) },
            ],
            Some(1),
        )],
    );
    m.func_index.insert("Pkg.Target".into(), 1);
    let ctx = VmContext::with_module(m);
    ctx.loader().install_lazy_loader(None, 0);
    let other = register_lazy(&ctx, const_fn("Pkg.Other", 42));
    assert_eq!(other.id.get(), Some(FnId(1)));
    let entry = Arc::clone(ctx.module().unwrap());
    let main = &entry.functions[0];
    crate::metadata::resolve::resolve_function_tokens(main, &entry, &ctx.resolve_services());
    assert_eq!(fn_ref_tokens(main), vec![UNRESOLVED]);
    let target = register_lazy(&ctx, const_fn("Pkg.Target", 7));
    let value = returned(invoke(&ctx, &entry, main, &[]).unwrap());
    assert_eq!(value, Value::I64(7));
    assert_eq!(fn_ref_tokens(main), vec![target.id.get().unwrap().0]);
}

#[test]
fn invalid_entry_row_is_not_prefilled_in_a_non_entry_module() {
    let ctx = VmContext::new();
    let mut m = module(
        "Other",
        vec![func(
            "Other.Main",
            0,
            vec![load_fn_insn(0, "Missing"), mk_clos_insn(1, "Missing", &[])],
            None,
        )],
    );
    m.func_index.insert("Missing".into(), 1);
    let main = &m.functions[0];
    crate::metadata::resolve::resolve_function_tokens(main, &m, &ctx.resolve_services());
    assert_eq!(fn_ref_tokens(main), vec![UNRESOLVED, UNRESOLVED]);
}

#[test]
fn mk_clos_strict_oom_throws_and_preserves_dst() {
    let f = func(
        "Entry.Main$0",
        1,
        vec![mk_clos_insn(0, "Entry.F$0", &[0])],
        Some(0),
    );
    let ctx = VmContext::with_module(module("Entry", vec![f, const_fn("Entry.F$0", 1)]));
    let entry = Arc::clone(ctx.module().unwrap());
    ctx.heap().set_max_heap_bytes(Some(1));
    ctx.heap().set_strict_oom(true);
    let out = invoke(&ctx, &entry, &entry.functions[0], &[Value::I64(29)]).unwrap();
    assert!(matches!(out, ExecOutcome::Thrown(_)));
}

// ── Generic array zero-init & null array error text ──────────────────────────

#[test]
fn generic_array_new_resolves_method_type_args() {
    let new_arr = |kind: u8, idx: i32| {
        func(
            "Test.Arr",
            1,
            vec![
                Instruction::ArrayNew(Box::new(ArrayNewInsn {
                    dst: 1,
                    size: 0,
                    elem_tag: 0x00,
                    element_type: "T".into(),
                    stack_alloc: false,
                    type_param_kind: kind,
                    type_param_index: idx,
                })),
                Instruction::ConstI64 { dst: 2, val: 0 },
                Instruction::ArrayGet { dst: 3, arr: 1, idx: 2 },
            ],
            Some(3),
        )
    };
    let m = module("Test", vec![new_arr(1, 0), new_arr(0, -1)]);
    let ctx = VmContext::new();

    // kind=1 + method_type_args=["int"] -> I64(0)
    let out = invoke_args(
        &ctx,
        &m,
        &m.functions[0],
        CallArgs::Values(&[Value::I64(3)]),
        &[std::sync::Arc::from("int")],
    )
    .unwrap();
    assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(0)))));

    // kind=1 + method_type_args=["string"] -> Null
    let out = invoke_args(
        &ctx,
        &m,
        &m.functions[0],
        CallArgs::Values(&[Value::I64(2)]),
        &[std::sync::Arc::from("string")],
    )
    .unwrap();
    assert!(matches!(out, ExecOutcome::Returned(Some(Value::Null))));

    // kind=1 + empty method_type_args -> Null (no panic)
    let out = invoke_args(&ctx, &m, &m.functions[0], CallArgs::Values(&[Value::I64(1)]), &[]).unwrap();
    assert!(matches!(out, ExecOutcome::Returned(Some(Value::Null))));

    // kind=0 -> Null
    let out = invoke(&ctx, &m, &m.functions[1], &[Value::I64(2)]).unwrap();
    assert!(matches!(out, ExecOutcome::Returned(Some(Value::Null))));
}

#[test]
fn null_array_read_maps_to_shared_text() {
    let f = func(
        "Test.NullArr",
        2,
        vec![Instruction::ArrayGet { dst: 2, arr: 0, idx: 1 }],
        Some(2),
    );
    let m = module("Test", vec![f]);
    let ctx = VmContext::new();
    let err = invoke(&ctx, &m, &m.functions[0], &[Value::Null, Value::I64(0)]).unwrap_err();
    assert_eq!(err.to_string(), "Std.NullReferenceException: cannot read an element of a null array");
}

// ── LoadElemAddr / LoadFieldAddr / StoreThruRef ──────────────────────────────

fn obj_with_field_f(ctx: &VmContext, init: Value) -> Value {
    let mut field_index = NameIndex::new();
    field_index.insert("f".to_string(), 0);
    let td = Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: "H".into(),
        base_name: None,
        fields: vec![FieldSlot {
            name: "f".into(),
            type_tag: "int".into(),
            visibility: 0,
        }],
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: None,
        id: TypeId::UNRESOLVED,
    });
    ctx.heap().alloc_object(td, vec![init], NativeData::None)
}

#[test]
fn load_elem_addr_and_field_addr_write_back_and_reject_invalid_bases() {
    use crate::zpkg::ir::LoadFieldAddrInsn;
    // Callee writes new_val (param 1) into ref param 0; caller passes ref arr[i] / ref obj.f!
    let set_ref = func(
        "Test.SetRef",
        2,
        vec![Instruction::Copy { dst: 0, src: 1 }],
        None,
    );
    let elem_write = func(
        "Test.ElemWrite",
        3,
        vec![
            Instruction::LoadElemAddr { dst: 3, arr: 0, idx: 1 },
            call_insn(4, "Test.SetRef", &[3, 2]),
        ],
        None,
    );
    let field_write = func(
        "Test.FieldWrite",
        2,
        vec![
            Instruction::LoadFieldAddr(Box::new(LoadFieldAddrInsn {
                dst: 2,
                obj: 0,
                field_name: "f".into(),
            })),
            call_insn(3, "Test.SetRef", &[2, 1]),
        ],
        None,
    );
    let bad_field = func(
        "Test.BadField",
        2,
        vec![
            Instruction::LoadFieldAddr(Box::new(LoadFieldAddrInsn {
                dst: 2,
                obj: 0,
                field_name: "nope".into(),
            })),
            call_insn(3, "Test.SetRef", &[2, 1]),
        ],
        None,
    );
    let m = module("Test", vec![set_ref, elem_write, field_write, bad_field]);
    let ctx = VmContext::new();

    // Array element writeback through ref parameter
    let arr = ctx.heap().alloc_array(vec![Value::I64(10), Value::I64(20)]);
    invoke(&ctx, &m, &m.functions[1], &[arr, Value::I64(1), Value::I64(99)]).unwrap();
    match arr {
        Value::Array(rc) => assert_eq!(rc.borrow().get_boxed(1), Value::I64(99)),
        other => panic!("expected array, got {other:?}"),
    }

    // Non-array receiver bails
    let err = invoke(&ctx, &m, &m.functions[1], &[Value::I64(7), Value::I64(0), Value::I64(1)])
        .unwrap_err();
    assert!(err.to_string().contains("expected array"), "{err}");

    // Object field writeback through ref parameter
    let obj = obj_with_field_f(&ctx, Value::I64(20));
    invoke(&ctx, &m, &m.functions[2], &[obj, Value::I64(21)]).unwrap();
    match obj {
        Value::Object(rc) => assert_eq!(rc.borrow().field_value(0), Value::I64(21)),
        other => panic!("expected object, got {other:?}"),
    }

    // Unknown field bails at writeback
    let err = invoke(&ctx, &m, &m.functions[3], &[obj, Value::I64(2)]).unwrap_err();
    assert!(err.to_string().contains("not found"), "{err}");

    // Non-object receiver bails
    let err = invoke(&ctx, &m, &m.functions[2], &[Value::I64(7), Value::I64(1)]).unwrap_err();
    assert!(err.to_string().contains("expected object"), "{err}");
}

#[test]
fn load_local_addr_copies_in_and_writes_back_across_interp_frames() {
    // Callee reads ref param %0, adds %1, writes result back to %0.
    let add_in_place = func(
        "Test.AddInPlace",
        2,
        vec![Instruction::Add { dst: 0, a: 0, b: 1 }],
        None,
    );
    // Caller initializes %0 = 10, takes LoadLocalAddr(%0) into %1, passes (%1, %2) to AddInPlace, returns %0.
    let caller = func(
        "Test.Caller",
        1,
        vec![
            Instruction::ConstI64 { dst: 1, val: 10 },
            Instruction::LoadLocalAddr { dst: 2, slot: 1 },
            call_insn(3, "Test.AddInPlace", &[2, 0]),
        ],
        Some(1),
    );
    let m = module("Test", vec![add_in_place, caller]);
    let ctx = VmContext::new();
    let out = invoke(&ctx, &m, &m.functions[1], &[Value::I64(32)]).unwrap();
    assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(42)))));
}

// ── Fusion, Resume, Exception Handler, GC Unwind ─────────────────────────────

fn resume_at(
    ctx: &VmContext,
    module: &Module,
    func: &Function,
    regs: &[Value],
    block_idx: usize,
    instr_idx: usize,
) -> anyhow::Result<ExecOutcome> {
    use z42_abi::types::{AbiOpaqueSpan, AbiValue};
    let abi_regs: Vec<AbiValue> = regs.iter().copied().map(crate::exec::services::val_to_abi).collect();
    let engine = crate::exec::engine::test_baseline_tier(ctx);
    engine.resume_raw(
        ctx,
        module,
        func,
        &abi_regs,
        AbiOpaqueSpan::EMPTY,
        block_idx as u32,
        instr_idx as u32,
        0,
        AbiValue::NULL,
    )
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
    f.reg_types = Box::new([IrType::I64; 2]);
    f.prepare();
    let m = module("T", vec![f]);
    let ctx = VmContext::new();
    let func = &m.functions[0];

    assert!(matches!(
        invoke(&ctx, &m, func, &[Value::I64(i64::MAX), Value::I64(1)]).unwrap(),
        ExecOutcome::Returned(Some(Value::I64(i64::MIN)))
    ));
    assert!(matches!(
        invoke(&ctx, &m, func, &[Value::F64(1.5), Value::F64(2.0)]).unwrap(),
        ExecOutcome::Returned(Some(Value::F64(3.5)))
    ));
    // Resume on the fused instruction with a dynamic value that needs Core string addition.
    let args = [Value::Str(ctx.heap().alloc_str("value=")), Value::I64(42)];
    assert!(matches!(
        resume_at(&ctx, &m, func, &args, 0, 0).unwrap(),
        ExecOutcome::Returned(Some(Value::Str(s))) if s.as_str() == "value=42"
    ));
    let message = invoke(&ctx, &m, func, &[Value::Bool(false), Value::I64(1)])
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("type mismatch in arithmetic") && message.contains("at T.Sum"),
        "{message}"
    );
    let resumed = resume_at(&ctx, &m, func, &[Value::I64(41), Value::I64(1)], 0, 1).unwrap();
    assert!(matches!(resumed, ExecOutcome::Returned(Some(Value::I64(41)))));
}

#[test]
fn entry_and_partial_resume_agree_on_conditional_tails() {
    use crate::exec::stack::stack_tests::test_function;

    let ctx = VmContext::new();
    let mut f = test_function("T.Choose", &["bool", "long"], vec![]);
    f.ret_type = "long".into();
    let mut first = block("first");
    first.instructions.push(Instruction::ConstI64 { dst: 1, val: 7 });
    first.terminator = Terminator::BrCond {
        cond: 0,
        true_label: "yes".into(),
        false_label: "no".into(),
    };
    let mut yes = block("yes");
    yes.terminator = Terminator::Ret { reg: Some(1) };
    let mut no = block("no");
    no.terminator = Terminator::Throw { reg: 1 };
    f.blocks = vec![first, yes, no];
    f.prepare();
    let m = module("T", vec![f]);
    let func = &m.functions[0];

    for resume in [false, true] {
        let run = |cond| {
            let args = [cond, Value::I64(42)];
            if resume {
                resume_at(&ctx, &m, func, &args, 0, 1)
            } else {
                invoke(&ctx, &m, func, &args)
            }
        };
        let expected = if resume { 42 } else { 7 };
        assert!(matches!(run(Value::Bool(true)).unwrap(), ExecOutcome::Returned(Some(Value::I64(n))) if n == expected));
        assert!(matches!(run(Value::Bool(false)).unwrap(), ExecOutcome::Thrown(Value::I64(n)) if n == expected));
        assert!(run(Value::I64(0)).unwrap_err().to_string().contains("BrCond expects bool"));
    }
}

#[test]
fn ordered_comparisons_take_the_same_branch_for_u64_hints() {
    use crate::exec::stack::stack_tests::test_function;

    let make_fn = |hint: IrType| {
        let mut first = block("first");
        first.instructions.push(Instruction::Lt { dst: 2, a: 1, b: 0 });
        first.terminator = Terminator::BrCond {
            cond: 2,
            true_label: "high".into(),
            false_label: "low".into(),
        };
        let mut high = block("high");
        high.terminator = Terminator::Ret { reg: Some(2) };
        let mut f = test_function("T.High", &["ulong", "object"], vec![]);
        f.ret_type = "bool".into();
        f.blocks = vec![first, high, block("low")];
        f.reg_types = Box::new([IrType::U64, hint, IrType::Bool]);
        f.prepare();
        f
    };
    let ctx = VmContext::new();
    let m = module("T", vec![make_fn(IrType::I64), make_fn(IrType::F64)]);
    for (idx, peer) in [(0, Value::I64(1)), (1, Value::F64(1.0))] {
        let result = invoke(&ctx, &m, &m.functions[idx], &[Value::I64(-1), peer]).unwrap();
        assert!(matches!(result, ExecOutcome::Returned(Some(Value::Bool(true)))));
    }
}

#[test]
fn find_handler_skips_unresolved_try_end_in_baseline_engine() {
    let mut b0 = block("b0");
    b0.instructions.push(Instruction::ConstI64 { dst: 0, val: 99 });
    b0.terminator = Terminator::Throw { reg: 0 };
    let mut b1 = block("b1");
    b1.instructions.push(Instruction::ConstI64 { dst: 1, val: 111 });
    b1.terminator = Terminator::Ret { reg: Some(1) };
    let mut b2 = block("b2");
    b2.instructions.push(Instruction::ConstI64 { dst: 1, val: 222 });
    b2.terminator = Terminator::Ret { reg: Some(1) };

    let mut f = Function::new(crate::zpkg::ir::Function {
        name: "T.Handler".into(),
        param_count: 0,
        ret_type: "long".into(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![b0, b1, b2],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 4,
        cold: Some(Box::new(FunctionCold {
            exception_table: vec![
                ExceptionEntry {
                    try_start: "b0".into(),
                    try_end: "block_3".into(), // unresolved!
                    catch_label: "b1".into(),
                    catch_type: None,
                    catch_reg: 0,
                },
                ExceptionEntry {
                    try_start: "b0".into(),
                    try_end: "b1".into(),
                    catch_label: "b2".into(),
                    catch_type: None,
                    catch_reg: 0,
                },
            ]
            .into_boxed_slice(),
            ..Default::default()
        })),
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    });
    f.prepare();
    let m = module("T", vec![f]);
    let ctx = VmContext::new();
    let out = invoke(&ctx, &m, &m.functions[0], &[]).unwrap();
    assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(222)))));
}

#[test]
fn wide_frame_unwind_drops_gc_roots_before_pool_reuse() {
    let mut b = block("entry");
    b.instructions.push(Instruction::Copy { dst: 4095, src: 0 });
    b.terminator = Terminator::Throw { reg: 1 };
    let mut f = Function::new(crate::zpkg::ir::Function {
        name: "T.WideThrow".into(),
        param_count: 2,
        ret_type: "void".into(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![b],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 4096,
        cold: None,
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    });
    f.prepare();
    let m = module("T", vec![f]);
    let ctx = VmContext::new();
    let value = ctx.heap().alloc_array(vec![Value::I64(42)]);
    let weak = ctx.heap().make_weak(&value).unwrap();
    let out = invoke(&ctx, &m, &m.functions[0], &[value, Value::I64(7)]).unwrap();
    assert!(matches!(out, ExecOutcome::Thrown(Value::I64(7))));
    let _pause = crate::threads::safepoint::request_gc_pause(&ctx).unwrap();
    ctx.heap().collect_full();
    assert!(ctx.heap().upgrade_weak(&weak).is_none(), "unwound wide frame must not retain roots");
}

#[test]
fn dirty_bool_padding_bytes_ignored_in_field_set_and_logical_ops() {
    use crate::zpkg::ir::{FieldGetInsn, FieldSetInsn};

    let ctx = VmContext::new();
    let mut field_index = NameIndex::new();
    field_index.insert("Flag".into(), 0);
    let td = Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: "FlagBox".into(),
        base_name: None,
        fields: vec![FieldSlot {
            name: "Flag".into(),
            type_tag: "bool".into(),
            visibility: 0,
        }],
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: None,
        id: TypeId(7001),
    });
    let obj = ctx.heap().alloc_object(td, vec![Value::Bool(false)], NativeData::None);

    // Warm FieldIc with true, then write a Value::Bool(false) whose upper 7 payload
    // bytes are non-zero (matching Rust `#[repr(C, u8)]` Value::Bool padding after slot reuse).
    let f = func(
        "T.BoolOps",
        2,
        vec![
            Instruction::FieldSet(Box::new(FieldSetInsn {
                obj: 0,
                field_name: "Flag".into(),
                val: 1,
            })),
            Instruction::FieldGet(Box::new(FieldGetInsn {
                dst: 2,
                obj: 0,
                field_name: "Flag".into(),
            })),
            Instruction::ConstBool { dst: 3, val: true },
            Instruction::And { dst: 4, a: 1, b: 3 },
            Instruction::ConstBool { dst: 5, val: false },
            Instruction::Or { dst: 6, a: 1, b: 5 },
            Instruction::Or { dst: 7, a: 2, b: 4 },
            Instruction::Or { dst: 8, a: 7, b: 6 },
        ],
        Some(8),
    );
    let m = module("T", vec![f]);
    let func = &m.functions[0];

    // First call populates FieldIc with Flag = true.
    let first = invoke(&ctx, &m, func, &[obj, Value::Bool(true)]).unwrap();
    assert!(matches!(first, ExecOutcome::Returned(Some(Value::Bool(true)))));

    // Construct a Value::Bool(false) with dirty upper padding bytes (0xDEAD_BEEF_CAFE_BA00).
    let dirty_false: Value = unsafe {
        let raw = z42_abi::types::AbiValue {
            tag: z42_abi::types::value_tag::BOOL,
            _pad: [0; 7],
            payload: 0xDEAD_BEEF_CAFE_BA00,
        };
        std::mem::transmute(raw)
    };
    assert_eq!(dirty_false, Value::Bool(false));

    let second = invoke(&ctx, &m, func, &[obj, dirty_false]).unwrap();
    assert!(
        matches!(second, ExecOutcome::Returned(Some(Value::Bool(false)))),
        "dirty upper padding bytes in Value::Bool(false) must not flip FieldSet / And / Or to true, got {second:?}"
    );
}

#[test]
fn fused_array_get_i32_fast_and_cold_fallbacks_match_semantics() {
    use crate::object::ArrayObject;

    // Function: (arr: r0, idx: r1, acc: r2, key: r3) -> int
    //   b0: c0 = 0; t0 = arr[idx]; if (t0 > c0) -> b1 else b2     (ArrayGetI32CmpImmJump)
    //   b1: t1 = arr[idx]; acc = acc + t1; t2 = arr[idx]; if (t2 < key) -> b2 else b3
    //       (ArrayGetI32AddI64 + ArrayGetI32CmpJump)
    //   b2: ret acc
    //   b3: c100 = 100; acc = acc + c100; ret acc
    let mut b0 = block("b0");
    b0.instructions.push(Instruction::ConstI32 { dst: 4, val: 0 });
    b0.instructions.push(Instruction::ArrayGet {
        dst: 5,
        arr: 0,
        idx: 1,
    });
    b0.instructions.push(Instruction::Gt { dst: 6, a: 5, b: 4 });
    b0.terminator = Terminator::BrCond {
        cond: 6,
        true_label: "b1".into(),
        false_label: "b2".into(),
    };

    let mut b1 = block("b1");
    b1.instructions.push(Instruction::ArrayGet {
        dst: 7,
        arr: 0,
        idx: 1,
    });
    b1.instructions.push(Instruction::Add { dst: 2, a: 2, b: 7 });
    b1.instructions.push(Instruction::ArrayGet {
        dst: 8,
        arr: 0,
        idx: 1,
    });
    b1.instructions.push(Instruction::Lt { dst: 9, a: 8, b: 3 });
    b1.terminator = Terminator::BrCond {
        cond: 9,
        true_label: "b2".into(),
        false_label: "b3".into(),
    };

    let mut b2 = block("b2");
    b2.terminator = Terminator::Ret { reg: Some(2) };

    let mut b3 = block("b3");
    b3.instructions.push(Instruction::ConstI32 { dst: 10, val: 100 });
    b3.instructions.push(Instruction::Add { dst: 2, a: 2, b: 10 });
    b3.terminator = Terminator::Ret { reg: Some(2) };

    let mut f = Function::new(crate::zpkg::ir::Function {
        name: "T.FusedArrayGet".into(),
        param_count: 4,
        ret_type: "int".into(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![b0, b1, b2, b3],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 11,
        cold: None,
        reg_types: Box::new([
            IrType::Ref,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::Bool,
            IrType::I32,
            IrType::I32,
            IrType::Bool,
            IrType::I32,
        ]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    });
    f.prepare();
    let m = module("T", vec![f]);
    let ctx = VmContext::new();

    // 1. Fast path on packed i32[]: positive < key -> acc + elem; positive >= key -> acc + elem + 100; non-positive -> acc.
    let arr_i32 = ArrayObject::alloc_typed(
        ctx.heap(),
        "int",
        vec![Value::I64(7), Value::I64(20), Value::I64(-3)],
    );
    let out0 = invoke(&ctx, &m, &m.functions[0], &[arr_i32, Value::I64(0), Value::I64(10), Value::I64(15)]).unwrap();
    assert!(matches!(out0, ExecOutcome::Returned(Some(Value::I64(17)))));
    let out1 = invoke(&ctx, &m, &m.functions[0], &[arr_i32, Value::I64(1), Value::I64(10), Value::I64(15)]).unwrap();
    assert!(matches!(out1, ExecOutcome::Returned(Some(Value::I64(130)))));
    let out2 = invoke(&ctx, &m, &m.functions[0], &[arr_i32, Value::I64(2), Value::I64(10), Value::I64(15)]).unwrap();
    assert!(matches!(out2, ExecOutcome::Returned(Some(Value::I64(10)))));

    // 2. Cold fallback on i64[] (non-i32 mode): must execute both instructions identically.
    let arr_i64 = ArrayObject::alloc_typed(
        ctx.heap(),
        "long",
        vec![Value::I64(7), Value::I64(20)],
    );
    let out_i64 = invoke(&ctx, &m, &m.functions[0], &[arr_i64, Value::I64(1), Value::I64(10), Value::I64(15)]).unwrap();
    assert!(matches!(out_i64, ExecOutcome::Returned(Some(Value::I64(130)))));

    // 3. Cold fallback on out-of-bounds index and null receiver: must throw cleanly.
    let err_oob = invoke(&ctx, &m, &m.functions[0], &[arr_i32, Value::I64(9), Value::I64(0), Value::I64(15)])
        .expect_err("OOB fused ArrayGetI32 must throw");
    assert!(err_oob.to_string().contains("IndexOutOfRangeException"), "unexpected error: {err_oob}");
    let err_null = invoke(&ctx, &m, &m.functions[0], &[Value::Null, Value::I64(0), Value::I64(0), Value::I64(15)])
        .expect_err("null receiver fused ArrayGetI32 must throw");
    assert!(err_null.to_string().contains("NullReferenceException"), "unexpected error: {err_null}");
}


