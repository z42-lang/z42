//! Native field IC: each case compiles a small function with the real translator, runs it
//! natively (and, for values, on the interpreter), and checks which accesses left the native path
//! through `z42_jit::test_hooks::field_helper_calls()`.

use super::test_support::{
    call_fn, default_config, install, install_with_threshold, invoke_baseline, is_compiled,
    resolve_id,
};
use crate::exec::outcome::ExecOutcome;
use crate::gc::{GcMode, PROMOTION_THRESHOLD};
use crate::metadata::{Function, Module};
use crate::object::tokens::TypeId;
use crate::object::{
    FieldAccess, NativeData, ObjectLayout, TypeDesc, TypeDescCold, Value, STRUCT_LEAF_GCREF,
    STRUCT_LEAF_PRIM, TAG_I32, TAG_I64, TAG_OBJECT,
};
use crate::vm::VmContext;
use crate::zpkg::ir::ExecMode;
use crate::zpkg::ir::{BasicBlock, FieldGetInsn, FieldSetInsn, Instruction, Terminator};
use crate::zpkg::IrType;
use std::sync::Arc;
use z42_jit::test_hooks::{call_helper_hits, field_helper_calls};

#[derive(Clone, Copy)]
enum F {
    I64,
    I32,
    Ref,
}

/// A class whose fields sit in 8 B slots in the given order, under TypeId `id`.
fn class(name: &str, id: u32, fields: &[(&str, F)]) -> Arc<TypeDesc> {
    let n = fields.len();
    let offs: Vec<u32> = (0..n as u32).map(|i| i * 8).collect();
    let access: Vec<FieldAccess> = fields
        .iter()
        .zip(&offs)
        .map(|((_, f), &o)| match f {
            F::I64 => FieldAccess::prim(o, 8, TAG_I64),
            F::I32 => FieldAccess::prim(o, 4, TAG_I32),
            F::Ref => FieldAccess::ref_word(o, TAG_OBJECT),
        })
        .collect();
    let layout = Arc::new(ObjectLayout {
        size: n * 8,
        field_offsets: offs.clone().into(),
        field_sizes: fields.iter().map(|(_, f)| if matches!(f, F::I32) { 4 } else { 8 }).collect(),
        field_kinds: fields
            .iter()
            .map(|(_, f)| if matches!(f, F::Ref) { STRUCT_LEAF_GCREF } else { STRUCT_LEAF_PRIM })
            .collect(),
        ref_cells: fields
            .iter()
            .zip(&offs)
            .filter(|((_, f), _)| matches!(f, F::Ref))
            .map(|(_, &o)| o)
            .collect(),
        union_refs: Box::new([]),
        tparam_cells: Box::new([]),
        field_access: access.into(),
    });
    let mut field_index = crate::zpkg::NameIndex::new();
    for (i, (fname, _)) in fields.iter().enumerate() {
        field_index.insert(fname.to_string(), i);
    }
    Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: name.into(),
        base_name: None,
        fields: Vec::new(),
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: Some(Box::new(TypeDescCold {
            composed_object_layout: Some(layout),
            ..Default::default()
        })),
        id: TypeId(id),
    })
}

fn new_obj(vm: &VmContext, td: &Arc<TypeDesc>, n: usize) -> Value {
    vm.heap().alloc_object(Arc::clone(td), vec![Value::Null; n], NativeData::None)
}

