//! Dynamic-site guard-inlining tests: hand-built IR with an EMPTY `reg_types`,
//! so every Add/Eq/… site is dynamically typed and goes through the runtime-tag
//! guards or falls to the fat helper. Each case asserts the JIT and the interpreter agree.

use super::test_support::{
    call_fn, default_config, install, invoke_baseline, resolve_id, thread_handle,
};
use crate::exec::outcome::ExecOutcome;
use crate::exec::services::{abi_to_val, val_to_abi};
use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;
use crate::zpkg::ir::ExecMode;
use crate::zpkg::ir::{BasicBlock, Instruction, Terminator};
use z42_jit::test_hooks::helpers::TestFrame;

fn func(name: &str, instructions: Vec<Instruction>, ret: u32) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: 0,
        ret_type: "object".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions,
            terminator: Terminator::Ret { reg: Some(ret) },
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

fn module_of(strings: &[&str], functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "M".into(),
            string_pool: strings.iter().map(|s| s.to_string()).collect(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    )
}

fn dummy_module() -> Module {
    module_of(&[], vec![func("dummy", vec![Instruction::ConstNull { dst: 0 }], 0)])
}

fn frame_with(len: usize, init: &[Value]) -> TestFrame {
    let abi: Vec<_> = init.iter().copied().map(val_to_abi).collect();
    TestFrame::new(len, &abi)
}

fn interp(vm: &VmContext, m: &Module, name: &str) -> Value {
    let idx = m.func_index[name];
    match invoke_baseline(vm, m, &m.functions[idx], &[]).expect("runs") {
        ExecOutcome::Returned(v) => v.unwrap_or(Value::Null),
        ExecOutcome::Thrown(exc) => panic!("threw {exc:?}"),
        ExecOutcome::Suspended => panic!("unexpected suspend"),
    }
}

fn jit(vm: &VmContext, m: &Module, name: &str) -> Value {
    install(vm, m, default_config()).expect("install");
    for i in 0..m.functions.len() {
        resolve_id(vm, i);
    }
    let idx = m.func_index[name];
    assert!(resolve_id(vm, idx), "compiles");
    match call_fn(vm, m, &m.functions[idx], &[]).expect("native call") {
        ExecOutcome::Returned(v) => v.unwrap_or(Value::Null),
        ExecOutcome::Thrown(exc) => panic!("threw {exc:?}"),
        ExecOutcome::Suspended => panic!("unexpected suspend"),
    }
}

#[test]
fn copy_outside_the_frame_is_rejected_even_with_type_hints() {
    use crate::zpkg::IrType;
    let mut copy = func("typed", vec![Instruction::Copy { dst: 0, src: 1 }], 0);
    copy.reg_types = Box::new([IrType::I64, IrType::I64]);
    let mut stringify = func("unsigned", vec![Instruction::ToStr { dst: 0, src: 1 }], 0);
    stringify.reg_types = Box::new([IrType::Str, IrType::U64]);
    let m = module_of(&[], vec![copy, stringify]);
    let vm = VmContext::new();
    install(&vm, &m, default_config()).unwrap();
    for id in 0..2 {
        assert!(!resolve_id(&vm, id), "{}", m.functions[id].name);
    }
}

#[test]
fn copy_outside_the_frame_is_rejected_before_native_code_runs() {
    let m = module_of(
        &[],
        vec![
            func("bad", vec![Instruction::Copy { dst: 0, src: 99 }], 0),
            func(
                "valid",
                vec![
                    Instruction::ConstI64 { dst: 1, val: 42 },
                    Instruction::Copy { dst: 0, src: 1 },
                ],
                0,
            ),
        ],
    );
    let vm = VmContext::new();
    install(&vm, &m, default_config()).unwrap();
    assert!(resolve_id(&vm, 1));
    assert!(!resolve_id(&vm, 0));
}

#[test]
fn array_sources_must_fit_the_frame_before_hoisting() {
    use crate::zpkg::ir::{ArrayNewInsn, ArrayNewLitInsn};
    let cases = [
        Instruction::ArrayNew(Box::new(ArrayNewInsn {
            dst: 0,
            size: 1,
            elem_tag: 0,
            element_type: "int".into(),
            stack_alloc: false,
            type_param_kind: 0,
            type_param_index: -1,
        })),
        Instruction::ArrayNewLit(Box::new(ArrayNewLitInsn {
            dst: 0,
            elems: Box::new([0, 1]),
            element_type: "int".into(),
            stack_alloc: false,
        })),
        Instruction::ArrayGet { dst: 0, arr: 1, idx: 0 },
        Instruction::ArrayGet { dst: 0, arr: 0, idx: 1 },
        Instruction::ArraySet { arr: 1, idx: 0, val: 0 },
        Instruction::ArraySet { arr: 0, idx: 1, val: 0 },
        Instruction::ArraySet { arr: 0, idx: 0, val: 1 },
        Instruction::ArrayLen { dst: 0, arr: 1 },
    ];
    let mut funcs = vec![func(
        "valid",
        vec![Instruction::ConstNull { dst: 0 }, Instruction::ArrayLen { dst: 1, arr: 0 }],
        1,
    )];
    for (i, op) in cases.into_iter().enumerate() {
        let mut f = func(&format!("bad{i}"), vec![op], 0);
        f.param_count = 1;
        funcs.push(f);
    }
    let m = module_of(&[], funcs);
    let vm = VmContext::new();
    install(&vm, &m, default_config()).unwrap();
    assert!(resolve_id(&vm, 0));
    let accepted: Vec<_> = (1..m.functions.len()).filter(|&id| resolve_id(&vm, id)).collect();
    assert!(accepted.is_empty(), "compiled invalid array operands: {accepted:?}");
}

#[test]
fn object_and_scalar_sources_must_fit_before_native_lowering() {
    use crate::zpkg::ir::{
        AsCastInsn, CallInsn, FieldGetInsn, FieldSetInsn, IsInstanceInsn, MkClosInsn,
        StaticSetInsn, VCallInsn,
    };
    let cases = [
        Instruction::FieldGet(Box::new(FieldGetInsn { dst: 0, obj: 1, field_name: "x".into() })),
        Instruction::FieldSet(Box::new(FieldSetInsn { obj: 1, val: 0, field_name: "x".into() })),
        Instruction::FieldSet(Box::new(FieldSetInsn { obj: 0, val: 1, field_name: "x".into() })),
        Instruction::StaticSet(Box::new(StaticSetInsn { field: "T.X".into(), val: 1 })),
        Instruction::IsInstance(Box::new(IsInstanceInsn { dst: 0, obj: 1, class_name: "T".into() })),
        Instruction::AsCast(Box::new(AsCastInsn { dst: 0, obj: 1, class_name: "T".into() })),
        Instruction::Convert { dst: 0, src: 1, to_tag: 1 },
        Instruction::Add { dst: 0, a: 0, b: 1 },
        Instruction::Eq { dst: 0, a: 1, b: 0 },
        Instruction::Neg { dst: 0, src: 1 },
        Instruction::StrConcat { dst: 0, a: 0, b: 1 },
        Instruction::StructCopyDynamic { dst: 0, src: 1 },
        Instruction::StructCopyDynamic { dst: 1, src: 0 },
        Instruction::CallIndirect { dst: 0, callee: 1, args: Box::default() },
        Instruction::CallIndirect { dst: 0, callee: 0, args: Box::new([0, 1]) },
        Instruction::Call(Box::new(CallInsn {
            dst: 0,
            func: "valid".into(),
            args: Box::new([0, 1]),
            method_type_args: Box::default(),
        })),
        Instruction::VCall(Box::new(VCallInsn {
            dst: 0,
            obj: 1,
            method: "M".into(),
            args: Box::default(),
            method_type_args: Box::default(),
        })),
        Instruction::MkClos(Box::new(MkClosInsn {
            dst: 0,
            fn_name: "valid".into(),
            captures: Box::new([0, 1]),
        })),
    ];
    let mut funcs = vec![func(
        "valid",
        vec![
            Instruction::ConstNull { dst: 1 },
            Instruction::FieldGet(Box::new(FieldGetInsn {
                dst: 1,
                obj: 1,
                field_name: "x".into(),
            })),
        ],
        1,
    )];
    for (i, op) in cases.into_iter().enumerate() {
        funcs.push(func(&format!("bad{i}"), vec![op], 0));
    }
    funcs.push(func("bad_return", vec![], 1));
    let mut branch = func("bad_branch", vec![], 0);
    branch.blocks[0].terminator =
        Terminator::BrCond { cond: 1, true_label: "entry".into(), false_label: "entry".into() };
    funcs.push(branch);
    let mut throw = func("bad_throw", vec![], 0);
    throw.blocks[0].terminator = Terminator::Throw { reg: 1 };
    funcs.push(throw);
    let m = module_of(&[], funcs);
    let vm = VmContext::new();
    install(&vm, &m, default_config()).unwrap();
    assert!(resolve_id(&vm, 0));
    let accepted: Vec<_> = (1..m.functions.len()).filter(|&id| resolve_id(&vm, id)).collect();
    assert!(accepted.is_empty(), "compiled invalid operands: {accepted:?}");
}

