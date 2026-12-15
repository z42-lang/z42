//! Dynamic-site guard-inlining tests: hand-built IR with an EMPTY `reg_types`,
//! so every Add/Eq/… site is dynamically typed and goes through the runtime-tag
//! guards (`emit_arith_guarded_binop` / `emit_cmp_guarded`) or falls to the fat
//! helper. Each case asserts the JIT and the interpreter agree.

use crate::metadata::{Function, Module};
use crate::zpkg::ir::{BasicBlock, Instruction, Terminator};
use crate::zpkg::ir::ExecMode;
use crate::object::Value;
use crate::vm::VmContext;

fn func(name: &str, instructions: Vec<Instruction>, ret: u32) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: 0,
        ret_type: "object".to_string(),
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
        frame_meta: None,
    })
}

fn module_of(strings: &[&str], functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    Module::new(crate::zpkg::image::ModuleData {
        name: "M".into(),
        string_pool: strings.iter().map(|s| s.to_string()).collect(),
        classes: Vec::new(),
        func_index,
    }, functions, rustc_hash::FxHashMap::default())
}

fn interp(vm: &VmContext, m: &Module, name: &str) -> Value {
    let idx = m.func_index[name];
    match super::test_support::invoke_baseline(vm, m, &m.functions[idx], &[]).expect("runs") {
        crate::exec::outcome::ExecOutcome::Returned(v) => v.unwrap_or(Value::Null),
        crate::exec::outcome::ExecOutcome::Thrown(exc) => panic!("threw {exc:?}"),
        crate::exec::outcome::ExecOutcome::Suspended => panic!("unexpected suspend"),
    }
}

#[cfg(feature = "jit")]
fn jit(vm: &VmContext, m: &Module, name: &str) -> Value {
    use crate::components::bindings::runtime::invoke::{call_entry, NativeOutcome};
    let rt = super::test_support::install(vm, m, crate::config::runtime_config().jit_config()).expect("install");
    for i in 0..m.functions.len() { rt.resolve_fn_by_id(vm, i); }
    let entry = rt.resolve_fn_by_id(vm, m.func_index[name]).expect("compiles");
    match unsafe { call_entry(vm, entry, crate::components::bindings::runtime::frame::JitFrame::new(vm, entry.max_reg, &[])) } {
        NativeOutcome::Returned(v) => v.unwrap_or(Value::Null),
        NativeOutcome::Threw => panic!("threw {:?}", vm.exec().take_exception()),
        NativeOutcome::Suspended => panic!("unexpected suspend"),
    }
}

#[cfg(feature = "jit")]
#[test]
fn copy_outside_the_frame_is_rejected_even_with_type_hints() {
    use crate::zpkg::IrType;
    let mut copy = func("typed", vec![Instruction::Copy { dst: 0, src: 1 }], 0);
    copy.reg_types = Box::new([IrType::I64, IrType::I64]);
    let mut stringify = func("unsigned", vec![Instruction::ToStr { dst: 0, src: 1 }], 0);
    stringify.reg_types = Box::new([IrType::Str, IrType::U64]);
    let m = module_of(&[], vec![copy, stringify]);
    let vm = VmContext::new();
    let rt = super::test_support::install(&vm, &m, crate::config::runtime_config().jit_config()).unwrap();
    for id in 0..2 {
        assert!(rt.resolve_fn_by_id(&vm, id).is_none(), "{}", m.functions[id].name);
    }
}

#[cfg(feature = "jit")]
#[test]
fn copy_outside_the_frame_is_rejected_before_native_code_runs() {
    let m = module_of(&[], vec![
        func("bad", vec![Instruction::Copy { dst: 0, src: 99 }], 0),
        func("valid", vec![
            Instruction::ConstI64 { dst: 1, val: 42 },
            Instruction::Copy { dst: 0, src: 1 },
        ], 0),
    ]);
    let vm = VmContext::new();
    let rt = super::test_support::install(&vm, &m, crate::config::runtime_config().jit_config()).unwrap();
    assert!(rt.resolve_fn_by_id(&vm, 1).is_some());
    assert!(rt.resolve_fn_by_id(&vm, 0).is_none());
}

