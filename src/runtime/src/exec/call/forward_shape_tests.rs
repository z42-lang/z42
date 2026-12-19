//! Exact shapes for native forwarding and integer instance methods.
//! End-to-end dispatch is covered by the inheritance and native golden tests.

use super::builtin_forward;
use crate::metadata::Function;
use crate::zpkg::ir::{BasicBlock, BuiltinInsn, CallInsn, Instruction, Terminator};
use crate::zpkg::ir::ExecMode;

fn wrapper(name: &str, params: usize, args: &[u32], ret: Option<u32>) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: "T.C.F".into(),
        param_count: params,
        ret_type: "i64".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![Instruction::Builtin(Box::new(BuiltinInsn {
                dst: params as u32,
                name: name.into(),
                args: args.into(),
            }))],
            terminator: Terminator::Ret { reg: ret },
        }],
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

#[test]
fn exact_wrapper_forwards_to_its_builtin() {
    let id = crate::vm::core_catalog().id_of("__str_char_at").expect("builtin exists").0;
    assert_eq!(builtin_forward(&wrapper("__str_char_at", 2, &[0, 1], Some(2)), crate::vm::core_catalog()), Some(id));
    // void wrapper (`builtin …; ret`) also qualifies.
    assert_eq!(builtin_forward(&wrapper("__str_char_at", 2, &[0, 1], None), crate::vm::core_catalog()), Some(id));
}

#[test]
fn anything_but_an_exact_wrapper_is_rejected() {
    // Arguments reordered / dropped / extra.
    assert_eq!(builtin_forward(&wrapper("__str_char_at", 2, &[1, 0], Some(2)), crate::vm::core_catalog()), None);
    assert_eq!(builtin_forward(&wrapper("__str_char_at", 2, &[0], Some(2)), crate::vm::core_catalog()), None);
    assert_eq!(builtin_forward(&wrapper("__str_char_at", 1, &[0, 1], Some(1)), crate::vm::core_catalog()), None);
    // Returns something other than the builtin's result.
    assert_eq!(builtin_forward(&wrapper("__str_char_at", 2, &[0, 1], Some(0)), crate::vm::core_catalog()), None);
    // Unknown builtin name: no id to dispatch → keep the ordinary call.
    assert_eq!(builtin_forward(&wrapper("__no_such_builtin", 2, &[0, 1], Some(2)), crate::vm::core_catalog()), None);
    // Extra instruction in the body.
    let mut f = wrapper("__str_char_at", 2, &[0, 1], Some(2));
    f.blocks[0].instructions.push(Instruction::Builtin(Box::new(BuiltinInsn {
        dst: 3, name: "__str_char_at".into(), args: vec![0, 1].into(),
    })));
    assert_eq!(builtin_forward(&f, crate::vm::core_catalog()), None);
}

fn call_wrapper(name: &str, target: &str, params: usize, args: &[u32]) -> Function {
    let mut f = wrapper("__str_char_at", params, args, Some(params as u32));
    f.name = name.to_string();
    f.blocks[0].instructions = vec![Instruction::Call(Box::new(CallInsn {
        dst: params as u32, func: target.into(), args: args.into(), method_type_args: Box::new([]),
    }))];
    f
}

#[test]
fn chained_wrapper_forwards_only_within_its_own_type() {
    use super::chained_forward;
    let f = call_wrapper("Std.String.get_Item", "Std.String.CharAt", 2, &[0, 1]);
    assert_eq!(chained_forward(&f, |n| (n == "Std.String.CharAt").then_some(7)), Some(7));
    // Target is not a forwarder.
    assert_eq!(chained_forward(&f, |_| None), None);
    // Target in another type: its static-constructor barrier would be skipped.
    let g = call_wrapper("Std.String.get_Item", "Std.Other.CharAt", 2, &[0, 1]);
    assert_eq!(chained_forward(&g, |_| Some(7)), None);
    // Overload keys (`$arity$sig`) still compare by owning type.
    let h = call_wrapper("Std.String.Sub$1$int", "Std.String.Substring$2$int$int", 2, &[0, 1]);
    assert_eq!(chained_forward(&h, |_| Some(7)), Some(7));
    // Arguments not forwarded verbatim.
    let k = call_wrapper("Std.String.get_Item", "Std.String.CharAt", 2, &[1, 0]);
    assert_eq!(chained_forward(&k, |_| Some(7)), None);
}

fn integer_method(op: Instruction) -> Function {
    use crate::zpkg::ir::reg_type::IrType::{I64, Ref};
    let mut f = wrapper("unused", 2, &[], Some(3));
    f.max_reg = 4;
    f.reg_types = Box::new([Ref, I64, I64, I64]);
    f.blocks[0].instructions = vec![Instruction::ConstI64 { dst: 2, val: 3 }, op];
    f
}