/// Assert both engines produce `expected` (Str compared by content).
fn both_engines(m: &Module, name: &str, expected: &Value) {
    let vm_interp = VmContext::new();
    let got_i = interp(&vm_interp, m, name);
    let vm_jit = VmContext::new();
    let got_j = jit(&vm_jit, m, name);
    let same = match (expected, &got_i, &got_j) {
        (Value::Str(w), Value::Str(i), Value::Str(j)) => {
            w.as_str() == i.as_str() && w.as_str() == j.as_str()
        }
        (w, i, j) => w == i && w == j,
    };
    assert!(same, "{name}: interp={got_i:?} jit={got_j:?} expected={expected:?}");
}

macro_rules! k {
    ($v:expr) => {
        Value::I64($v)
    };
}
macro_rules! b {
    ($v:expr) => {
        Value::Bool($v)
    };
}
macro_rules! s {
    ($v:expr) => {
        Value::Str(crate::object::Str::from($v))
    };
}

use Instruction::{
    Add as IAdd, ConstF64, ConstI64, ConstNull, ConstStr, Eq as IEq, Ge as IGe, Lt as ILt,
    Mul as IMul, Ne as INe, Sub as ISub,
};

#[test]
fn guarded_eq_ne_on_i64_and_str_and_null() {
    let m = module_of(
        &["ab", "ac", "x"],
        vec![
            func("eq_ii_t", vec![ConstI64 { dst: 1, val: 5 }, ConstI64 { dst: 2, val: 5 }, IEq { dst: 0, a: 1, b: 2 }], 0),
            func("eq_ii_f", vec![ConstI64 { dst: 1, val: 5 }, ConstI64 { dst: 2, val: 6 }, IEq { dst: 0, a: 1, b: 2 }], 0),
            func("ne_ii",   vec![ConstI64 { dst: 1, val: 5 }, ConstI64 { dst: 2, val: 6 }, INe { dst: 0, a: 1, b: 2 }], 0),
            func("eq_ss_t", vec![ConstStr { dst: 1, idx: 0 }, ConstStr { dst: 2, idx: 0 }, IEq { dst: 0, a: 1, b: 2 }], 0),
            func("eq_ss_f", vec![ConstStr { dst: 1, idx: 0 }, ConstStr { dst: 2, idx: 1 }, IEq { dst: 0, a: 1, b: 2 }], 0),
            func("eq_sn_f", vec![ConstStr { dst: 1, idx: 0 }, ConstNull { dst: 2 }, IEq { dst: 0, a: 1, b: 2 }], 0),
            func("ne_sn_t", vec![ConstStr { dst: 1, idx: 0 }, ConstNull { dst: 2 }, INe { dst: 0, a: 1, b: 2 }], 0),
            func("eq_ns_f", vec![ConstNull { dst: 1 }, ConstStr { dst: 2, idx: 0 }, IEq { dst: 0, a: 1, b: 2 }], 0),
            func("eq_nn_t", vec![ConstNull { dst: 1 }, ConstNull { dst: 2 }, IEq { dst: 0, a: 1, b: 2 }], 0),
            func("eq_fx_t", vec![ConstF64 { dst: 1, val: 2.0 }, ConstI64 { dst: 2, val: 2 }, IEq { dst: 0, a: 1, b: 2 }], 0),
            func("eq_xf_t", vec![ConstI64 { dst: 1, val: 2 }, ConstF64 { dst: 2, val: 2.0 }, IEq { dst: 0, a: 1, b: 2 }], 0),
        ],
    );
    both_engines(&m, "eq_ii_t", &b!(true));
    both_engines(&m, "eq_ii_f", &b!(false));
    both_engines(&m, "ne_ii", &b!(true));
    both_engines(&m, "eq_ss_t", &b!(true));
    both_engines(&m, "eq_ss_f", &b!(false));
    both_engines(&m, "eq_sn_f", &b!(false));
    both_engines(&m, "ne_sn_t", &b!(true));
    both_engines(&m, "eq_ns_f", &b!(false));
    both_engines(&m, "eq_nn_t", &b!(true));
    both_engines(&m, "eq_fx_t", &b!(true));
    both_engines(&m, "eq_xf_t", &b!(true));
    let vm = VmContext::new();
    assert_eq!(interp(&vm, &m, "eq_ss_f"), Value::Bool(false));
    assert_eq!(interp(&vm, &m, "eq_fx_t"), Value::Bool(true));
}

#[test]
fn guarded_ordering_on_i64() {
    let m = module_of(
        &["a"],
        vec![
            func("lt_t",  vec![ConstI64 { dst: 1, val: -1 }, ConstI64 { dst: 2, val: 1 }, ILt { dst: 0, a: 1, b: 2 }], 0),
            func("lt_f",  vec![ConstI64 { dst: 1, val: 1 }, ConstI64 { dst: 2, val: -1 }, ILt { dst: 0, a: 1, b: 2 }], 0),
            func("ge_t",  vec![ConstI64 { dst: 1, val: 3 }, ConstI64 { dst: 2, val: 3 }, IGe { dst: 0, a: 1, b: 2 }], 0),
            func("lt_ss", vec![ConstStr { dst: 1, idx: 0 }, ConstI64 { dst: 2, val: 1 }, ILt { dst: 0, a: 1, b: 2 }], 0),
        ],
    );
    both_engines(&m, "lt_t", &b!(true));
    both_engines(&m, "lt_f", &b!(false));
    both_engines(&m, "ge_t", &b!(true));
    let vm = VmContext::new();
    let idx = m.func_index["lt_ss"];
    match invoke_baseline(&vm, &m, &m.functions[idx], &[]) {
        Ok(ExecOutcome::Thrown(_)) | Err(_) => {}
        other => panic!("expected throw, got {other:?}"),
    }
}