#[cfg(feature = "jit")]
#[test]
fn array_sources_must_fit_the_frame_before_hoisting() {
    use crate::zpkg::ir::{ArrayNewInsn, ArrayNewLitInsn};
    let cases = [
        Instruction::ArrayNew(Box::new(ArrayNewInsn {
            dst: 0, size: 1, elem_tag: 0, element_type: "int".into(),
            stack_alloc: false, type_param_kind: 0, type_param_index: -1,
        })),
        Instruction::ArrayNewLit(Box::new(ArrayNewLitInsn {
            dst: 0, elems: Box::new([0, 1]), element_type: "int".into(), stack_alloc: false,
        })),
        Instruction::ArrayGet { dst: 0, arr: 1, idx: 0 },
        Instruction::ArrayGet { dst: 0, arr: 0, idx: 1 },
        Instruction::ArraySet { arr: 1, idx: 0, val: 0 },
        Instruction::ArraySet { arr: 0, idx: 1, val: 0 },
        Instruction::ArraySet { arr: 0, idx: 0, val: 1 },
        Instruction::ArrayLen { dst: 0, arr: 1 },
    ];
    let mut funcs = vec![func("valid", vec![
        Instruction::ConstNull { dst: 0 },
        Instruction::ArrayLen { dst: 1, arr: 0 },
    ], 1)];
    for (i, op) in cases.into_iter().enumerate() {
        let mut f = func(&format!("bad{i}"), vec![op], 0);
        f.param_count = 1;
        funcs.push(f);
    }
    let m = module_of(&[], funcs);
    let vm = VmContext::new();
    let rt = super::test_support::install(&vm, &m, crate::config::runtime_config().jit_config()).unwrap();
    // A null array is a managed error at execution, not a malformed register.
    assert!(rt.resolve_fn_by_id(&vm, 0).is_some());
    let accepted: Vec<_> = (1..m.functions.len())
        .filter(|&id| rt.resolve_fn_by_id(&vm, id).is_some()).collect();
    assert!(accepted.is_empty(), "compiled invalid array operands: {accepted:?}");
}

#[cfg(feature = "jit")]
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
            dst: 0, func: "valid".into(), args: Box::new([0, 1]), method_type_args: Box::default(),
        })),
        Instruction::VCall(Box::new(VCallInsn {
            dst: 0, obj: 1, method: "M".into(), args: Box::default(), method_type_args: Box::default(),
        })),
        Instruction::MkClos(Box::new(MkClosInsn {
            dst: 0, fn_name: "valid".into(), captures: Box::new([0, 1]),
        })),
    ];
    let mut funcs = vec![func("valid", vec![
        Instruction::ConstNull { dst: 1 },
        Instruction::FieldGet(Box::new(FieldGetInsn { dst: 1, obj: 1, field_name: "x".into() })),
    ], 1)];
    for (i, op) in cases.into_iter().enumerate() {
        funcs.push(func(&format!("bad{i}"), vec![op], 0));
    }
    funcs.push(func("bad_return", vec![], 1));
    let mut branch = func("bad_branch", vec![], 0);
    branch.blocks[0].terminator = Terminator::BrCond {
        cond: 1, true_label: "entry".into(), false_label: "entry".into(),
    };
    funcs.push(branch);
    let mut throw = func("bad_throw", vec![], 0);
    throw.blocks[0].terminator = Terminator::Throw { reg: 1 };
    funcs.push(throw);
    let m = module_of(&[], funcs);
    let vm = VmContext::new();
    let rt = super::test_support::install(&vm, &m, crate::config::runtime_config().jit_config()).unwrap();
    // Only compile. A null receiver in the last valid slot remains a runtime exception.
    assert!(rt.resolve_fn_by_id(&vm, 0).is_some());
    let accepted: Vec<_> = (1..m.functions.len())
        .filter(|&id| rt.resolve_fn_by_id(&vm, id).is_some()).collect();
    assert!(accepted.is_empty(), "compiled invalid operands: {accepted:?}");
}