fn func(name: &str, params: usize, regs: &[IrType], blocks: Vec<BasicBlock>) -> Function {
    let block_index = blocks.iter().enumerate().map(|(i, b)| (b.label.as_ref().to_owned(), i)).collect();
    Function::new(crate::zpkg::ir::Function {
        name: name.into(),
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

fn block(label: &str, instructions: Vec<Instruction>, terminator: Terminator) -> BasicBlock {
    BasicBlock { label: label.to_owned().into(), instructions, terminator }
}
fn ret(r: u32) -> Terminator {
    Terminator::Ret { reg: Some(r) }
}
fn br(l: &str) -> Terminator {
    Terminator::Br { label: l.to_owned().into() }
}
fn get(dst: u32, obj: u32, f: &str) -> Instruction {
    Instruction::FieldGet(Box::new(FieldGetInsn { dst, obj, field_name: f.into() }))
}
fn set(obj: u32, f: &str, val: u32) -> Instruction {
    Instruction::FieldSet(Box::new(FieldSetInsn { obj, field_name: f.into(), val }))
}

fn module(functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "T".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    )
}

/// A compiled function plus its VM and module; `run` returns (result, helper calls during the run).
struct Jitted<'m> {
    vm: &'m VmContext,
    module: &'m Module,
    idx: usize,
}

impl<'m> Jitted<'m> {
    fn new(vm: &'m VmContext, m: &'m Module, idx: usize) -> Jitted<'m> {
        crate::metadata::resolve::resolve_function_tokens(&m.functions[idx], m, &vm.resolve_services());
        install(vm, m, default_config()).expect("install");
        assert!(resolve_id(vm, idx), "compile");
        Jitted { vm, module: m, idx }
    }

    fn run(&self, args: &[Value]) -> (Result<Value, String>, usize) {
        let before = field_helper_calls();
        let out = match call_fn(self.vm, self.module, &self.module.functions[self.idx], args) {
            Ok(ExecOutcome::Returned(v)) => Ok(v.unwrap_or(Value::Null)),
            Ok(ExecOutcome::Thrown(exc)) => Err(format!("{exc:?}")),
            Ok(ExecOutcome::Suspended) => Err("unexpected suspend".into()),
            Err(e) => Err(format!("{e}")),
        };
        (out, field_helper_calls() - before)
    }

    /// Run expecting no helper call. A reference store also leaves the native path while any heap
    /// of the process is marking (the SATB gate is process-wide, and other tests' heaps collect
    /// concurrently), so a run that overlapped a mark is retried.
    fn run_native(&self, args: &[Value]) -> Result<Value, String> {
        for _ in 0..1000 {
            let marking_before = crate::gc::satb::marking_any();
            let (out, n) = self.run(args);
            if n == 0 {
                return out;
            }
            assert!(
                marking_before || crate::gc::satb::marking_any(),
                "left the native path {n}× with no mark running"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("a mark kept running for a second");
    }
}

fn interp(m: &Module, idx: usize, args: &[Value]) -> Value {
    let vm = VmContext::new();
    match invoke_baseline(&vm, m, &m.functions[idx], args) {
        Ok(ExecOutcome::Returned(v)) => v.unwrap_or(Value::Null),
        other => panic!("interp: {other:?}"),
    }
}

// ── IC hit / miss ────────────────────────────────────────────────────────────

/// `o.n = v; return o.n` with an `int` and a `long` field.
fn set_get(field: &str, ty: IrType) -> Module {
    module(vec![func(
        "T.SetGet",
        2,
        &[IrType::Ref, ty, ty],
        vec![block("entry", vec![set(0, field, 1), get(2, 0, field)], ret(2))],
    )])
}

#[test]
fn primitive_get_and_set_go_native_once_the_ic_is_warm() {
    let a = class("A", 0x7100_0001, &[("n", F::I32), ("l", F::I64)]);
    for (field, ty) in [("n", IrType::I32), ("l", IrType::I64)] {
        let vm = VmContext::new();
        let mut m = set_get(field, ty);
        m.functions[0].name = format!("T.SetGet_{field}");
        let j = Jitted::new(&vm, &m, 0);
        let o = new_obj(&vm, &a, 2);
        assert_eq!(j.run(&[o, Value::I64(-5)]), (Ok(Value::I64(-5)), 2), "{field}: cold");
        assert_eq!(j.run(&[o, Value::I64(7)]), (Ok(Value::I64(7)), 0), "{field}: warm");
        assert_eq!(interp(&m, 0, &[new_obj(&vm, &a, 2), Value::I64(7)]), Value::I64(7));
    }
}

#[test]
fn direct_reader_warms_before_getter_compilation_and_rechecks_its_guards() {
    use crate::zpkg::ir::CallInsn;
    use crate::{loader::ZpkgCandidate, pal::fs::MemoryFs};

    let vfs = Arc::new(MemoryFs::new());
    let package = include_bytes!(
        "../../../../compiler/z42.package/tests/fixtures/zpkg-format/packed-minimal/source.zpkg"
    );
    let names = ["first.zpkg", "second.zpkg"];
    for name in names {
        vfs.mount(name, package.to_vec());
    }
    let install_packages = |vm: &VmContext| {
        let declared = names
            .into_iter()
            .map(|name| {
                (
                    name.to_owned(),
                    ZpkgCandidate {
                        file_path: name.into(),
                        namespaces: vec!["Demo.Minimal".into()],
                    },
                )
            })
            .collect();
        vm.loader().install_lazy_loader_with_deps(Vec::new(), 0, declared, Vec::new());
    };

    let mut getter = func(
        "T.Read",
        1,
        &[IrType::Ref, IrType::I64],
        vec![block("entry", vec![get(1, 0, "n")], ret(1))],
    );
    getter.is_static = false;
    let m = module(vec![
        func(
            "T.Call",
            1,
            &[IrType::Ref, IrType::I64],
            vec![block(
                "entry",
                vec![Instruction::Call(Box::new(CallInsn {
                    dst: 1,
                    func: "T.Read".into(),
                    args: Box::new([0]),
                    method_type_args: Box::new([]),
                }))],
                ret(1),
            )],
        ),
        getter,
    ]);
    let vm = VmContext::with_vfs(vfs.clone());
    install_with_threshold(&vm, &m, 1);
    crate::metadata::resolve::resolve_function_tokens(&m.functions[0], &m, &vm.resolve_services());
    assert!(m.functions[1].resolved.get().is_none(), "getter starts without tokens");
    assert!(resolve_id(&vm, 0), "compile caller");
    let j = Jitted { vm: &vm, module: &m, idx: 0 };
    assert!(!is_compiled(&vm, 1), "getter is still cold");

    let a = class("A", 0x7100_0011, &[("n", F::I64), ("m", F::I64)]);
    let b = class("B", 0x7100_0012, &[("m", F::I64), ("n", F::I64)]);
    let (oa, ob) = (new_obj(&vm, &a, 2), new_obj(&vm, &b, 2));
    crate::exec::ops::object::field_set(&vm, &oa, "n", &Value::I64(7), None).unwrap();
    crate::exec::ops::object::field_set(&vm, &ob, "n", &Value::I64(13), None).unwrap();
    let run = |value| {
        let before = call_helper_hits();
        let result = j.run(&[value]).0;
        (result, call_helper_hits() - before)
    };

    assert_eq!(run(oa), (Ok(Value::I64(7)), 1), "cold call warms the cache");
    assert_eq!(run(oa), (Ok(Value::I64(7)), 0), "warm call reads n natively");
    assert_eq!(run(ob), (Ok(Value::I64(13)), 1), "different layout falls back");
    let (error, calls) = run(Value::Null);
    assert!(error.is_err());
    assert_eq!(calls, 1);

    let cctors = &vm.core().runtime().cctors;
    let epoch = cctors.barrier_epoch();
    cctors.register("Other.Type", "Other.Type..cctor");
    assert_ne!(epoch, cctors.barrier_epoch());
    assert_eq!(run(oa), (Ok(Value::I64(7)), 1), "new epoch falls back");

    assert_eq!(run(oa), (Ok(Value::I64(7)), 0), "the helper settled the new epoch");
    cctors.finish("Other.Type", None);
    assert_eq!(run(oa), (Ok(Value::I64(7)), 0), "unrelated successful init keeps the proof valid");
    let other = VmContext::with_vfs(vfs);
    install_packages(&other);
    other.loader().force_load_all_packages();
    let ambiguous_type = crate::exec::symbol_resolution::ambiguous_type_exception;
    assert!(ambiguous_type(&other, &m, "Demo.Minimal.Greeter").is_some());
    assert!(ambiguous_type(&vm, &m, "Demo.Minimal.Greeter").is_none());
    assert_eq!(run(oa), (Ok(Value::I64(7)), 0), "another VM's collision leaves this call native");

    install_packages(&vm);
    vm.loader().force_load_all_packages();
    assert!(ambiguous_type(&vm, &m, "Demo.Minimal.Greeter").is_some());
    assert_eq!(run(oa), (Ok(Value::I64(7)), 1), "a collision in this VM leaves the native path");
    let core = vm.core_arc();
    let guard = vm.funcs().symbol_ambiguity_ptr() as usize;
    std::thread::spawn(move || {
        let worker = VmContext::new_with_core(core);
        assert_eq!(worker.funcs().symbol_ambiguity_ptr() as usize, guard);
    })
    .join()
    .unwrap();
}

#[test]
fn reference_get_and_set_go_native_and_decode_like_the_interpreter() {
    let vm = VmContext::new();
    let a = class("A", 0x7100_0002, &[("n", F::I64), ("s", F::Ref)]);
    let m = set_get("s", IrType::Ref);
    let j = Jitted::new(&vm, &m, 0);
    let o = new_obj(&vm, &a, 2);
    let child = new_obj(&vm, &a, 2);
    assert_eq!(j.run(&[o, child]).1, 2, "cold");
    for v in [child, Value::Str("hi".into()), Value::Null] {
        assert_eq!(j.run_native(&[o, v]), Ok(v), "{v:?}: native both ways");
    }
    assert_eq!(j.run(&[o, Value::I64(9)]), (Ok(Value::I64(9)), 2));
}

#[test]
fn polymorphic_receivers_hit_four_slot_native_pic_and_evict_cleanly() {
    let vm = VmContext::new();
    let a = class("A", 0x7100_0003, &[("n", F::I64), ("m", F::I64)]);
    let b = class("B", 0x7100_0004, &[("m", F::I64), ("x", F::I64), ("n", F::I64)]);
    let c = class("C", 0x7100_0021, &[("x", F::I64), ("n", F::I64)]);
    let d = class("D", 0x7100_0022, &[("m", F::I64), ("x", F::I64), ("y", F::I64), ("n", F::I64)]);
    let e = class("E", 0x7100_0023, &[("n", F::I64)]);
    let m = set_get("n", IrType::I64);
    let j = Jitted::new(&vm, &m, 0);
    let oa = new_obj(&vm, &a, 2);
    let ob = new_obj(&vm, &b, 3);
    let oc = new_obj(&vm, &c, 2);
    let od = new_obj(&vm, &d, 4);
    let oe = new_obj(&vm, &e, 1);

    // Warm all 4 PIC slots (2 helper calls per new class: FieldSet + FieldGet).
    for (idx, (obj, val)) in [(oa, 1), (ob, 3), (oc, 5), (od, 7)].into_iter().enumerate() {
        assert_eq!(j.run(&[obj, Value::I64(val)]), (Ok(Value::I64(val)), 2), "cold slot {idx}");
    }
    // All 4 distinct layouts now hit natively with zero helper calls.
    for (idx, (obj, val)) in [(oa, 11), (ob, 13), (oc, 15), (od, 17)].into_iter().enumerate() {
        assert_eq!(j.run(&[obj, Value::I64(val)]), (Ok(Value::I64(val)), 0), "warm slot {idx}");
    }
    let Value::Object(rb) = ob else { unreachable!() };
    assert_eq!(rb.borrow().field_value(2), Value::I64(13), "B.n is its third cell");
    assert_eq!(rb.borrow().field_value(0), Value::I64(0), "B.m untouched");
    // 5th class triggers round-robin eviction into slot 0, then hits natively on repeat.
    assert_eq!(j.run(&[oe, Value::I64(19)]), (Ok(Value::I64(19)), 2), "5th class cold");
    assert_eq!(j.run(&[oe, Value::I64(21)]), (Ok(Value::I64(21)), 0), "5th class warm");
}

#[test]
fn direct_ref_and_str_field_getters_go_native_once_warm() {
    use crate::zpkg::ir::CallInsn;

    for (name, ty) in [("Ref", IrType::Ref), ("Str", IrType::Str)] {
        let mut getter = func(
            &format!("T.Read{name}"),
            1,
            &[IrType::Ref, ty],
            vec![block("entry", vec![get(1, 0, "f")], ret(1))],
        );
        getter.is_static = false;
        let m = module(vec![
            func(
                &format!("T.Call{name}"),
                1,
                &[IrType::Ref, ty],
                vec![block(
                    "entry",
                    vec![Instruction::Call(Box::new(CallInsn {
                        dst: 1,
                        func: format!("T.Read{name}").into(),
                        args: Box::new([0]),
                        method_type_args: Box::new([]),
                    }))],
                    ret(1),
                )],
            ),
            getter,
        ]);
        let vm = VmContext::new();
        install_with_threshold(&vm, &m, 1);
        crate::metadata::resolve::resolve_function_tokens(&m.functions[0], &m, &vm.resolve_services());
        assert!(resolve_id(&vm, 0), "compile caller");
        let j = Jitted { vm: &vm, module: &m, idx: 0 };

        let a = class("A", 0x7100_0031, &[("pad", F::I64), ("f", F::Ref)]);
        let oa = new_obj(&vm, &a, 2);
        let expected = if matches!(ty, IrType::Str) {
            Value::Str(vm.heap().alloc_str("hello"))
        } else {
            new_obj(&vm, &a, 2)
        };
        crate::exec::ops::object::field_set(&vm, &oa, "f", &expected, None).unwrap();

        let run = |v| {
            let before = call_helper_hits();
            let result = j.run(&[v]).0;
            (result, call_helper_hits() - before)
        };
        assert_eq!(run(oa), (Ok(expected), 1), "{name}: cold warms direct reader");
        assert_eq!(run(oa), (Ok(expected), 0), "{name}: warm reads ref field natively");
        assert_eq!(interp(&m, 0, &[oa]), expected, "{name}: parity with interpreter");
    }
}

#[test]
fn null_receiver_throws_the_interpreter_text() {
    let vm = VmContext::new();
    let a = class("A", 0x7100_0005, &[("n", F::I64)]);
    let m = module(vec![func(
        "T.Get",
        1,
        &[IrType::Ref, IrType::I64],
        vec![block("entry", vec![get(1, 0, "n")], ret(1))],
    )]);
    let j = Jitted::new(&vm, &m, 0);
    assert_eq!(j.run(&[new_obj(&vm, &a, 1)]).1, 1);
    let (out, helpers) = j.run(&[Value::Null]);
    assert_eq!(helpers, 1, "null leaves the native path");
    let err = out.unwrap_err();
    assert!(err.contains("cannot read field `n` of a null reference"), "{err}");
}

#[test]
fn a_register_typed_unlike_the_field_never_takes_the_native_path() {
    let vm = VmContext::new();
    let a = class("A", 0x7100_0006, &[("n", F::I64)]);
    let m = module(vec![func(
        "T.Get",
        1,
        &[IrType::Ref, IrType::I32],
        vec![block("entry", vec![get(1, 0, "n")], ret(1))],
    )]);
    let j = Jitted::new(&vm, &m, 0);
    let o = new_obj(&vm, &a, 1);
    let Value::Object(r) = o else { unreachable!() };
    r.borrow().set_field_value(0, &Value::I64(1 << 40));
    for _ in 0..2 {
        assert_eq!(j.run(&[o]), (Ok(Value::I64(1 << 40)), 1));
    }
}

// ── hoisting ────────────────────────────────────────────────────────────────

/// `sum = 0; for (i = 0; i < n; i++) sum += o.v;` — `o` is never written: hoisted.
fn sum_loop() -> Module {
    use IrType::*;
    module(vec![func(
        "T.Sum",
        2,
        &[Ref, I64, I64, I64, I64, Bool, I64],
        vec![
            block(
                "entry",
                vec![
                    Instruction::ConstI64 { dst: 2, val: 0 },
                    Instruction::ConstI64 { dst: 3, val: 0 },
                    Instruction::ConstI64 { dst: 6, val: 1 },
                ],
                br("head"),
            ),
            block(
                "head",
                vec![Instruction::Lt { dst: 5, a: 2, b: 1 }],
                Terminator::BrCond {
                    cond: 5,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            ),
            block(
                "body",
                vec![
                    get(4, 0, "v"),
                    Instruction::Add { dst: 3, a: 3, b: 4 },
                    Instruction::Add { dst: 2, a: 2, b: 6 },
                ],
                br("head"),
            ),
            block("exit", vec![], ret(3)),
        ],
    )])
}

#[test]
fn a_loop_over_an_unwritten_receiver_hoists_the_guard() {
    let vm = VmContext::new();
    let a = class("A", 0x7100_0007, &[("x", F::I64), ("v", F::I64)]);
    let m = sum_loop();
    let j = Jitted::new(&vm, &m, 0);
    let o = new_obj(&vm, &a, 2);
    let Value::Object(r) = o else { unreachable!() };
    r.borrow().set_field_value(1, &Value::I64(3));
    assert_eq!(j.run(&[o, Value::I64(100)]), (Ok(Value::I64(300)), 1));
    assert_eq!(j.run(&[o, Value::I64(100)]), (Ok(Value::I64(300)), 0));
    assert_eq!(interp(&m, 0, &[o, Value::I64(100)]), Value::I64(300));
    let b = class("B", 0x7100_0008, &[("v", F::I64)]);
    let ob = new_obj(&vm, &b, 1);
    let Value::Object(rb) = ob else { unreachable!() };
    rb.borrow().set_field_value(0, &Value::I64(2));
    // Cold `ob` warms slot 1 on iteration 0; iterations 1..9 hit PIC slot 1 natively.
    assert_eq!(j.run(&[ob, Value::I64(10)]), (Ok(Value::I64(20)), 1));
    // Warm `ob` hits slot 1 at the hoisted entry guard too.
    assert_eq!(j.run(&[ob, Value::I64(10)]), (Ok(Value::I64(20)), 0));
}

#[test]
fn a_receiver_reassigned_in_the_loop_is_guarded_per_access() {
    use IrType::*;
    let m = module(vec![func(
        "T.Walk",
        1,
        &[Ref, I64, I64, Bool, Ref],
        vec![
            block(
                "entry",
                vec![
                    Instruction::ConstI64 { dst: 1, val: 0 },
                    Instruction::ConstNull { dst: 4 },
                ],
                br("head"),
            ),
            block(
                "head",
                vec![Instruction::Eq { dst: 3, a: 0, b: 4 }],
                Terminator::BrCond {
                    cond: 3,
                    true_label: "exit".into(),
                    false_label: "body".into(),
                },
            ),
            block(
                "body",
                vec![
                    get(2, 0, "v"),
                    Instruction::Add { dst: 1, a: 1, b: 2 },
                    get(0, 0, "next"),
                ],
                br("head"),
            ),
            block("exit", vec![], ret(1)),
        ],
    )]);
    let vm = VmContext::new();
    let a = class("A", 0x7100_0009, &[("v", F::I64), ("next", F::Ref)]);
    let b = class("B", 0x7100_000A, &[("next", F::Ref), ("pad", F::I64), ("v", F::I64)]);
    let nodes = [
        new_obj(&vm, &a, 2),
        new_obj(&vm, &b, 3),
        new_obj(&vm, &a, 2),
        new_obj(&vm, &b, 3),
    ];
    for (i, (n, v)) in nodes.iter().zip([1, 10, 100, 1000]).enumerate() {
        let Value::Object(r) = n else { unreachable!() };
        let (vslot, nslot) = if i % 2 == 0 { (0, 1) } else { (2, 0) };
        r.borrow().set_field_value(vslot, &Value::I64(v));
        if let Some(next) = nodes.get(i + 1) {
            r.borrow().set_field_value(nslot, next);
        }
    }
    let j = Jitted::new(&vm, &m, 0);
    assert_eq!(j.run(&[nodes[0]]).0, Ok(Value::I64(1111)));
    // Both A (slot 0) and B (slot 1) are resident in the 4-slot PIC: 0 helper calls.
    assert_eq!(j.run(&[nodes[0]]), (Ok(Value::I64(1111)), 0));
    assert_eq!(interp(&m, 0, &[nodes[0]]), Value::I64(1111));
}

// ── write barrier on native reference stores ────────────────────────────────

fn store_fn() -> Module {
    module(vec![func(
        "T.Store",
        2,
        &[IrType::Ref, IrType::Ref],
        vec![block("entry", vec![set(0, "o", 1)], ret(1))],
    )])
}

fn age_old(v: &Value) {
    let Value::Object(r) = v else { unreachable!() };
    r.var_ref().raise_gen_age_to(PROMOTION_THRESHOLD);
}
fn remembered(v: &Value) -> bool {
    let Value::Object(r) = v else { unreachable!() };
    r.var_ref().is_remembered()
}
fn alive(v: &Value) -> bool {
    let Value::Object(r) = v else { unreachable!() };
    r.var_ref().is_live()
}

#[test]
fn an_old_to_young_edge_stored_natively_survives_a_minor() {
    let vm = VmContext::new();
    vm.heap().set_mode(GcMode::GenerationalMarkSweep);
    let a = class("A", 0x7100_000B, &[("o", F::Ref), ("n", F::I64)]);
    let m = store_fn();
    let j = Jitted::new(&vm, &m, 0);

    let owner = new_obj(&vm, &a, 2);
    assert_eq!(j.run(&[owner, new_obj(&vm, &a, 2)]).1, 1);
    j.run_native(&[owner, new_obj(&vm, &a, 2)]).expect("young owner: native");

    age_old(&owner);
    assert!(!remembered(&owner));
    assert_eq!(j.run(&[owner, new_obj(&vm, &a, 2)]).1, 1, "barrier needed → helper");
    assert!(remembered(&owner));
    let child = new_obj(&vm, &a, 2);
    j.run_native(&[owner, child]).expect("remembered owner: native");
    vm.heap().force_collect();
    assert!(alive(&child), "the young child stored natively must survive the minor");
    let Value::Object(r) = owner else { unreachable!() };
    assert_eq!(r.borrow().field_value(0), child);
}

#[test]
fn an_old_value_into_an_old_owner_needs_no_barrier() {
    let vm = VmContext::new();
    vm.heap().set_mode(GcMode::GenerationalMarkSweep);
    let a = class("A", 0x7100_000C, &[("o", F::Ref)]);
    let m = store_fn();
    let j = Jitted::new(&vm, &m, 0);
    let (owner, old_child) = (new_obj(&vm, &a, 1), new_obj(&vm, &a, 1));
    let _ = j.run(&[owner, Value::Null]);
    age_old(&owner);
    age_old(&old_child);
    j.run_native(&[owner, old_child]).expect("old → old: native");
    j.run_native(&[owner, Value::Null]).expect("null: native");
    assert!(!remembered(&owner));
    assert_eq!(j.run(&[owner, Value::Str("young".into())]).1, 1);
    assert!(remembered(&owner));
}

#[test]
fn the_same_edge_without_a_barrier_is_lost() {
    let vm = VmContext::new();
    vm.heap().set_mode(GcMode::GenerationalMarkSweep);
    let a = class("A", 0x7100_000D, &[("o", F::Ref)]);
    let owner = new_obj(&vm, &a, 1);
    age_old(&owner);
    let child = new_obj(&vm, &a, 1);
    let Value::Object(r) = owner else { unreachable!() };
    r.borrow().set_ref_raw_for_test(0, &child);
    vm.heap().force_collect();
    assert!(!alive(&child), "control: an unrecorded old→young edge does not keep the child");
}

#[test]
fn a_running_mark_sends_reference_stores_to_the_helper() {
    let vm = VmContext::new();
    let a = class("A", 0x7100_000E, &[("o", F::Ref)]);
    let m = store_fn();
    let j = Jitted::new(&vm, &m, 0);
    let owner = new_obj(&vm, &a, 1);
    let _ = j.run(&[owner, Value::Null]);
    j.run_native(&[owner, Value::Null]).expect("native outside a mark");
    crate::gc::satb::begin_marking(u64::MAX - 7, 1);
    let under_mark = j.run(&[owner, Value::Null]).1;
    crate::gc::satb::end_marking(u64::MAX - 7);
    assert_eq!(under_mark, 1, "SATB must see the overwritten word");
}

// ── ref-receiver forwarding (ArrayGet(Ref) / FieldGet(Ref) -> FieldGet/Set) ─

#[test]
fn ref_array_get_forwards_receiver_to_field_get_and_field_set() {
    use IrType::*;
    // Hoisted loop: `for (i = 0; i < n; i++) { o = arr[i]; v = o.v; v = v + 1; o2 = arr[i]; o2.v = v; sum += v; }`
    let loop_m = module(vec![func(
        "T.ArrFieldLoop",
        2,
        &[Ref, I64, I64, I64, Ref, I64, I64, Bool, Ref],
        vec![
            block(
                "entry",
                vec![
                    Instruction::ConstI64 { dst: 2, val: 0 },
                    Instruction::ConstI64 { dst: 3, val: 0 },
                    Instruction::ConstI64 { dst: 6, val: 1 },
                ],
                br("head"),
            ),
            block(
                "head",
                vec![Instruction::Lt { dst: 7, a: 2, b: 1 }],
                Terminator::BrCond {
                    cond: 7,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            ),
            block(
                "body",
                vec![
                    Instruction::ArrayGet { dst: 4, arr: 0, idx: 2 },
                    get(5, 4, "v"),
                    Instruction::Add { dst: 5, a: 5, b: 6 },
                    Instruction::ArrayGet { dst: 8, arr: 0, idx: 2 },
                    set(8, "v", 5),
                    Instruction::Add { dst: 3, a: 3, b: 5 },
                    Instruction::Add { dst: 2, a: 2, b: 6 },
                ],
                br("head"),
            ),
            block("exit", vec![], ret(3)),
        ],
    )]);

    // Non-hoisted single read: `o = arr[idx]; return o.v;`
    let single_m = module(vec![func(
        "T.ArrFieldOnce",
        2,
        &[Ref, I64, Ref, I64],
        vec![block(
            "entry",
            vec![Instruction::ArrayGet { dst: 2, arr: 0, idx: 1 }, get(3, 2, "v")],
            ret(3),
        )],
    )]);

    let vm = VmContext::new();
    let a = class("A", 0x7100_0021, &[("v", F::I64)]);
    let make_nodes = |vals: &[i64]| -> Vec<Value> {
        vals.iter()
            .map(|&v| {
                let o = new_obj(&vm, &a, 1);
                let Value::Object(r) = o else { unreachable!() };
                r.borrow().set_field_value(0, &Value::I64(v));
                o
            })
            .collect()
    };

    let j_loop = Jitted::new(&vm, &loop_m, 0);

    // Typed Ref-only array (`ArrayMode::Ref`, stride 8) and untyped array (`ArrayMode::Mixed`, stride 16).
    let ref_arr = vm.heap().alloc_array_typed("A", make_nodes(&[10, 20, 30]));
    let mixed_arr = vm.heap().alloc_array(make_nodes(&[10, 20, 30]));

    // Cold run warms both field ICs (1 miss on FieldGet + 1 miss on FieldSet).
    assert_eq!(j_loop.run(&[ref_arr, Value::I64(3)]), (Ok(Value::I64(63)), 2));
    // Warm runs stay 100% native for both Ref-mode and Mixed-mode arrays.
    assert_eq!(j_loop.run(&[ref_arr, Value::I64(3)]), (Ok(Value::I64(66)), 0));
    assert_eq!(j_loop.run(&[mixed_arr, Value::I64(3)]), (Ok(Value::I64(63)), 0));
    assert_eq!(interp(&loop_m, 0, &[vm.heap().alloc_array_typed("A", make_nodes(&[10, 20, 30])), Value::I64(3)]), Value::I64(63));

    let null_arr = vm.heap().alloc_array_typed("A", vec![make_nodes(&[5])[0], Value::Null]);
    let (null_out, null_helpers) = j_loop.run(&[null_arr, Value::I64(2)]);
    assert_eq!(null_helpers, 1, "null array element must fall back to field helper");
    assert!(null_out.unwrap_err().contains("cannot read field `v` of a null reference"));

    // Non-hoisted path (separate VM so module `"T"` can be installed cleanly):
    let vm2 = VmContext::new();
    let make_nodes2 = |vals: &[i64]| -> Vec<Value> {
        vals.iter()
            .map(|&v| {
                let o = new_obj(&vm2, &a, 1);
                let Value::Object(r) = o else { unreachable!() };
                r.borrow().set_field_value(0, &Value::I64(v));
                o
            })
            .collect()
    };
    let ref_arr2 = vm2.heap().alloc_array_typed("A", make_nodes2(&[10, 20, 30]));
    let mixed_arr2 = vm2.heap().alloc_array(make_nodes2(&[10, 20, 30]));
    let j_single = Jitted::new(&vm2, &single_m, 0);
    assert_eq!(j_single.run(&[ref_arr2, Value::I64(1)]), (Ok(Value::I64(20)), 1));
    assert_eq!(j_single.run(&[ref_arr2, Value::I64(2)]), (Ok(Value::I64(30)), 0));
    assert_eq!(j_single.run(&[mixed_arr2, Value::I64(2)]), (Ok(Value::I64(30)), 0));
    assert_eq!(interp(&single_m, 0, &[ref_arr2, Value::I64(2)]), Value::I64(30));

    let (oob_out, _) = j_single.run(&[ref_arr2, Value::I64(9)]);
    assert!(oob_out.is_err(), "out-of-bounds index must still throw via helper");
}

#[test]
fn chained_ref_field_get_forwards_receiver_to_field_get() {
    use IrType::*;
    let m = module(vec![func(
        "T.ChainGet",
        1,
        &[Ref, Ref, I64],
        vec![block("entry", vec![get(1, 0, "child"), get(2, 1, "v")], ret(2))],
    )]);
    let vm = VmContext::new();
    let leaf_a = class("LeafA", 0x7100_0022, &[("v", F::I64)]);
    let leaf_b = class("LeafB", 0x7100_0023, &[("pad", F::I64), ("v", F::I64)]);
    let holder = class("Holder", 0x7100_0024, &[("child", F::Ref)]);

    let la = new_obj(&vm, &leaf_a, 1);
    let Value::Object(r_la) = la else { unreachable!() };
    r_la.borrow().set_field_value(0, &Value::I64(42));

    let lb = new_obj(&vm, &leaf_b, 2);
    let Value::Object(r_lb) = lb else { unreachable!() };
    r_lb.borrow().set_field_value(1, &Value::I64(99));

    let h_a = new_obj(&vm, &holder, 1);
    let Value::Object(r_ha) = h_a else { unreachable!() };
    r_ha.borrow().set_field_value(0, &la);

    let h_b = new_obj(&vm, &holder, 1);
    let Value::Object(r_hb) = h_b else { unreachable!() };
    r_hb.borrow().set_field_value(0, &lb);

    let h_null = new_obj(&vm, &holder, 1);

    let j = Jitted::new(&vm, &m, 0);
    assert_eq!(j.run(&[h_a]), (Ok(Value::I64(42)), 2), "cold warms both ICs");
    assert_eq!(j.run(&[h_a]), (Ok(Value::I64(42)), 0), "warm chained read is native");
    assert_eq!(interp(&m, 0, &[h_a]), Value::I64(42));

    // Different layout on the forwarded child takes the second IC slow path.
    assert_eq!(j.run(&[h_b]), (Ok(Value::I64(99)), 1));
    assert_eq!(interp(&m, 0, &[h_b]), Value::I64(99));

    // Null intermediate field falls back on the second FieldGet with exact error text.
    let (null_out, null_helpers) = j.run(&[h_null]);
    assert_eq!(null_helpers, 1);
    assert!(null_out.unwrap_err().contains("cannot read field `v` of a null reference"));
}

#[test]
fn unknown_typed_field_get_uses_inline_ref_ic_and_falls_back_for_prim() {
    use IrType::*;
    let m = module(vec![func(
        "T.UnknownGet",
        1,
        &[Ref, Unknown],
        vec![block("entry", vec![get(1, 0, "slot")], ret(1))],
    )]);
    let vm = VmContext::new();
    let ref_holder = class("RefHolder", 0x7100_0030, &[("slot", F::Ref)]);
    let prim_holder = class("PrimHolder", 0x7100_0031, &[("slot", F::I64)]);
    let payload_cls = class("Payload", 0x7100_0032, &[("x", F::I64)]);

    let p = new_obj(&vm, &payload_cls, 1);
    let h_ref = new_obj(&vm, &ref_holder, 1);
    let Value::Object(r_hr) = h_ref else { unreachable!() };
    r_hr.borrow().set_field_value(0, &p);

    let h_null = new_obj(&vm, &ref_holder, 1);

    let h_prim = new_obj(&vm, &prim_holder, 1);
    let Value::Object(r_hp) = h_prim else { unreachable!() };
    r_hp.borrow().set_field_value(0, &Value::I64(77));

    let j = Jitted::new(&vm, &m, 0);
    assert_eq!(j.run(&[h_ref]), (Ok(p), 1), "cold warms KIND_REF IC");
    assert_eq!(j.run(&[h_ref]), (Ok(p), 0), "warm Unknown ref read is native");
    assert_eq!(j.run(&[h_null]), (Ok(Value::Null), 0), "warm Unknown null read is native");
    assert_eq!(interp(&m, 0, &[h_ref]), p);
    assert_eq!(interp(&m, 0, &[h_null]), Value::Null);

    // Primitive cell under the same Unknown-typed site misses KIND_REF guard and falls back.
    assert_eq!(j.run(&[h_prim]), (Ok(Value::I64(77)), 1));
    assert_eq!(interp(&m, 0, &[h_prim]), Value::I64(77));
}