#[test]
fn guarded_add_sub_mul_on_i64_and_str() {
    let m = module_of(
        &["ab", "cd", "x"],
        vec![
            func("add_wrap", vec![ConstI64 { dst: 1, val: i64::MAX }, ConstI64 { dst: 2, val: 1 }, IAdd { dst: 0, a: 1, b: 2 }], 0),
            func("sub",     vec![ConstI64 { dst: 1, val: 7 }, ConstI64 { dst: 2, val: 3 }, ISub { dst: 0, a: 1, b: 2 }], 0),
            func("mul",     vec![ConstI64 { dst: 1, val: 6 }, ConstI64 { dst: 2, val: 7 }, IMul { dst: 0, a: 1, b: 2 }], 0),
            func("add_ss",  vec![ConstStr { dst: 1, idx: 0 }, ConstStr { dst: 2, idx: 1 }, IAdd { dst: 0, a: 1, b: 2 }], 0),
            func("add_si",  vec![ConstStr { dst: 1, idx: 2 }, ConstI64 { dst: 2, val: 5 }, IAdd { dst: 0, a: 1, b: 2 }], 0),
        ],
    );
    both_engines(&m, "add_wrap", &k!(i64::MIN));
    both_engines(&m, "sub", &k!(4));
    both_engines(&m, "mul", &k!(42));
    both_engines(&m, "add_ss", &s!("abcd"));
    both_engines(&m, "add_si", &s!("x5"));
    let vm = VmContext::new();
    assert_eq!(interp(&vm, &m, "add_ss"), s!("abcd"));
    assert_eq!(interp(&vm, &m, "add_si"), s!("x5"));
}

fn mixed_zero_divisor(run: fn(&VmContext, &Module, &str) -> Value) {
    let m = module_of(
        &[],
        vec![
            func(
                "quotient",
                vec![
                    ConstF64 { dst: 1, val: -2.5 },
                    ConstI64 { dst: 2, val: 0 },
                    Instruction::Div { dst: 0, a: 1, b: 2 },
                ],
                0,
            ),
            func(
                "remainder",
                vec![
                    ConstF64 { dst: 1, val: 2.5 },
                    ConstI64 { dst: 2, val: 0 },
                    Instruction::Rem { dst: 0, a: 1, b: 2 },
                ],
                0,
            ),
        ],
    );
    assert!(matches!(run(&VmContext::new(), &m, "quotient"), Value::F64(n) if n == f64::NEG_INFINITY));
    assert!(matches!(run(&VmContext::new(), &m, "remainder"), Value::F64(n) if n.is_nan()));
}

#[test]
fn interp_widens_mixed_zero_divisor() {
    mixed_zero_divisor(interp);
}

#[test]
fn jit_widens_mixed_zero_divisor() {
    mixed_zero_divisor(jit);
}

#[test]
fn stringification_preserves_the_same_exception_in_both_backends() {
    use crate::object::tokens::{alloc_type_id_block, TypeId};
    use crate::object::{NativeData, ObjRef, TypeDesc};
    use std::sync::Arc;

    // An object whose ToString throws itself; both engines must surface the exact same thrown value.
    let mut format = func("format", vec![Instruction::ToStr { dst: 1, src: 0 }], 1);
    format.param_count = 1;
    let mut to_string = func("Boom.ToString", vec![], 0);
    to_string.param_count = 1;
    to_string.is_static = false;
    to_string.blocks[0].terminator = Terminator::Throw { reg: 0 };
    let m = module_of(&[], vec![format, to_string]);

    let mut vtable_index = crate::zpkg::NameIndex::new();
    vtable_index.insert("ToString".into(), 0);
    let td = Arc::new(TypeDesc {
        id: TypeId(alloc_type_id_block(1)),
        name: "Boom".into(),
        class_flags: 0,
        visibility: 0,
        base_name: None,
        fields: Vec::new(),
        field_index: Default::default(),
        vtable: vec![("ToString".into(), "Boom.ToString".into())],
        owner_assembly: Default::default(), vtable_index,
        cold: None,
    });

    let vm = VmContext::new();
    install(&vm, &m, default_config()).unwrap();
    assert!(resolve_id(&vm, 0));
    let obj = vm.heap().alloc_object(td, Vec::new(), NativeData::None);
    let Value::Object(expected) = obj else { unreachable!() };

    let baseline = invoke_baseline(&vm, &m, &m.functions[0], &[obj]).unwrap();
    let native = call_fn(&vm, &m, &m.functions[0], &[obj]).unwrap();
    for out in [baseline, native] {
        assert!(
            matches!(out, ExecOutcome::Thrown(Value::Object(o)) if ObjRef::ptr_eq(&o, &expected)),
            "{out:?}"
        );
    }
    assert_eq!(vm.exec().take_exception(), None);
    assert!(!crate::exec::stack_guard::is_fatal(&vm));
}

#[test]
fn dynamic_unary_ops_agree_in_place() {
    let m = module_of(
        &[],
        vec![
            func("neg_min", vec![ConstI64 { dst: 0, val: i64::MIN }, Instruction::Neg { dst: 0, src: 0 }], 0),
            func("neg_float", vec![ConstF64 { dst: 0, val: 2.5 }, Instruction::Neg { dst: 0, src: 0 }], 0),
            func("complement", vec![ConstI64 { dst: 0, val: 42 }, Instruction::BitNot { dst: 0, src: 0 }], 0),
        ],
    );
    both_engines(&m, "neg_min", &Value::I64(i64::MIN));
    both_engines(&m, "neg_float", &Value::F64(-2.5));
    both_engines(&m, "complement", &Value::I64(!42));
}

#[test]
fn invalid_unary_operands_are_internal_and_preserve_destination() {
    use z42_jit::test_hooks::helpers::{jit_bit_not, jit_neg};
    let m = dummy_module();
    for op in [jit_neg, jit_bit_not] {
        for (dst, src, diagnostic) in [(1, 0, "expected"), (1, 99, "%99"), (99, 1, "%99")] {
            let vm = VmContext::new();
            install(&vm, &m, default_config()).unwrap();
            let mut frame = frame_with(2, &[Value::Null, Value::I64(42)]);
            let status = unsafe { op(&mut frame, thread_handle(&vm), dst, src) };
            assert_eq!(status, 4);
            assert_eq!(abi_to_val(frame.regs()[1]), Value::I64(42));
            assert!(crate::exec::stack_guard::is_fatal(&vm));
            assert!(
                matches!(vm.exec().take_exception(), Some(Value::Str(s)) if s.contains(diagnostic))
            );
        }
    }
}

#[test]
fn dynamic_logical_ops_only_read_required_operands() {
    use Instruction::{And, ConstBool, Not, Or};
    let m = module_of(
        &[],
        vec![
            func("and_skip", vec![ConstBool { dst: 0, val: false }, ConstNull { dst: 1 }, And { dst: 0, a: 0, b: 1 }], 0),
            func("or_skip", vec![ConstBool { dst: 0, val: true }, ConstNull { dst: 1 }, Or { dst: 0, a: 0, b: 1 }], 0),
            func("not", vec![ConstBool { dst: 0, val: true }, Not { dst: 0, src: 0 }], 0),
        ],
    );
    both_engines(&m, "and_skip", &Value::Bool(false));
    both_engines(&m, "or_skip", &Value::Bool(true));
    both_engines(&m, "not", &Value::Bool(false));
}