/// Assert both engines produce `expected` (Str compared by content).
#[cfg(feature = "jit")]
fn both_engines(m: &Module, name: &str, expected: &Value) {
    let vm_interp = VmContext::new();
    let got_i = interp(&vm_interp, m, name);
    let vm_jit = VmContext::new();
    let got_j = jit(&vm_jit, m, name);
    let same = match (expected, &got_i, &got_j) {
        (Value::Str(w), Value::Str(i), Value::Str(j)) =>
            w.as_str() == i.as_str() && w.as_str() == j.as_str(),
        (w, i, j) => w == i && w == j,
    };
    assert!(same, "{name}: interp={got_i:?} jit={got_j:?} expected={expected:?}");
}

macro_rules! k { ($v:expr) => { Value::I64($v) } }
macro_rules! b { ($v:expr) => { Value::Bool($v) } }
macro_rules! s { ($v:expr) => { Value::Str(crate::object::Str::from($v)) } }

use Instruction::{Add as IAdd, ConstF64, ConstI64, ConstNull, ConstStr, Eq as IEq, Ge as IGe, Lt as ILt, Mul as IMul, Ne as INe, Sub as ISub};

#[test]
fn guarded_eq_ne_on_i64_and_str_and_null() {
    let m = module_of(&["ab", "ac", "x"], vec![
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
    ]);
    #[cfg(feature = "jit")]
    {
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
    }
    // Interpreter-only sanity (mirrors the jit asserts).
    let vm = VmContext::new();
    assert_eq!(interp(&vm, &m, "eq_ss_f"), Value::Bool(false));
    assert_eq!(interp(&vm, &m, "eq_fx_t"), Value::Bool(true));
}

#[test]
fn guarded_ordering_on_i64() {
    let m = module_of(&["a"], vec![
        func("lt_t",  vec![ConstI64 { dst: 1, val: -1 }, ConstI64 { dst: 2, val: 1 }, ILt { dst: 0, a: 1, b: 2 }], 0),
        func("lt_f",  vec![ConstI64 { dst: 1, val: 1 }, ConstI64 { dst: 2, val: -1 }, ILt { dst: 0, a: 1, b: 2 }], 0),
        func("ge_t",  vec![ConstI64 { dst: 1, val: 3 }, ConstI64 { dst: 2, val: 3 }, IGe { dst: 0, a: 1, b: 2 }], 0),
        func("lt_ss", vec![ConstStr { dst: 1, idx: 0 }, ConstI64 { dst: 2, val: 1 }, ILt { dst: 0, a: 1, b: 2 }], 0),
    ]);
    #[cfg(feature = "jit")]
    {
        both_engines(&m, "lt_t", &b!(true));
        both_engines(&m, "lt_f", &b!(false));
        both_engines(&m, "ge_t", &b!(true));
    }
    // Str < I64 falls to the helper and fails with the type mismatch in
    // either form the engines surface it (Thrown / Err).
    let vm = VmContext::new();
    let idx = m.func_index["lt_ss"];
    match super::test_support::invoke_baseline(&vm, &m, &m.functions[idx], &[]) {
        Ok(crate::exec::outcome::ExecOutcome::Thrown(_)) | Err(_) => {}
        other => panic!("expected throw, got {other:?}"),
    }
}

#[test]
fn guarded_add_sub_mul_on_i64_and_str() {
    let m = module_of(&["ab", "cd", "x"], vec![
        func("add_wrap", vec![ConstI64 { dst: 1, val: i64::MAX }, ConstI64 { dst: 2, val: 1 }, IAdd { dst: 0, a: 1, b: 2 }], 0),
        func("sub",     vec![ConstI64 { dst: 1, val: 7 }, ConstI64 { dst: 2, val: 3 }, ISub { dst: 0, a: 1, b: 2 }], 0),
        func("mul",     vec![ConstI64 { dst: 1, val: 6 }, ConstI64 { dst: 2, val: 7 }, IMul { dst: 0, a: 1, b: 2 }], 0),
        func("add_ss",  vec![ConstStr { dst: 1, idx: 0 }, ConstStr { dst: 2, idx: 1 }, IAdd { dst: 0, a: 1, b: 2 }], 0),
        func("add_si",  vec![ConstStr { dst: 1, idx: 2 }, ConstI64 { dst: 2, val: 5 }, IAdd { dst: 0, a: 1, b: 2 }], 0),
    ]);
    #[cfg(feature = "jit")]
    {
        both_engines(&m, "add_wrap", &k!(i64::MIN));
        both_engines(&m, "sub", &k!(4));
        both_engines(&m, "mul", &k!(42));
        both_engines(&m, "add_ss", &s!("abcd"));
        both_engines(&m, "add_si", &s!("x5"));
    }
    let vm = VmContext::new();
    assert_eq!(interp(&vm, &m, "add_ss"), s!("abcd"));
    assert_eq!(interp(&vm, &m, "add_si"), s!("x5"));
}