#[test]
fn integer_leaf_keeps_operand_order_and_wrapping() {
    use super::integer_leaf;
    use Instruction::*;
    for (op, expected) in [
        (Add { dst: 3, a: 1, b: 2 }, 8),
        (Sub { dst: 3, a: 1, b: 2 }, 2),
        (Sub { dst: 3, a: 2, b: 1 }, -2),
        (Mul { dst: 3, a: 1, b: 2 }, 15),
        (BitAnd { dst: 3, a: 1, b: 2 }, 1),
        (BitOr { dst: 3, a: 1, b: 2 }, 7),
        (BitXor { dst: 3, a: 1, b: 2 }, 6),
    ] {
        assert_eq!(integer_leaf(&integer_method(op)).unwrap().eval(5), expected);
    }
    let add = integer_method(Add { dst: 3, a: 1, b: 2 });
    assert_eq!(integer_leaf(&add).unwrap().eval(i64::MAX), i64::MIN + 2);
}

#[test]
fn integer_leaf_requires_exact_shape_and_permitted_inlining() {
    use super::integer_leaf;
    use crate::zpkg::ir::{METHOD_FLAG_NO_INLINING, METHOD_FLAG_NO_OPTIMIZATION, METHOD_FLAG_SRET};
    let mut f = integer_method(Instruction::Add { dst: 3, a: 1, b: 2 });
    for flag in [METHOD_FLAG_NO_INLINING, METHOD_FLAG_NO_OPTIMIZATION, METHOD_FLAG_SRET] {
        f.method_flags = flag;
        assert!(integer_leaf(&f).is_none());
    }
    f.method_flags = 0;
    f.is_static = true;
    assert!(integer_leaf(&f).is_none());
    f.is_static = false;
    f.params_from = 1;
    assert!(integer_leaf(&f).is_none());
    f.params_from = 0xff;
    f.reg_types[1] = crate::zpkg::ir::reg_type::IrType::Unknown;
    assert!(integer_leaf(&f).is_none());
    f.reg_types[1] = crate::zpkg::ir::reg_type::IrType::I64;
    assert!(integer_leaf(&f).is_some());
    f.blocks[0].terminator = Terminator::Ret { reg: Some(1) };
    assert!(integer_leaf(&f).is_none());
    f.blocks[0].terminator = Terminator::Ret { reg: Some(3) };
    f.blocks[0].instructions.push(Instruction::ConstNull { dst: 2 });
    assert!(integer_leaf(&f).is_none());
    assert!(integer_leaf(&integer_method(Instruction::Sub { dst: 3, a: 0, b: 2 })).is_none());
    assert!(integer_leaf(&integer_method(Instruction::Div { dst: 3, a: 2, b: 1 })).is_none());
}

#[test]
fn cached_integer_shape_follows_definition_changes() {
    use super::integer_leaf;
    let mut f = integer_method(Instruction::Sub { dst: 3, a: 1, b: 2 });
    assert_eq!(integer_leaf(&f).unwrap().eval(7), 4);
    f.blocks[0].instructions[1] = Instruction::Sub { dst: 3, a: 2, b: 1 };
    assert_eq!(integer_leaf(&f).unwrap().eval(7), -4);
    f.blocks[0].instructions[1] = Instruction::Div { dst: 3, a: 2, b: 1 };
    assert!(integer_leaf(&f).is_none());
}

#[test]
fn integer_leaf_recognizes_identity_and_eq_shapes() {
    use super::integer_leaf;
    use crate::object::Value;
    use crate::zpkg::ir::reg_type::IrType;

    let mut id_fn = integer_method(Instruction::Add { dst: 3, a: 1, b: 2 });
    id_fn.param_count = 1;
    id_fn.reg_types = Box::from([IrType::I32]);
    id_fn.blocks[0].instructions.clear();
    id_fn.blocks[0].terminator = Terminator::Ret { reg: Some(0) };
    let id_leaf = integer_leaf(&id_fn).expect("identity leaf");
    assert!(id_leaf.is_nullary());
    assert!(id_leaf.uses_i64_receiver());
    assert_eq!(id_leaf.eval_i64_receiver(42, None), Some(Value::I64(42)));

    let mut eq_fn = integer_method(Instruction::Add { dst: 3, a: 1, b: 2 });
    eq_fn.param_count = 2;
    eq_fn.reg_types = Box::from([IrType::I32, IrType::I32, IrType::Bool]);
    eq_fn.blocks[0].instructions = vec![Instruction::Eq { dst: 2, a: 0, b: 1 }];
    eq_fn.blocks[0].terminator = Terminator::Ret { reg: Some(2) };
    let eq_leaf = integer_leaf(&eq_fn).expect("eq leaf");
    assert!(!eq_leaf.is_nullary());
    assert!(eq_leaf.uses_i64_receiver());
    assert_eq!(eq_leaf.eval_i64_receiver(7, Some(7)), Some(Value::Bool(true)));
    assert_eq!(eq_leaf.eval_i64_receiver(7, Some(8)), Some(Value::Bool(false)));
}