#[test]
fn dynamic_logical_ops_reject_invalid_required_operands() {
    use z42_jit::test_hooks::helpers::{jit_and, jit_or};
    let m = dummy_module();
    for (op, left) in [jit_and, jit_or].into_iter().zip([true, false]) {
        for rhs in [1, 99] {
            let vm = VmContext::new();
            install(&vm, &m, default_config()).unwrap();
            let mut frame = frame_with(2, &[Value::Bool(left), Value::Null]);
            let status = unsafe { op(&mut frame, thread_handle(&vm), 0, 0, rhs) };
            assert_eq!(status, 4);
            assert_eq!(abi_to_val(frame.regs()[0]), Value::Bool(left));
            assert!(crate::exec::stack_guard::is_fatal(&vm));
            assert!(
                matches!(vm.exec().take_exception(), Some(Value::Str(s)) if s.contains(&format!("%{rhs}")))
            );
        }
    }
}

#[test]
fn invalid_binary_operands_are_internal_and_preserve_destination() {
    use z42_jit::test_hooks::helpers::*;
    let m = dummy_module();
    for op in [
        jit_add, jit_sub, jit_mul, jit_lt, jit_le, jit_gt, jit_ge, jit_bit_and, jit_bit_or,
        jit_bit_xor, jit_shl, jit_shr,
    ] {
        for (dst, a, b) in [(1, 0, 1), (1, 99, 1), (1, 1, 99), (99, 1, 1)] {
            let vm = VmContext::new();
            install(&vm, &m, default_config()).unwrap();
            let mut frame = frame_with(2, &[Value::Null, Value::I64(42)]);
            let status = unsafe { op(&mut frame, thread_handle(&vm), dst, a, b) };
            assert_eq!(status, 4);
            assert_eq!(abi_to_val(frame.regs()[1]), Value::I64(42));
            assert!(crate::exec::stack_guard::is_fatal(&vm));
            let Some(Value::Str(message)) = vm.exec().take_exception() else {
                panic!("missing diagnostic")
            };
            if a != 0 {
                assert!(message.contains("%99"), "{message}");
            }
        }
    }
}

#[test]
fn binary_helpers_read_both_operands_before_overwriting_a_source() {
    use z42_jit::test_hooks::helpers::{jit_ge, jit_mul, jit_shl};
    let m = dummy_module();
    let vm = VmContext::new();
    install(&vm, &m, default_config()).unwrap();
    for (op, rhs, expected) in [
        (jit_mul as unsafe fn(&mut TestFrame, _, _, _, _) -> u8, Value::F64(0.5), Value::F64(1.5)),
        (jit_shl, Value::I64(65), Value::I64(6)),
        (jit_ge, Value::I64(3), Value::Bool(true)),
    ] {
        let mut frame = frame_with(2, &[Value::I64(3), rhs]);
        assert_eq!(unsafe { op(&mut frame, thread_handle(&vm), 1, 0, 1) }, 0);
        assert_eq!(abi_to_val(frame.regs()[1]), expected);
    }
}

#[test]
fn stringify_internal_failures_are_not_managed_throws() {
    use crate::object::tokens::{alloc_type_id_block, TypeId};
    use crate::object::{NativeData, TypeDesc};
    use std::sync::Arc;

    // A ToString override that faults with an out-of-range string pool index surfaces as
    // a fatal internal failure, never a managed throw.
    let mut format = func("format", vec![Instruction::ToStr { dst: 1, src: 0 }], 1);
    format.param_count = 1;
    let mut to_string = func("Broken.ToString", vec![ConstStr { dst: 1, idx: 77 }], 1);
    to_string.param_count = 1;
    to_string.is_static = false;
    let m = module_of(&[], vec![format, to_string]);

    let mut vtable_index = crate::zpkg::NameIndex::new();
    vtable_index.insert("ToString".into(), 0);
    let td = Arc::new(TypeDesc {
        id: TypeId(alloc_type_id_block(1)),
        name: "Broken".into(),
        class_flags: 0,
        visibility: 0,
        base_name: None,
        fields: Vec::new(),
        field_index: Default::default(),
        vtable: vec![("ToString".into(), "Broken.ToString".into())],
        owner_assembly: Default::default(), vtable_index,
        cold: None,
    });

    let vm = VmContext::new();
    install(&vm, &m, default_config()).unwrap();
    assert!(resolve_id(&vm, 0));
    let obj = vm.heap().alloc_object(td, Vec::new(), NativeData::None);
    let out = call_fn(&vm, &m, &m.functions[0], &[obj]);
    assert!(matches!(out, Ok(ExecOutcome::Thrown(_)) | Err(_)));
    assert!(crate::exec::stack_guard::is_fatal(&vm));
    let report = crate::exec::stack_guard::take_report(&vm).unwrap();
    assert!(report.contains("string pool index 77 out of range"), "{report}");
}

#[test]
fn mixed_add_uses_the_callables_module_name_on_either_side() {
    use z42_jit::test_hooks::helpers::jit_add;
    let m = module_of(&[], vec![func("target", vec![ConstNull { dst: 0 }], 0)]);
    let vm = VmContext::new();
    install(&vm, &m, default_config()).expect("install");
    let callable = Value::FuncRef(crate::object::tokens::FnId(0));
    for (a, b, expected) in [(0, 1, "!<fn target>"), (1, 0, "<fn target>!")] {
        let mut frame = frame_with(2, &[s!("!"), callable]);
        assert_eq!(unsafe { jit_add(&mut frame, thread_handle(&vm), 1, a, b) }, 0);
        let got = abi_to_val(frame.regs()[1]);
        assert!(matches!(&got, Value::Str(s) if s.as_str() == expected), "{got:?}");
    }
}

#[test]
fn guarded_add_rejects_broken_tags_and_preserves_unsigned_formatting() {
    use z42_jit::test_hooks::helpers::{jit_add_str, jit_add_str_u64};
    let m = dummy_module();
    let text = val_to_abi(s!("!"));
    let mut out = val_to_abi(Value::Null);
    for first in [0, 1] {
        let vm = VmContext::new();
        install(&vm, &m, default_config()).unwrap();
        let num = val_to_abi(Value::I64(-1));
        let status = unsafe { jit_add_str_u64(thread_handle(&vm), &num, &text, &mut out, first) };
        assert_eq!(status, 0);
        let expected = if first == 0 { "!18446744073709551615" } else { "18446744073709551615!" };
        assert!(matches!(abi_to_val(out), Value::Str(s) if s.as_str() == expected));
        out = val_to_abi(Value::Null);
        let null_val = val_to_abi(Value::Null);
        let status = unsafe {
            if first == 0 {
                jit_add_str(thread_handle(&vm), &null_val, &text, &mut out)
            } else {
                jit_add_str_u64(thread_handle(&vm), &null_val, &text, &mut out, first)
            }
        };
        assert_eq!(status, 4);
        assert_eq!(abi_to_val(out), Value::Null);
        assert!(crate::exec::stack_guard::is_fatal(&vm));
    }
}