fn mixed_zero_divisor(run: fn(&VmContext, &Module, &str) -> Value) {
    let m = module_of(&[], vec![
        func("quotient", vec![ConstF64 { dst: 1, val: -2.5 }, ConstI64 { dst: 2, val: 0 },
            Instruction::Div { dst: 0, a: 1, b: 2 }], 0),
        func("remainder", vec![ConstF64 { dst: 1, val: 2.5 }, ConstI64 { dst: 2, val: 0 },
            Instruction::Rem { dst: 0, a: 1, b: 2 }], 0),
    ]);
    assert!(matches!(run(&VmContext::new(), &m, "quotient"), Value::F64(n) if n == f64::NEG_INFINITY));
    assert!(matches!(run(&VmContext::new(), &m, "remainder"), Value::F64(n) if n.is_nan()));
}

#[test]
fn interp_widens_mixed_zero_divisor() {
    mixed_zero_divisor(interp);
}

#[cfg(feature = "jit")]
#[test]
fn jit_widens_mixed_zero_divisor() {
    mixed_zero_divisor(jit);
}

#[test]
fn stringification_preserves_the_same_exception_in_both_backends() {
    let vm = VmContext::new();
    let value = vm.heap().alloc_array(vec![Value::I64(12)]);
    let error = || anyhow::Error::new(crate::exec::builtin_abi::BuiltinError::Thrown(value));
    let expected = crate::exec::ops::stringify::thrown(error()).unwrap();
    // SAFETY: the context stays pinned and alive throughout this helper call.
    let status = unsafe { crate::components::bindings::helpers::arith::stringify_failed(&*vm, error()) };
    assert_eq!(status, 1);
    assert_eq!(vm.exec().take_exception(), Some(expected));
    assert_eq!(vm.exec().take_exception(), None);
}

#[test]
fn dynamic_unary_ops_agree_in_place() {
    let m = module_of(&[], vec![
        func("neg_min", vec![ConstI64 { dst: 0, val: i64::MIN }, Instruction::Neg { dst: 0, src: 0 }], 0),
        func("neg_float", vec![ConstF64 { dst: 0, val: 2.5 }, Instruction::Neg { dst: 0, src: 0 }], 0),
        func("complement", vec![ConstI64 { dst: 0, val: 42 }, Instruction::BitNot { dst: 0, src: 0 }], 0),
    ]);
    both_engines(&m, "neg_min", &Value::I64(i64::MIN));
    both_engines(&m, "neg_float", &Value::F64(-2.5));
    both_engines(&m, "complement", &Value::I64(!42));
}

#[test]
fn invalid_unary_operands_are_internal_and_preserve_destination() {
    use crate::components::bindings::{helpers::arith::{jit_bit_not, jit_neg}, runtime::frame::JitFrame};
    for op in [jit_neg, jit_bit_not] {
        for (dst, src, diagnostic) in [(1, 0, "expected"), (1, 99, "%99"), (99, 1, "%99")] {
            let vm = VmContext::new();
            let mut frame = JitFrame::new(&vm, 2, &[Value::Null, Value::I64(42)]);
            // SAFETY: both pointers live through this call. The helper checks the indices.
            let status = unsafe { op(&mut frame, &*vm, dst, src) };
            assert_eq!(status, 1);
            assert_eq!(frame.regs[1], Value::I64(42));
            assert!(crate::exec::stack_guard::is_fatal(&vm));
            assert!(matches!(vm.exec().take_exception(), Some(Value::Str(s)) if s.contains(diagnostic)));
        }
    }
}