#[test]
fn invalid_string_operations_are_internal_and_preserve_destination() {
    use z42_jit::test_hooks::helpers::{jit_str_concat, jit_to_str};
    let m = dummy_module();
    for (dst, a, b) in [
        (0, 0, Some(1)),
        (0, 99, Some(1)),
        (0, 1, Some(99)),
        (99, 1, Some(1)),
        (0, 99, None),
        (99, 1, None),
    ] {
        let vm = VmContext::new();
        install(&vm, &m, default_config()).unwrap();
        let mut frame = frame_with(2, &[Value::I64(42), s!("ok")]);
        let status = unsafe {
            match b {
                Some(b) => jit_str_concat(&mut frame, thread_handle(&vm), dst, a, b),
                None => jit_to_str(&mut frame, thread_handle(&vm), dst, a),
            }
        };
        assert_eq!(status, 4);
        assert_eq!(abi_to_val(frame.regs()[0]), Value::I64(42));
        assert!(crate::exec::stack_guard::is_fatal(&vm));
        let Some(Value::Str(message)) = vm.exec().take_exception() else {
            panic!("missing failure")
        };
        assert!(message.contains(if a == 0 { "expected two strings" } else { "%99" }), "{message}");
    }
}

#[test]
fn string_helpers_allow_in_place_writes() {
    use z42_jit::test_hooks::helpers::{jit_str_concat, jit_to_str};
    let m = dummy_module();
    let vm = VmContext::new();
    install(&vm, &m, default_config()).unwrap();
    let mut frame = frame_with(2, &[Value::I64(42), s!("!")]);
    unsafe {
        assert_eq!(jit_to_str(&mut frame, thread_handle(&vm), 0, 0), 0);
        assert_eq!(jit_str_concat(&mut frame, thread_handle(&vm), 1, 0, 1), 0);
    }
    let got = abi_to_val(frame.regs()[1]);
    assert!(matches!(&got, Value::Str(s) if s.as_str() == "42!"), "{got:?}");
}

#[test]
fn ordered_comparisons_nan_in_native_and_dynamic_paths() {
    use crate::zpkg::IrType;
    for hint in [IrType::F64, IrType::Unknown] {
        for cmp in [Instruction::Le { dst: 0, a: 1, b: 2 }, Instruction::Ge { dst: 0, a: 2, b: 1 }] {
            let mut f = func(
                "nan",
                vec![ConstF64 { dst: 1, val: f64::NAN }, ConstF64 { dst: 2, val: 1.0 }, cmp],
                0,
            );
            f.reg_types = Box::new([IrType::Bool, hint, hint]);
            both_engines(&module_of(&[], vec![f]), "nan", &Value::Bool(false));
        }
    }
}

#[test]
fn mixed_equality_widens_unsigned_payloads_before_comparing() {
    use crate::zpkg::IrType;
    for hint in [IrType::Unknown, IrType::F64] {
        for (peer, equal) in [(-1.0, false), (u64::MAX as f64, true), (f64::NAN, false)] {
            for (cmp, expected) in
                [(IEq { dst: 0, a: 1, b: 2 }, equal), (INe { dst: 0, a: 2, b: 1 }, !equal)]
            {
                let mut f = func(
                    "mixed",
                    vec![ConstI64 { dst: 1, val: -1 }, ConstF64 { dst: 2, val: peer }, cmp],
                    0,
                );
                f.reg_types = Box::new([IrType::Bool, IrType::U64, hint]);
                both_engines(&module_of(&[], vec![f]), "mixed", &Value::Bool(expected));
            }
        }
    }
}

#[test]
fn ordered_comparisons_keep_unsigned_domain_with_dynamic_or_float_peer() {
    use crate::zpkg::IrType;
    for (peer, hint) in [
        (ConstI64 { dst: 2, val: 1 }, IrType::Unknown),
        (ConstF64 { dst: 2, val: 1.0 }, IrType::Unknown),
        (ConstF64 { dst: 2, val: 1.0 }, IrType::F64),
    ] {
        for cmp in [Instruction::Gt { dst: 0, a: 1, b: 2 }, Instruction::Le { dst: 0, a: 2, b: 1 }] {
            let mut f = func("high", vec![ConstI64 { dst: 1, val: -1 }, peer.clone(), cmp], 0);
            f.reg_types = Box::new([IrType::Bool, IrType::U64, hint]);
            both_engines(&module_of(&[], vec![f]), "high", &Value::Bool(true));
        }
    }
}

#[test]
fn unsigned_arithmetic_with_dynamic_or_float_peer() {
    use crate::zpkg::IrType;
    let wide = u64::MAX as f64;
    for hint in [IrType::Unknown, IrType::F64] {
        for (op, expected) in [
            (Instruction::Add { dst: 0, a: 1, b: 2 }, wide + 3.0),
            (Instruction::Sub { dst: 0, a: 2, b: 1 }, 3.0 - wide),
            (Instruction::Mul { dst: 0, a: 1, b: 2 }, wide * 3.0),
            (Instruction::Div { dst: 0, a: 2, b: 1 }, 3.0 / wide),
            (Instruction::Rem { dst: 0, a: 1, b: 2 }, wide % 3.0),
        ] {
            let mut f = func(
                "wide",
                vec![ConstI64 { dst: 1, val: -1 }, ConstF64 { dst: 2, val: 3.0 }, op],
                0,
            );
            f.reg_types = Box::new([IrType::F64, IrType::U64, hint]);
            both_engines(&module_of(&[], vec![f]), "wide", &Value::F64(expected));
        }
    }
}

#[test]
fn unsigned_division_with_untyped_integer_peer() {
    use crate::zpkg::IrType;
    for (op, expected) in [
        (Instruction::Div { dst: 0, a: 1, b: 2 }, (u64::MAX / 3) as i64),
        (Instruction::Rem { dst: 0, a: 1, b: 2 }, 0),
        (Instruction::Div { dst: 0, a: 2, b: 1 }, 0),
        (Instruction::Rem { dst: 0, a: 2, b: 1 }, 3),
    ] {
        let mut f = func(
            "unsigned",
            vec![ConstI64 { dst: 1, val: -1 }, ConstI64 { dst: 2, val: 3 }, op],
            0,
        );
        f.reg_types = Box::new([IrType::U64, IrType::U64, IrType::Unknown]);
        both_engines(&module_of(&[], vec![f]), "unsigned", &Value::I64(expected));
    }
}

#[test]
fn dynamic_right_shift_uses_only_the_left_operand_domain() {
    use crate::zpkg::IrType;
    for (lhs, rhs, count, expected) in [
        (IrType::U64, IrType::Unknown, 65, i64::MAX),
        (IrType::U64, IrType::I64, 65, i64::MAX),
        (IrType::U64, IrType::Unknown, -1, 1),
        (IrType::U64, IrType::Unknown, 64, -1),
        (IrType::Unknown, IrType::U64, 65, -1),
        (IrType::I64, IrType::Unknown, 65, -1),
    ] {
        let mut f = func(
            "shift",
            vec![
                ConstI64 { dst: 1, val: -1 },
                ConstI64 { dst: 2, val: count },
                Instruction::Shr { dst: 0, a: 1, b: 2 },
            ],
            0,
        );
        f.reg_types = Box::new([lhs, lhs, rhs]);
        both_engines(&module_of(&[], vec![f]), "shift", &Value::I64(expected));
    }
}

#[test]
fn dynamic_string_add_preserves_unsigned_payload_in_both_orders() {
    use crate::zpkg::IrType;
    for (a, b, number, text, expected) in [
        (1, 2, IrType::U64, IrType::Unknown, "18446744073709551615!"),
        (2, 1, IrType::U64, IrType::Unknown, "!18446744073709551615"),
        (1, 2, IrType::U64, IrType::Str, "18446744073709551615!"),
        (2, 1, IrType::I64, IrType::Unknown, "!-1"),
        (1, 2, IrType::Unknown, IrType::Str, "-1!"),
    ] {
        let mut f = func(
            "concat",
            vec![ConstI64 { dst: 1, val: -1 }, ConstStr { dst: 2, idx: 0 }, IAdd { dst: 0, a, b }],
            0,
        );
        f.reg_types = Box::new([IrType::Str, number, text]);
        both_engines(&module_of(&["!"], vec![f]), "concat", &s!(expected));
    }
}

#[test]
fn boxed_primitive_param_preserves_tag_in_untyped_eq_and_lt() {
    use crate::zpkg::IrType;
    // Mirrors `Std.Int32.Equals(int other)` / `CompareTo(int other)`: `this` (r0) is `Unknown`,
    // `other` (r1) is statically `I32`, and dynamic VCall passes `Value::BoxedStruct(Std.Int32)`
    // in `r1`. JIT register promotion must not overwrite `frame.regs[1]` with `TAG_I64`.
    let mut eq_fn = func("eq_boxed", vec![Instruction::Eq { dst: 2, a: 0, b: 1 }], 2);
    eq_fn.param_count = 2;
    eq_fn.max_reg = 2;
    eq_fn.reg_types = Box::new([IrType::Unknown, IrType::I32, IrType::Bool]);

    let mut ne_fn = func("ne_boxed", vec![Instruction::Ne { dst: 2, a: 0, b: 1 }], 2);
    ne_fn.param_count = 2;
    ne_fn.max_reg = 2;
    ne_fn.reg_types = Box::new([IrType::Unknown, IrType::I32, IrType::Bool]);

    let mut lt_fn = func("lt_boxed", vec![Instruction::Lt { dst: 2, a: 0, b: 1 }], 2);
    lt_fn.param_count = 2;
    lt_fn.max_reg = 2;
    lt_fn.reg_types = Box::new([IrType::Unknown, IrType::I32, IrType::Bool]);

    let m = module_of(&[], vec![eq_fn, ne_fn, lt_fn]);

    let boxed_int32 = |ctx: &VmContext, raw: i32| -> Value {
        let td = std::sync::Arc::new(crate::object::TypeDesc {
            class_flags: 0,
            visibility: 0,
            name: "Std.Int32".into(),
            base_name: None,
            fields: vec![],
            field_index: Default::default(),
            vtable: vec![],
            owner_assembly: Default::default(), vtable_index: Default::default(),
            cold: None,
            id: crate::object::tokens::TypeId(crate::object::tokens::alloc_type_id_block(1)),
        });
        let Value::Object(obj) = ctx.heap().alloc_boxed_prim(td, &raw.to_le_bytes()) else {
            panic!("expected boxed Int32 object");
        };
        Value::BoxedStruct(obj)
    };

    for (name, lhs, rhs, expected) in [
        ("eq_boxed", 42, 42, true),
        ("eq_boxed", 0, 0, true),
        ("eq_boxed", 42, 7, false),
        ("ne_boxed", 42, 42, false),
        ("ne_boxed", 42, 7, true),
    ] {
        let vm_interp = VmContext::new();
        let boxed_i = boxed_int32(&vm_interp, rhs);
        let idx = m.func_index[name];
        let got_i = match invoke_baseline(&vm_interp, &m, &m.functions[idx], &[Value::I64(lhs), boxed_i])
            .expect("interp runs")
        {
            ExecOutcome::Returned(Some(v)) => v,
            other => panic!("unexpected interp outcome: {other:?}"),
        };

        let vm_jit = VmContext::new();
        install(&vm_jit, &m, default_config()).expect("install");
        assert!(resolve_id(&vm_jit, idx), "{name} compiles");
        let boxed_j = boxed_int32(&vm_jit, rhs);
        let got_j = match call_fn(&vm_jit, &m, &m.functions[idx], &[Value::I64(lhs), boxed_j])
            .expect("jit runs")
        {
            ExecOutcome::Returned(Some(v)) => v,
            other => panic!("unexpected jit outcome: {other:?}"),
        };

        assert_eq!(got_i, Value::Bool(expected), "{name}({lhs}, boxed({rhs})) interp");
        assert_eq!(got_j, Value::Bool(expected), "{name}({lhs}, boxed({rhs})) jit");
    }

    // Ordering `<` on a boxed primitive must fault identically in both engines (rather than
    // silently comparing the BoxedStruct pointer payload as an integer).
    let idx = m.func_index["lt_boxed"];
    let vm_interp = VmContext::new();
    let boxed_i = boxed_int32(&vm_interp, 42);
    assert!(
        invoke_baseline(&vm_interp, &m, &m.functions[idx], &[Value::I64(10), boxed_i]).is_err(),
        "lt_boxed interp must reject mismatched BoxedStruct tag"
    );
    let vm_jit = VmContext::new();
    install(&vm_jit, &m, default_config()).expect("install");
    assert!(resolve_id(&vm_jit, idx), "lt_boxed compiles");
    let boxed_j = boxed_int32(&vm_jit, 42);
    assert!(
        call_fn(&vm_jit, &m, &m.functions[idx], &[Value::I64(10), boxed_j]).is_err(),
        "lt_boxed jit must reject mismatched BoxedStruct tag"
    );
}