#[test]
fn dynamic_logical_ops_only_read_required_operands() {
    use Instruction::{And, ConstBool, Not, Or};
    let m = module_of(&[], vec![
        func("and_skip", vec![ConstBool { dst: 0, val: false }, ConstNull { dst: 1 }, And { dst: 0, a: 0, b: 1 }], 0),
        func("or_skip", vec![ConstBool { dst: 0, val: true }, ConstNull { dst: 1 }, Or { dst: 0, a: 0, b: 1 }], 0),
        func("not", vec![ConstBool { dst: 0, val: true }, Not { dst: 0, src: 0 }], 0),
    ]);
    both_engines(&m, "and_skip", &Value::Bool(false));
    both_engines(&m, "or_skip", &Value::Bool(true));
    both_engines(&m, "not", &Value::Bool(false));
}

#[test]
fn dynamic_logical_ops_reject_invalid_required_operands() {
    use crate::components::bindings::{helpers::arith::{jit_and, jit_or}, runtime::frame::JitFrame};
    for (op, left) in [jit_and, jit_or].into_iter().zip([true, false]) {
        for rhs in [1, 99] {
            let vm = VmContext::new();
            let mut frame = JitFrame::new(&vm, 2, &[Value::Bool(left), Value::Null]);
            // SAFETY: the pointers are live. Dynamic helpers validate register indices.
            let status = unsafe { op(&mut frame, &*vm, 0, 0, rhs) };
            assert_eq!(status, 1);
            assert_eq!(frame.regs[0], Value::Bool(left));
            assert!(crate::exec::stack_guard::is_fatal(&vm));
            assert!(matches!(vm.exec().take_exception(), Some(Value::Str(s)) if s.contains(&format!("%{rhs}"))));
        }
    }
}

#[test]
fn invalid_binary_operands_are_internal_and_preserve_destination() {
    use crate::components::bindings::{helpers::arith::*, runtime::frame::JitFrame};
    for op in [jit_add, jit_sub, jit_mul, jit_lt, jit_le, jit_gt, jit_ge,
               jit_bit_and, jit_bit_or, jit_bit_xor, jit_shl, jit_shr] {
        for (dst, a, b) in [(1, 0, 1), (1, 99, 1), (1, 1, 99), (99, 1, 1)] {
            let vm = VmContext::new();
            let mut frame = JitFrame::new(&vm, 2, &[Value::Null, Value::I64(42)]);
            // SAFETY: both pointers remain live and the helper validates register indices.
            let status = unsafe { op(&mut frame, &*vm, dst, a, b) };
            assert_eq!(status, 1);
            assert_eq!(frame.regs[1], Value::I64(42));
            assert!(crate::exec::stack_guard::is_fatal(&vm));
            let Some(Value::Str(message)) = vm.exec().take_exception() else { panic!("missing diagnostic") };
            if a != 0 { assert!(message.contains("%99")); }
        }
    }
}

#[test]
fn binary_helpers_read_both_operands_before_overwriting_a_source() {
    use crate::components::bindings::{helpers::arith::*, runtime::frame::JitFrame};
    let vm = VmContext::new();
    for (op, rhs, expected) in [
        (jit_mul as unsafe fn(_, _, _, _, _) -> _, Value::F64(0.5), Value::F64(1.5)),
        (jit_shl, Value::I64(65), Value::I64(6)),
        (jit_ge, Value::I64(3), Value::Bool(true)),
    ] {
        let mut frame = JitFrame::new(&vm, 2, &[Value::I64(3), rhs]);
        // SAFETY: both pointers remain live and both registers exist.
        assert_eq!(unsafe { op(&mut frame, &*vm, 1, 0, 1) }, 0);
        assert_eq!(frame.regs[1], expected);
    }
}