#[test]
fn branchless_triangle_select_and_cond_add_match_both_engines() {
    use crate::zpkg::ir::{BasicBlock, ExecMode, Terminator};
    use crate::zpkg::IrType;

    // Tests SelectImmI64 (clamp < 0 -> 0), SelectRegI64 (max), and CondAddI64 (false-arm inverted
    // `!(x <= 0) -> sum += x`) across positive, zero, and negative inputs, plus cold fallback when
    // `dst` begins as Null.
    for (x, init_best, expected_sum, expected_best) in [
        (-5, 3, 0, 3),
        (0, 3, 0, 3),
        (7, 3, 7, 7),
        (2, 10, 2, 10),
    ] {
        let blocks = vec![
            BasicBlock {
                label: "b0".into(),
                instructions: vec![
                    ConstI64 { dst: 0, val: x },
                    ConstI64 {
                        dst: 1,
                        val: init_best,
                    },
                    ConstI64 { dst: 2, val: 0 }, // sum = 0
                    ConstI64 { dst: 3, val: 0 }, // cmp zero
                    Instruction::Lt { dst: 4, a: 0, b: 3 },
                ],
                terminator: Terminator::BrCond {
                    cond: 4,
                    true_label: "b1".into(),
                    false_label: "b2".into(),
                },
            },
            BasicBlock {
                label: "b1".into(),
                instructions: vec![ConstI64 { dst: 0, val: 0 }],
                terminator: Terminator::Br { label: "b2".into() },
            },
            BasicBlock {
                label: "b2".into(),
                instructions: vec![Instruction::Gt { dst: 5, a: 0, b: 1 }],
                terminator: Terminator::BrCond {
                    cond: 5,
                    true_label: "b3".into(),
                    false_label: "b4".into(),
                },
            },
            BasicBlock {
                label: "b3".into(),
                instructions: vec![Instruction::Copy { dst: 1, src: 0 }],
                terminator: Terminator::Br { label: "b4".into() },
            },
            BasicBlock {
                label: "b4".into(),
                instructions: vec![
                    ConstI64 { dst: 6, val: 0 },
                    Instruction::Le { dst: 7, a: 0, b: 6 },
                ],
                terminator: Terminator::BrCond {
                    cond: 7,
                    true_label: "b6".into(),
                    false_label: "b5".into(),
                },
            },
            BasicBlock {
                label: "b5".into(),
                instructions: vec![IAdd { dst: 2, a: 2, b: 0 }],
                terminator: Terminator::Br { label: "b6".into() },
            },
            BasicBlock {
                label: "b6".into(),
                instructions: vec![
                    ConstI64 { dst: 8, val: 100 },
                    Instruction::Mul { dst: 9, a: 2, b: 8 },
                    IAdd {
                        dst: 10,
                        a: 9,
                        b: 1,
                    },
                ],
                terminator: Terminator::Ret { reg: Some(10) },
            },
        ];
        let block_index = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.as_ref().to_owned(), i))
            .collect();
        let f = crate::zpkg::ir::Function {
            name: "tri".into(),
            param_count: 0,
            ret_type: "int".into(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg: 10,
            cold: None,
            reg_types: Box::new([
                IrType::I32,
                IrType::I32,
                IrType::I32,
                IrType::I32,
                IrType::Bool,
                IrType::Bool,
                IrType::I32,
                IrType::Bool,
                IrType::I32,
                IrType::I32,
                IrType::I32,
            ]),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        };
        both_engines(
            &module_of(&[], vec![crate::metadata::Function::new(f)]),
            "tri",
            &Value::I64(expected_sum * 100 + expected_best),
        );
    }

    // Cold fallback: dst starts as Null (uninitialized); false keeps Null, true writes 42.
    for (x, expected) in [(1, Value::Null), (-1, Value::I64(42))] {
        let blocks = vec![
            BasicBlock {
                label: "b0".into(),
                instructions: vec![
                    ConstI64 { dst: 0, val: x },
                    Instruction::ConstNull { dst: 1 },
                    ConstI64 { dst: 2, val: 0 },
                    Instruction::Lt { dst: 3, a: 0, b: 2 },
                ],
                terminator: Terminator::BrCond {
                    cond: 3,
                    true_label: "b1".into(),
                    false_label: "b2".into(),
                },
            },
            BasicBlock {
                label: "b1".into(),
                instructions: vec![ConstI64 { dst: 1, val: 42 }],
                terminator: Terminator::Br { label: "b2".into() },
            },
            BasicBlock {
                label: "b2".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(1) },
            },
        ];
        let block_index = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.as_ref().to_owned(), i))
            .collect();
        let f = crate::zpkg::ir::Function {
            name: "tri_null".into(),
            param_count: 0,
            ret_type: "int".into(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg: 3,
            cold: None,
            reg_types: Box::new([IrType::I32, IrType::I32, IrType::I32, IrType::Bool]),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        };
        both_engines(
            &module_of(&[], vec![crate::metadata::Function::new(f)]),
            "tri_null",
            &expected,
        );
    }
}

#[test]
fn diamond_if_conversion_matches_baseline_across_binary_search_same_dst_and_null_guard() {
    use crate::zpkg::ir::{BasicBlock, ExecMode, Terminator};
    use crate::zpkg::IrType;
    use Instruction::Add as IAdd;

    // 1. Binary-search lower_bound diamond (`arr[mid] < target ? lo = mid + 1 : hi = mid`)
    //    with `ArrayGetI32` + speculative `AddImm(mid + 1)` + 2x `SelectOpI64` + `Backedge`.
    let bs_blocks = vec![
        BasicBlock {
            label: "b0".into(),
            instructions: vec![
                ConstI64 { dst: 2, val: 0 },
                Instruction::ArrayLen { dst: 3, arr: 0 },
            ],
            terminator: Terminator::Br { label: "b1".into() },
        },
        BasicBlock {
            label: "b1".into(),
            instructions: vec![Instruction::Lt { dst: 4, a: 2, b: 3 }],
            terminator: Terminator::BrCond {
                cond: 4,
                true_label: "b2".into(),
                false_label: "b5".into(),
            },
        },
        BasicBlock {
            label: "b2".into(),
            instructions: vec![
                Instruction::Sub { dst: 5, a: 3, b: 2 },
                ConstI64 { dst: 6, val: 1 },
                Instruction::Shr { dst: 7, a: 5, b: 6 },
                IAdd { dst: 8, a: 2, b: 7 },
                Instruction::ArrayGet { dst: 9, arr: 0, idx: 8 },
                Instruction::Lt { dst: 10, a: 9, b: 1 },
            ],
            terminator: Terminator::BrCond {
                cond: 10,
                true_label: "b3".into(),
                false_label: "b4".into(),
            },
        },
        BasicBlock {
            label: "b3".into(),
            instructions: vec![
                ConstI64 { dst: 11, val: 1 },
                IAdd { dst: 12, a: 8, b: 11 },
                Instruction::Copy { dst: 2, src: 12 },
            ],
            terminator: Terminator::Br { label: "b1".into() },
        },
        BasicBlock {
            label: "b4".into(),
            instructions: vec![Instruction::Copy { dst: 3, src: 8 }],
            terminator: Terminator::Br { label: "b1".into() },
        },
        BasicBlock {
            label: "b5".into(),
            instructions: vec![],
            terminator: Terminator::Ret { reg: Some(2) },
        },
    ];
    let bs_block_index = bs_blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_ref().to_owned(), i))
        .collect();
    let bs_fn = crate::zpkg::ir::Function {
        name: "lower_bound".into(),
        param_count: 2,
        ret_type: "int".into(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: bs_blocks,
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 2,
        params_from: 0xFF,
        max_reg: 12,
        cold: None,
        reg_types: Box::new([
            IrType::Ref,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::Bool,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::Bool,
            IrType::I32,
            IrType::I32,
        ]),
        block_index: bs_block_index,
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    };
    let bs_mod = module_of(&[], vec![crate::metadata::Function::new(bs_fn)]);
    let sorted = [-20i64, -5, 0, 3, 3, 9, 17, 42];
    for (target, expected_idx) in [
        (-100, 0),
        (-20, 0),
        (-10, 1),
        (3, 3),
        (4, 5),
        (42, 7),
        (99, 8),
    ] {
        let vm = VmContext::new();
        install(&vm, &bs_mod, default_config()).unwrap();
        let arr = vm
            .heap()
            .alloc_array_typed("int", sorted.iter().map(|&x| Value::I64(x)).collect());
        let args = [arr, Value::I64(target)];
        let base = invoke_baseline(&vm, &bs_mod, &bs_mod.functions[0], &args).unwrap();
        let fast = call_fn(&vm, &bs_mod, &bs_mod.functions[0], &args).unwrap();
        assert!(
            matches!(base, ExecOutcome::Returned(Some(Value::I64(v))) if v == expected_idx),
            "target={target}: base={base:?}"
        );
        assert!(
            matches!(fast, ExecOutcome::Returned(Some(Value::I64(v))) if v == expected_idx),
            "target={target}: fast={fast:?}"
        );
    }

    // 2. Same-dst SetImm diamond starting with dst = Null (cold fallback initializes dst cleanly).
    for (a, b, expected) in [(1, 5, 10), (5, 1, 20), (3, 3, 20)] {
        let blocks = vec![
            BasicBlock {
                label: "b0".into(),
                instructions: vec![
                    ConstI64 { dst: 0, val: a },
                    ConstI64 { dst: 1, val: b },
                    Instruction::ConstNull { dst: 2 },
                    Instruction::Lt { dst: 3, a: 0, b: 1 },
                ],
                terminator: Terminator::BrCond {
                    cond: 3,
                    true_label: "b1".into(),
                    false_label: "b2".into(),
                },
            },
            BasicBlock {
                label: "b1".into(),
                instructions: vec![
                    ConstI64 { dst: 4, val: 10 },
                    Instruction::Copy { dst: 2, src: 4 },
                ],
                terminator: Terminator::Br { label: "b3".into() },
            },
            BasicBlock {
                label: "b2".into(),
                instructions: vec![
                    ConstI64 { dst: 5, val: 20 },
                    Instruction::Copy { dst: 2, src: 5 },
                ],
                terminator: Terminator::Br { label: "b3".into() },
            },
            BasicBlock {
                label: "b3".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(2) },
            },
        ];
        let block_index = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.as_ref().to_owned(), i))
            .collect();
        let f = crate::zpkg::ir::Function {
            name: "diamond_null_dst".into(),
            param_count: 0,
            ret_type: "int".into(), param_types: Box::new([]), param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 0,
            params_from: 0xFF,
            max_reg: 5,
            cold: None,
            reg_types: Box::new([
                IrType::I32,
                IrType::I32,
                IrType::I32,
                IrType::Bool,
                IrType::I32,
                IrType::I32,
            ]),
            block_index,
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        };
        both_engines(
            &module_of(&[], vec![crate::metadata::Function::new(f)]),
            "diamond_null_dst",
            &Value::I64(expected),
        );
    }

    // 3. Untaken arm AddImm with Null parameter must not fault speculatively.
    let guard_blocks = vec![
        BasicBlock {
            label: "b0".into(),
            instructions: vec![Instruction::Lt { dst: 4, a: 0, b: 1 }],
            terminator: Terminator::BrCond {
                cond: 4,
                true_label: "b1".into(),
                false_label: "b2".into(),
            },
        },
        BasicBlock {
            label: "b1".into(),
            instructions: vec![
                ConstI64 { dst: 5, val: 1 },
                IAdd { dst: 6, a: 2, b: 5 },
                Instruction::Copy { dst: 3, src: 6 },
            ],
            terminator: Terminator::Br { label: "b3".into() },
        },
        BasicBlock {
            label: "b2".into(),
            instructions: vec![
                ConstI64 { dst: 7, val: 7 },
                Instruction::Copy { dst: 3, src: 7 },
            ],
            terminator: Terminator::Br { label: "b3".into() },
        },
        BasicBlock {
            label: "b3".into(),
            instructions: vec![],
            terminator: Terminator::Ret { reg: Some(3) },
        },
    ];
    let guard_block_index = guard_blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_ref().to_owned(), i))
        .collect();
    let guard_fn = crate::zpkg::ir::Function {
        name: "diamond_null_untaken".into(),
        param_count: 3,
        ret_type: "int".into(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: guard_blocks,
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 3,
        params_from: 0xFF,
        max_reg: 7,
        cold: None,
        reg_types: Box::new([
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::Bool,
            IrType::I32,
            IrType::I32,
            IrType::I32,
        ]),
        block_index: guard_block_index,
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    };
    let guard_mod = module_of(&[], vec![crate::metadata::Function::new(guard_fn)]);
    let vm = VmContext::new();
    install(&vm, &guard_mod, default_config()).unwrap();
    let args = [Value::I64(5), Value::I64(1), Value::Null];
    let base = invoke_baseline(&vm, &guard_mod, &guard_mod.functions[0], &args).unwrap();
    let fast = call_fn(&vm, &guard_mod, &guard_mod.functions[0], &args).unwrap();
    assert!(
        matches!(base, ExecOutcome::Returned(Some(Value::I64(7)))),
        "base={base:?}"
    );
    assert!(
        matches!(fast, ExecOutcome::Returned(Some(Value::I64(7)))),
        "fast={fast:?}"
    );
}