#[test]
fn stringify_internal_failures_are_not_managed_throws() {
    let vm = VmContext::new();
    let error = anyhow::anyhow!("broken stringify dispatch");
    // SAFETY: the VM remains alive throughout the helper call.
    let status = unsafe { crate::components::bindings::helpers::arith::stringify_failed(&*vm, error) };
    assert_eq!(status, 1);
    assert!(crate::exec::stack_guard::is_fatal(&vm));
    assert!(matches!(vm.exec().take_exception(), Some(Value::Str(s)) if s.contains("broken stringify dispatch")));
}

#[cfg(feature = "jit")]
#[test]
fn mixed_add_uses_the_callables_module_name_on_either_side() {
    use crate::components::bindings::{helpers::arith::jit_add, runtime::frame::JitFrame};
    let m = module_of(&[], vec![func("target", vec![ConstNull { dst: 0 }], 0)]);
    let vm = VmContext::new();
    let _rt = super::test_support::install(&vm, &m, crate::config::runtime_config().jit_config()).expect("install");
    let callable = Value::FuncRef(crate::object::tokens::FnId(0));
    for (a, b, expected) in [(0, 1, "!<fn target>"), (1, 0, "<fn target>!")] {
        let mut frame = JitFrame::new(&vm, 2, &[s!("!"), callable]);
        // SAFETY: both pointers remain live, and the destination aliases a valid source.
        assert_eq!(unsafe { jit_add(&mut frame, &*vm, 1, a, b) }, 0);
        assert!(matches!(&frame.regs[1], Value::Str(s) if s.as_str() == expected), "{:?}", frame.regs[1]);
    }
}

#[test]
fn guarded_add_rejects_broken_tags_and_preserves_unsigned_formatting() {
    use crate::components::bindings::helpers::arith::{jit_add_str, jit_add_str_u64};
    let text = s!("!");
    let mut out = Value::Null;
    for first in [0, 1] {
        let vm = VmContext::new();
        // SAFETY: all slots and the VM live through each call, with a distinct output.
        let status = unsafe { jit_add_str_u64(&*vm, &Value::I64(-1), &text, &mut out, first) };
        assert_eq!(status, 0);
        let expected = if first == 0 { "!18446744073709551615" } else { "18446744073709551615!" };
        assert!(matches!(&out, Value::Str(s) if s.as_str() == expected));
        out = Value::Null;
        let status = unsafe {
            if first == 0 { jit_add_str(&*vm, &Value::Null, &text, &mut out) }
            else { jit_add_str_u64(&*vm, &Value::Null, &text, &mut out, first) }
        };
        assert_eq!(status, 1);
        assert_eq!(out, Value::Null);
        assert!(crate::exec::stack_guard::is_fatal(&vm));
    }
}

#[test]
fn invalid_string_operations_are_internal_and_preserve_destination() {
    use crate::components::bindings::{helpers::value::{jit_str_concat, jit_to_str}, runtime::frame::JitFrame};
    for (dst, a, b) in [(0, 0, Some(1)), (0, 99, Some(1)), (0, 1, Some(99)),
                        (99, 1, Some(1)), (0, 99, None), (99, 1, None)] {
        let vm = VmContext::new();
        let mut frame = JitFrame::new(&vm, 2, &[Value::I64(42), s!("ok")]);
        // SAFETY: frame and VM outlive the call. Register indices are checked by the helpers.
        let status = unsafe {
            match b {
                Some(b) => jit_str_concat(&mut frame, &*vm, dst, a, b),
                None => jit_to_str(&mut frame, &*vm, dst, a),
            }
        };
        assert_eq!(status, 1);
        assert_eq!(frame.regs[0], Value::I64(42));
        assert!(crate::exec::stack_guard::is_fatal(&vm));
        let Some(Value::Str(message)) = vm.exec().take_exception() else { panic!("missing failure") };
        assert!(message.contains(if a == 0 { "expected two strings" } else { "%99" }));
    }
}

#[test]
fn string_helpers_allow_in_place_writes() {
    use crate::components::bindings::{helpers::value::{jit_str_concat, jit_to_str}, runtime::frame::JitFrame};
    let vm = VmContext::new();
    let mut frame = JitFrame::new(&vm, 2, &[Value::I64(42), s!("!")]);
    // SAFETY: the slots are valid and the VM and frame outlive both calls.
    unsafe {
        assert_eq!(jit_to_str(&mut frame, &*vm, 0, 0), 0);
        assert_eq!(jit_str_concat(&mut frame, &*vm, 1, 0, 1), 0);
    }
    assert!(matches!(&frame.regs[1], Value::Str(s) if s.as_str() == "42!"));
}