#[test]
fn jit_div_rem_32bit_fast_path_matches_interp_across_boundaries() {
    use crate::zpkg::ir::reg_type::IrType;
    use crate::zpkg::ir::ExecMode;

    let make_op = |name: &str, ty: IrType, insn: Instruction| {
        let blocks = vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![insn],
            terminator: Terminator::Ret { reg: Some(2) },
        }];
        crate::metadata::Function::new(crate::zpkg::ir::Function {
            name: name.into(),
            param_count: 2,
            ret_type: "long".into(),
            param_types: Box::new([]),
            param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks,
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 2,
            params_from: 0xFF,
            max_reg: 2,
            cold: None,
            reg_types: Box::new([ty, ty, ty]),
            block_index: [("entry".into(), 0)].into_iter().collect(),
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        })
    };

    let m = module_of(
        &[],
        vec![
            make_op("sdiv", IrType::I64, Instruction::Div { dst: 2, a: 0, b: 1 }),
            make_op("srem", IrType::I64, Instruction::Rem { dst: 2, a: 0, b: 1 }),
            make_op("udiv", IrType::U64, Instruction::Div { dst: 2, a: 0, b: 1 }),
            make_op("urem", IrType::U64, Instruction::Rem { dst: 2, a: 0, b: 1 }),
        ],
    );
    let vm = VmContext::new();
    let mut cfg = default_config();
    cfg.threshold = 1;
    install(&vm, &m, cfg).unwrap();

    let signed_pairs: &[(i64, i64)] = &[
        (0, 7),
        (60, 17),
        (i32::MAX as i64, 7),
        (i32::MAX as i64 + 1, 7),
        (7, i32::MAX as i64 + 1),
        (-60, 7),
        (60, -7),
        (-60, -7),
        (i64::MIN, -1),
        (i64::MAX, 13),
    ];
    for (idx, label) in [(0, "sdiv"), (1, "srem")] {
        for &(a, b) in signed_pairs {
            let args = [Value::I64(a), Value::I64(b)];
            let base = invoke_baseline(&vm, &m, &m.functions[idx], &args).unwrap();
            let fast = call_fn(&vm, &m, &m.functions[idx], &args).unwrap();
            match (base, fast) {
                (
                    ExecOutcome::Returned(Some(Value::I64(x))),
                    ExecOutcome::Returned(Some(Value::I64(y))),
                ) => assert_eq!(x, y, "{label}({a}, {b}) mismatch"),
                other => panic!("{label}({a}, {b}) unexpected: {other:?}"),
            }
        }
    }

    let unsigned_pairs: &[(i64, i64)] = &[
        (0, 7),
        (u32::MAX as i64, 7),
        (u32::MAX as i64 + 1, 7),
        (-1, 10),
        (10, -1),
    ];
    for (idx, label) in [(2, "udiv"), (3, "urem")] {
        for &(a, b) in unsigned_pairs {
            let args = [Value::I64(a), Value::I64(b)];
            let base = invoke_baseline(&vm, &m, &m.functions[idx], &args).unwrap();
            let fast = call_fn(&vm, &m, &m.functions[idx], &args).unwrap();
            match (base, fast) {
                (
                    ExecOutcome::Returned(Some(Value::I64(x))),
                    ExecOutcome::Returned(Some(Value::I64(y))),
                ) => assert_eq!(x, y, "{label}({a}, {b}) mismatch"),
                other => panic!("{label}({a}, {b}) unexpected: {other:?}"),
            }
        }
    }

    // Division/remainder by zero must fail identically in both engines.
    for idx in 0..4 {
        let args = [Value::I64(60), Value::I64(0)];
        let b_err = invoke_baseline(&vm, &m, &m.functions[idx], &args).is_err();
        let j_err = call_fn(&vm, &m, &m.functions[idx], &args).is_err();
        assert_eq!(b_err, j_err, "div-by-zero parity idx={idx}");
    }
}