#[cfg(feature = "jit")]
#[test]
fn ordered_comparisons_nan_in_native_and_dynamic_paths() {
    use crate::zpkg::IrType;
    for hint in [IrType::F64, IrType::Unknown] {
        for cmp in [Instruction::Le { dst: 0, a: 1, b: 2 }, Instruction::Ge { dst: 0, a: 2, b: 1 }] {
            let mut f = func("nan", vec![
                ConstF64 { dst: 1, val: f64::NAN }, ConstF64 { dst: 2, val: 1.0 }, cmp,
            ], 0);
            f.reg_types = Box::new([IrType::Bool, hint, hint]);
            both_engines(&module_of(&[], vec![f]), "nan", &Value::Bool(false));
        }
    }
}

#[cfg(feature = "jit")]
#[test]
fn mixed_equality_widens_unsigned_payloads_before_comparing() {
    use crate::zpkg::IrType;
    for hint in [IrType::Unknown, IrType::F64] {
        for (peer, equal) in [(-1.0, false), (u64::MAX as f64, true), (f64::NAN, false)] {
            for (cmp, expected) in [
                (IEq { dst: 0, a: 1, b: 2 }, equal),
                (INe { dst: 0, a: 2, b: 1 }, !equal),
            ] {
                let mut f = func("mixed", vec![
                    ConstI64 { dst: 1, val: -1 }, ConstF64 { dst: 2, val: peer }, cmp,
                ], 0);
                f.reg_types = Box::new([IrType::Bool, IrType::U64, hint]);
                both_engines(&module_of(&[], vec![f]), "mixed", &Value::Bool(expected));
            }
        }
    }
}

#[cfg(feature = "jit")]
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

#[cfg(feature = "jit")]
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
            let mut f = func("wide", vec![
                ConstI64 { dst: 1, val: -1 }, ConstF64 { dst: 2, val: 3.0 }, op,
            ], 0);
            f.reg_types = Box::new([IrType::F64, IrType::U64, hint]);
            both_engines(&module_of(&[], vec![f]), "wide", &Value::F64(expected));
        }
    }
}

#[cfg(feature = "jit")]
#[test]
fn unsigned_division_with_untyped_integer_peer() {
    use crate::zpkg::IrType;
    for (op, expected) in [
        (Instruction::Div { dst: 0, a: 1, b: 2 }, (u64::MAX / 3) as i64),
        (Instruction::Rem { dst: 0, a: 1, b: 2 }, 0),
        (Instruction::Div { dst: 0, a: 2, b: 1 }, 0),
        (Instruction::Rem { dst: 0, a: 2, b: 1 }, 3),
    ] {
        let mut f = func("unsigned", vec![
            ConstI64 { dst: 1, val: -1 }, ConstI64 { dst: 2, val: 3 }, op,
        ], 0);
        f.reg_types = Box::new([IrType::U64, IrType::U64, IrType::Unknown]);
        both_engines(&module_of(&[], vec![f]), "unsigned", &Value::I64(expected));
    }
}

#[cfg(feature = "jit")]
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
        let mut f = func("shift", vec![
            ConstI64 { dst: 1, val: -1 }, ConstI64 { dst: 2, val: count },
            Instruction::Shr { dst: 0, a: 1, b: 2 },
        ], 0);
        f.reg_types = Box::new([lhs, lhs, rhs]);
        both_engines(&module_of(&[], vec![f]), "shift", &Value::I64(expected));
    }
}

#[cfg(feature = "jit")]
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
        let mut f = func("concat", vec![
            ConstI64 { dst: 1, val: -1 }, ConstStr { dst: 2, idx: 0 }, IAdd { dst: 0, a, b },
        ], 0);
        f.reg_types = Box::new([IrType::Str, number, text]);
        both_engines(&module_of(&["!"], vec![f]), "concat", &s!(expected));
    }
}
