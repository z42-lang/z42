use super::*;
use crate::engine::ir::IrBlock;

#[test]
fn signed_int_results_wrap_before_widening_only_for_i32() {
    let types = [IrType::I32, IrType::I64, IrType::U32, IrType::U64];
    let n = i64::from(i32::MAX) + 1;
    assert_eq!(int_result(&types, 0, n), -n);
    for dst in 1..=4 {
        assert_eq!(int_result(&types, dst, n), n);
    }
    assert_eq!(numeric_result(&types, 0, AbiValue::from_i64(n)), AbiValue::from_i64(-n));
    let other = AbiValue::from_f64(n as f64);
    assert_eq!(numeric_result(&types, 0, other), other);
}

#[test]
fn wrapping_int_arithmetic_and_div_edge_cases() {
    assert_eq!(
        add_numeric(AbiValue::from_i64(i64::MAX), AbiValue::from_i64(1), false),
        Ok(AbiValue::from_i64(i64::MIN))
    );
    assert_eq!(
        sub_numeric(AbiValue::from_i64(i64::MIN), AbiValue::from_i64(1), false),
        Ok(AbiValue::from_i64(i64::MAX))
    );
    assert_eq!(
        neg_numeric(AbiValue::from_i64(i64::MIN)),
        Ok(AbiValue::from_i64(i64::MIN))
    );
    assert_eq!(
        div_numeric(AbiValue::from_i64(10), AbiValue::from_i64(0), false),
        Err(ScalarError::DivByZero)
    );
    assert_eq!(
        rem_numeric(AbiValue::from_i64(10), AbiValue::from_i64(0), true),
        Err(ScalarError::DivByZero)
    );
    assert_eq!(
        div_numeric(AbiValue::from_i64(i64::MIN), AbiValue::from_i64(-1), false),
        Ok(AbiValue::from_i64(i64::MIN))
    );
    assert_eq!(
        rem_numeric(AbiValue::from_i64(i64::MIN), AbiValue::from_i64(-1), false),
        Ok(AbiValue::from_i64(0))
    );
    assert_eq!(
        div_numeric(AbiValue::from_i64(-1), AbiValue::from_i64(10), true),
        Ok(AbiValue::from_i64(1_844_674_407_370_955_161))
    );
    assert_eq!(
        rem_numeric(AbiValue::from_i64(-1), AbiValue::from_i64(10), true),
        Ok(AbiValue::from_i64(5))
    );
    let str_val = AbiValue { tag: value_tag::STR, _pad: [0; 7], payload: 1 };
    assert_eq!(
        add_numeric(str_val, AbiValue::from_i64(1), false),
        Err(ScalarError::FallbackToRuntime)
    );
}

#[test]
fn u64_domain_shifts_and_comparisons_with_nan() {
    assert_eq!(
        shr(AbiValue::from_i64(-1), AbiValue::from_i64(1), false),
        Ok(AbiValue::from_i64(-1))
    );
    assert_eq!(
        shr(AbiValue::from_i64(-1), AbiValue::from_i64(1), true),
        Ok(AbiValue::from_i64(i64::MAX))
    );
    assert_eq!(
        shl(AbiValue::from_i64(1), AbiValue::from_i64(64)),
        Ok(AbiValue::from_i64(1))
    );

    // Unsigned vs signed comparison: -1i64 as u64 == u64::MAX > 1
    assert_eq!(
        eval_cmp_primitive(CmpOp::Gt, AbiValue::from_i64(-1), AbiValue::from_i64(1), false),
        Ok(false)
    );
    assert_eq!(
        eval_cmp_primitive(CmpOp::Gt, AbiValue::from_i64(-1), AbiValue::from_i64(1), true),
        Ok(true)
    );
    // NaN ordered comparisons are false; NaN != NaN is true
    let nan = AbiValue::from_f64(f64::NAN);
    assert_eq!(eval_cmp_primitive(CmpOp::Lt, nan, nan, false), Ok(false));
    assert_eq!(eval_cmp_primitive(CmpOp::Le, nan, nan, false), Ok(false));
    assert_eq!(eval_cmp_primitive(CmpOp::Eq, nan, nan, false), Ok(false));
    assert_eq!(eval_cmp_primitive(CmpOp::Ne, nan, nan, false), Ok(true));
    // Mixed numeric equality
    assert_eq!(
        eval_cmp_primitive(CmpOp::Eq, AbiValue::from_i64(5), AbiValue::from_f64(5.0), false),
        Ok(true)
    );
    assert_eq!(
        eval_cmp_primitive(CmpOp::Eq, AbiValue::from_char('A'), AbiValue::from_i64(65), false),
        Ok(true)
    );
    // Heap string equality falls back to runtime
    let s = AbiValue { tag: value_tag::STR, _pad: [0; 7], payload: 1 };
    assert_eq!(
        eval_cmp_primitive(CmpOp::Eq, s, s, false),
        Err(ScalarError::FallbackToRuntime)
    );
}

#[test]
fn primitive_conversions_cover_u64_saturation_and_errors() {
    assert_eq!(
        convert_primitive(AbiValue::from_i64(-1), type_tag::F64, false),
        Ok(AbiValue::from_f64(-1.0))
    );
    assert_eq!(
        convert_primitive(AbiValue::from_i64(-1), type_tag::F64, true),
        Ok(AbiValue::from_f64(u64::MAX as f64))
    );
    assert_eq!(
        convert_primitive(AbiValue::from_f64(-1.0), type_tag::U64, false),
        Ok(AbiValue::from_i64(0))
    );
    assert_eq!(
        convert_primitive(AbiValue::from_i64(0xD800), type_tag::CHAR, false),
        Err(ScalarError::InvalidUnicodeScalar)
    );
    assert_eq!(
        convert_primitive(AbiValue::NULL, type_tag::I32, false),
        Err(ScalarError::NullUnbox)
    );
    assert_eq!(
        convert_primitive(AbiValue::NULL, type_tag::OBJECT, false),
        Ok(AbiValue::NULL)
    );
    let boxed = AbiValue { tag: value_tag::BOXED_STRUCT, _pad: [0; 7], payload: 1 };
    assert_eq!(
        convert_primitive(boxed, type_tag::I32, false),
        Err(ScalarError::FallbackToRuntime)
    );
}

#[test]
fn scalar_int_leaf_matches_vcall_and_unary_static_shapes() {
    use crate::engine::ir::IrBlock;

    let types = [IrType::Ref, IrType::I32, IrType::I64, IrType::I64];
    let block = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 3 },
    }];
    let make_vcall = |insns: &[IrInsn], flags: u32| IrFunction {
        param_count: 2,
        method_flags: flags,
        reg_types_ptr: types.as_ptr(),
        reg_types_len: types.len(),
        blocks_ptr: block.as_ptr(),
        blocks_len: block.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };

    for (op, expected) in [
        (IrInsn::Add { dst: 3, a: 1, b: 2 }, 8),
        (IrInsn::Sub { dst: 3, a: 1, b: 2 }, 2),
        (IrInsn::Sub { dst: 3, a: 2, b: 1 }, -2),
        (IrInsn::Mul { dst: 3, a: 1, b: 2 }, 15),
        (IrInsn::BitAnd { dst: 3, a: 1, b: 2 }, 1),
        (IrInsn::BitOr { dst: 3, a: 1, b: 2 }, 7),
        (IrInsn::BitXor { dst: 3, a: 1, b: 2 }, 6),
    ] {
        let insns = [IrInsn::ConstI64 { dst: 2, val: 3 }, op];
        let ir = make_vcall(&insns, IR_METHOD_FLAG_VCALL_FORWARD);
        let leaf = ScalarIntLeaf::from_vcall_ir(&ir).unwrap();
        assert_eq!(leaf.eval(5), expected);
        // Without VCALL_FORWARD flag, Core has not vetted metadata constraints.
        assert!(ScalarIntLeaf::from_vcall_ir(&make_vcall(&insns, 0)).is_none());
    }

    // Wrapping overflow and rejection of trapping Div.
    let add_insns = [IrInsn::ConstI32 { dst: 2, val: 1 }, IrInsn::Add { dst: 3, a: 1, b: 2 }];
    let add_leaf = ScalarIntLeaf::from_vcall_ir(&make_vcall(&add_insns, IR_METHOD_FLAG_VCALL_FORWARD)).unwrap();
    assert_eq!(add_leaf.eval(i64::MAX), i64::MIN);

    let max = i64::from(i32::MAX);
    let narrow_types = [IrType::Ref, IrType::I32, IrType::I32, IrType::I32];
    let narrow = IrFunction {
        reg_types_ptr: narrow_types.as_ptr(),
        ..make_vcall(&add_insns, IR_METHOD_FLAG_VCALL_FORWARD)
    };
    let narrow_leaf = ScalarIntLeaf::from_vcall_ir(&narrow).unwrap();
    assert_eq!(narrow_leaf.eval(max), i64::from(i32::MIN));
    assert_eq!(add_leaf.eval(max), max + 1);
    for (leaf, op) in [(add_leaf, PIC_OP_ADD), (narrow_leaf, PIC_OP_ADD | PIC_ARITH_I32)] {
        assert_eq!(ScalarIntLeaf::decode_pic_word(leaf.pack_pic_word(17).unwrap()), (17, op, 1));
    }

    let div_insns = [IrInsn::ConstI64 { dst: 2, val: 2 }, IrInsn::Div { dst: 3, a: 1, b: 2 }];
    assert!(ScalarIntLeaf::from_vcall_ir(&make_vcall(&div_insns, IR_METHOD_FLAG_VCALL_FORWARD)).is_none());

    // Static unary shape: param in %0, literal in %1, result in %2.
    let static_types = [IrType::I32, IrType::I64, IrType::I32];
    let static_block = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let static_insns = [
        IrInsn::ConstI64 { dst: 1, val: 10 },
        IrInsn::Sub { dst: 2, a: 1, b: 0 },
    ];
    let static_ir = IrFunction {
        param_count: 1,
        method_flags: 0,
        reg_types_ptr: static_types.as_ptr(),
        reg_types_len: static_types.len(),
        blocks_ptr: static_block.as_ptr(),
        blocks_len: static_block.len(),
        insns_ptr: static_insns.as_ptr(),
        insns_len: static_insns.len(),
        ..IrFunction::EMPTY
    };
    let static_leaf = ScalarIntLeaf::from_unary_static_ir(&static_ir).unwrap();
    assert_eq!(static_leaf.eval(3), 7);
}

#[test]
fn scalar_int_leaf_nullary_const_and_pic_word_roundtrip() {
    use crate::engine::ir::IrBlock;

    let types = [IrType::Ref, IrType::I32];
    let block = [IrBlock {
        insns_start: 0,
        insns_len: 1,
        terminator: IrTerm::RetVal { reg: 1 },
    }];
    let insns = [IrInsn::ConstI32 { dst: 1, val: -42 }];
    let ir = IrFunction {
        param_count: 1,
        method_flags: IR_METHOD_FLAG_VCALL_FORWARD,
        reg_types_ptr: types.as_ptr(),
        reg_types_len: types.len(),
        blocks_ptr: block.as_ptr(),
        blocks_len: block.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };
    let leaf = ScalarIntLeaf::from_vcall_ir(&ir).unwrap();
    assert!(leaf.is_nullary());
    assert_eq!(leaf.eval(999), -42);

    // Nullary Const packs cleanly even for type_id == 0 and negative literals.
    let w0 = leaf.pack_pic_word(0).unwrap();
    assert_ne!(w0, VCALL_LEAF_PIC_EMPTY);
    assert_eq!(ScalarIntLeaf::decode_pic_word(w0), (0, PIC_OP_CONST, -42));

    // Sub(3) normalizes to Add(-3) so JIT uses a single Add fast path.
    let sub_leaf = ScalarIntLeaf {
        i32_result: false,
        literal: 3,
        op: IntLeafOp::Sub,
    };
    let w_sub = sub_leaf.pack_pic_word(17).unwrap();
    assert_eq!(ScalarIntLeaf::decode_pic_word(w_sub), (17, PIC_OP_ADD, -3));

    // Boundary i28 values pack and decode losslessly; out-of-range and UNRESOLVED reject.
    let min_leaf = ScalarIntLeaf {
        i32_result: false,
        literal: -(1i64 << 27),
        op: IntLeafOp::Add,
    };
    let max_leaf = ScalarIntLeaf {
        i32_result: false,
        literal: (1i64 << 27) - 1,
        op: IntLeafOp::BitXor,
    };
    assert_eq!(
        ScalarIntLeaf::decode_pic_word(min_leaf.pack_pic_word(5).unwrap()),
        (5, PIC_OP_ADD, -(1i64 << 27))
    );
    assert_eq!(
        ScalarIntLeaf::decode_pic_word(max_leaf.pack_pic_word(6).unwrap()),
        (6, PIC_OP_BIT_XOR, (1i64 << 27) - 1)
    );
    assert!(min_leaf.pack_pic_word(u32::MAX).is_none());
    assert!(ScalarIntLeaf {
        i32_result: false,
        literal: 1i64 << 27,
        op: IntLeafOp::Add,
    }
    .pack_pic_word(1)
    .is_none());
    assert!(ScalarIntLeaf {
        i32_result: false,
        literal: i64::MIN,
        op: IntLeafOp::Sub,
    }
    .pack_pic_word(1)
    .is_none());
}

#[test]
fn vcall_leaf_recognizes_identity_and_eq_for_integer_receivers() {
    let empty: [IrInsn; 0] = [];
    let blk_id = [IrBlock {
        insns_start: 0,
        insns_len: 0,
        terminator: IrTerm::RetVal { reg: 0 },
    }];
    let ty_i32 = [IrType::I32];
    let ir_id = IrFunction {
        param_count: 1,
        method_flags: IR_METHOD_FLAG_VCALL_FORWARD,
        reg_types_ptr: ty_i32.as_ptr(),
        reg_types_len: ty_i32.len(),
        blocks_ptr: blk_id.as_ptr(),
        blocks_len: blk_id.len(),
        insns_ptr: empty.as_ptr(),
        insns_len: 0,
        ..IrFunction::EMPTY
    };
    let id_leaf = ScalarIntLeaf::from_vcall_ir(&ir_id).unwrap();
    assert_eq!(id_leaf.op, IntLeafOp::Identity);
    assert!(id_leaf.is_nullary());
    assert!(id_leaf.uses_i64_receiver());
    assert!(!id_leaf.returns_bool());
    let wid = id_leaf.pack_pic_word(0xFFFE_0001).unwrap();
    assert_eq!(
        ScalarIntLeaf::decode_pic_word(wid),
        (0xFFFE_0001, PIC_OP_IDENTITY, 0)
    );

    // z42c emits IrType::Ref for `this` on all instance methods (including Int32.GetHashCode);
    // runtime tag guards restrict PIC_OP_IDENTITY execution to Value::I64 receivers.
    let ty_ref = [IrType::Ref];
    let ir_ref_id = IrFunction {
        reg_types_ptr: ty_ref.as_ptr(),
        reg_types_len: ty_ref.len(),
        ..ir_id
    };
    assert_eq!(ScalarIntLeaf::from_vcall_ir(&ir_ref_id).unwrap().op, IntLeafOp::Identity);

    // `return this == other;` on integer receiver & argument returning Bool.
    let eq_insns = [IrInsn::Eq {
        dst: 2,
        a: 0,
        b: 1,
    }];
    let blk_eq = [IrBlock {
        insns_start: 0,
        insns_len: 1,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let ty_eq = [IrType::I32, IrType::I32, IrType::Bool];
    let ir_eq = IrFunction {
        param_count: 2,
        method_flags: IR_METHOD_FLAG_VCALL_FORWARD,
        reg_types_ptr: ty_eq.as_ptr(),
        reg_types_len: ty_eq.len(),
        blocks_ptr: blk_eq.as_ptr(),
        blocks_len: blk_eq.len(),
        insns_ptr: eq_insns.as_ptr(),
        insns_len: eq_insns.len(),
        ..IrFunction::EMPTY
    };
    let eq_leaf = ScalarIntLeaf::from_vcall_ir(&ir_eq).unwrap();
    assert_eq!(eq_leaf.op, IntLeafOp::Eq);
    assert!(!eq_leaf.is_nullary());
    assert!(eq_leaf.uses_i64_receiver());
    assert!(eq_leaf.returns_bool());
    let weq = eq_leaf.pack_pic_word(0xFFFE_0001).unwrap();
    assert_eq!(
        ScalarIntLeaf::decode_pic_word(weq),
        (0xFFFE_0001, PIC_OP_EQ_I64, 0)
    );

    // Non-integer arg must reject Eq leaf.
    let ty_bad_eq = [IrType::I32, IrType::Ref, IrType::Bool];
    let ir_bad_eq = IrFunction {
        reg_types_ptr: ty_bad_eq.as_ptr(),
        reg_types_len: ty_bad_eq.len(),
        ..ir_eq
    };
    assert!(ScalarIntLeaf::from_vcall_ir(&ir_bad_eq).is_none());
}

#[test]
fn vcall_field_expr_matches_nullary_and_unary_shapes() {
    use core::ffi::c_void;
    use crate::engine::ir::IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE;

    let dummy0 = 0x1000usize as *const c_void;
    let dummy1 = 0x2000usize as *const c_void;

    // 0-arg: `return this.capacity - this.top;` with Unknown FieldGet result types.
    let n_insns = [
        IrInsn::FieldGet { dst: 1, obj: 0, ic_ptr: dummy0, name_idx: 0 },
        IrInsn::FieldGet { dst: 2, obj: 0, ic_ptr: dummy1, name_idx: 1 },
        IrInsn::Sub { dst: 3, a: 1, b: 2 },
    ];
    let n_blk = [IrBlock { insns_start: 0, insns_len: 3, terminator: IrTerm::RetVal { reg: 3 } }];
    let n_ty = [IrType::Ref, IrType::Unknown, IrType::Unknown, IrType::I32];
    let ir_n = IrFunction {
        param_count: 1,
        method_flags: IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE,
        reg_types_ptr: n_ty.as_ptr(),
        reg_types_len: n_ty.len(),
        blocks_ptr: n_blk.as_ptr(),
        blocks_len: n_blk.len(),
        insns_ptr: n_insns.as_ptr(),
        insns_len: n_insns.len(),
        ..IrFunction::EMPTY
    };
    assert_eq!(
        VCallFieldExpr::from_vcall_ir(&ir_n),
        Some(VCallFieldExpr::NullaryFieldBinOp {
            op: FieldExprOp::Sub,
            ic0: dummy0,
            ic1: dummy1,
            i32_result: true,
        })
    );

    // 0-arg reversed operand order: `b - a` swaps (ic0, ic1).
    let n_rev = [
        IrInsn::FieldGet { dst: 1, obj: 0, ic_ptr: dummy0, name_idx: 0 },
        IrInsn::FieldGet { dst: 2, obj: 0, ic_ptr: dummy1, name_idx: 1 },
        IrInsn::Sub { dst: 3, a: 2, b: 1 },
    ];
    let ir_n_rev = IrFunction { insns_ptr: n_rev.as_ptr(), ..ir_n };
    assert_eq!(
        VCallFieldExpr::from_vcall_ir(&ir_n_rev),
        Some(VCallFieldExpr::NullaryFieldBinOp {
            op: FieldExprOp::Sub,
            ic0: dummy1,
            ic1: dummy0,
            i32_result: true,
        })
    );

    // 1-arg: `return arg0 + this.Step;`
    let u_insns = [
        IrInsn::FieldGet { dst: 2, obj: 0, ic_ptr: dummy0, name_idx: 0 },
        IrInsn::Add { dst: 3, a: 1, b: 2 },
    ];
    let u_blk = [IrBlock { insns_start: 0, insns_len: 2, terminator: IrTerm::RetVal { reg: 3 } }];
    let u_ty = [IrType::Ref, IrType::I32, IrType::Unknown, IrType::I32];
    let ir_u = IrFunction {
        param_count: 2,
        method_flags: IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE,
        reg_types_ptr: u_ty.as_ptr(),
        reg_types_len: u_ty.len(),
        blocks_ptr: u_blk.as_ptr(),
        blocks_len: u_blk.len(),
        insns_ptr: u_insns.as_ptr(),
        insns_len: u_insns.len(),
        ..IrFunction::EMPTY
    };
    assert_eq!(
        VCallFieldExpr::from_vcall_ir(&ir_u),
        Some(VCallFieldExpr::UnaryFieldBinOp {
            op: FieldExprOp::Add,
            ic0: dummy0,
            i32_result: true,
        })
    );

    // 1-arg reversed subtraction: `return this.Limit - arg0;`
    let u_rsub = [
        IrInsn::FieldGet { dst: 2, obj: 0, ic_ptr: dummy0, name_idx: 0 },
        IrInsn::Sub { dst: 3, a: 2, b: 1 },
    ];
    let ir_u_rsub = IrFunction { insns_ptr: u_rsub.as_ptr(), ..ir_u };
    assert_eq!(
        VCallFieldExpr::from_vcall_ir(&ir_u_rsub),
        Some(VCallFieldExpr::UnaryFieldBinOp {
            op: FieldExprOp::ReverseSub,
            ic0: dummy0,
            i32_result: true,
        })
    );

    // Reject without eligibility flag or with exceptions.
    assert!(VCallFieldExpr::from_vcall_ir(&IrFunction { method_flags: 0, ..ir_u }).is_none());
    assert!(VCallFieldExpr::from_vcall_ir(&IrFunction { exceptions_len: 1, ..ir_u }).is_none());
    assert!(VCallFieldExpr::from_vcall_ir(&IrFunction { method_flags: 0, ..ir_n }).is_none());
}

#[test]
fn vcall_field_expr_matches_f64_arg_field_and_str_len_shapes() {
    use core::ffi::c_void;
    use crate::engine::ir::{IrStrIntrinsic, IrVCallSite, IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE};
    use crate::engine::layout::VmLayout;
    use crate::engine::scalar::{
        FIELD_EXPR_ARG_FIELD_BIT, FIELD_EXPR_F64_BIT, FIELD_EXPR_I32_RESULT_BIT,
        FIELD_EXPR_OP_SHIFT, FIELD_EXPR_STR_LEN_BIT,
    };
    use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiU32Span};

    let dummy0 = 0x1000usize as *const c_void;
    let layout: VmLayout = unsafe { core::mem::zeroed() };

    // 1-arg F64 leaf: `return arg0 + 5.0;`
    let f64_insns = [
        IrInsn::ConstF64 { dst: 2, val: 5.0 },
        IrInsn::Add { dst: 3, a: 1, b: 2 },
    ];
    let f64_blk = [IrBlock { insns_start: 0, insns_len: 2, terminator: IrTerm::RetVal { reg: 3 } }];
    let f64_ty = [IrType::Ref, IrType::F64, IrType::F64, IrType::F64];
    let ir_f64 = IrFunction {
        param_count: 2,
        method_flags: IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE,
        reg_types_ptr: f64_ty.as_ptr(),
        reg_types_len: f64_ty.len(),
        blocks_ptr: f64_blk.as_ptr(),
        blocks_len: f64_blk.len(),
        insns_ptr: f64_insns.as_ptr(),
        insns_len: f64_insns.len(),
        ..IrFunction::EMPTY
    };
    let expr_f64 = VCallFieldExpr::from_vcall_ir(&ir_f64).expect("match UnaryF64Leaf");
    assert_eq!(
        expr_f64,
        VCallFieldExpr::UnaryF64Leaf { op: FieldExprOp::Add, imm_bits: 5.0f64.to_bits() }
    );
    let (meta, pay) = unsafe { expr_f64.resolve_slot(&layout, 7, None) }.expect("encode f64 slot");
    assert_eq!(meta & 0xFFFF_FFFF, 7);
    assert_ne!(meta & FIELD_EXPR_F64_BIT, 0);
    assert_eq!((meta >> FIELD_EXPR_OP_SHIFT) & 0xF, FieldExprOp::Add as u64);
    assert_eq!(pay, 5.0f64.to_bits());

    // Reversed F64 subtraction: `return 3.0 - arg0;`
    let f64_rsub = [
        IrInsn::ConstF64 { dst: 2, val: 3.0 },
        IrInsn::Sub { dst: 3, a: 2, b: 1 },
    ];
    assert_eq!(
        VCallFieldExpr::from_vcall_ir(&IrFunction { insns_ptr: f64_rsub.as_ptr(), ..ir_f64 }),
        Some(VCallFieldExpr::UnaryF64Leaf {
            op: FieldExprOp::ReverseSub,
            imm_bits: 3.0f64.to_bits(),
        })
    );
    // Reject non-F64 arg and Div.
    let f64_bad_ty = [IrType::Ref, IrType::I32, IrType::F64, IrType::F64];
    assert!(VCallFieldExpr::from_vcall_ir(&IrFunction {
        reg_types_ptr: f64_bad_ty.as_ptr(),
        ..ir_f64
    })
    .is_none());
    let f64_div = [
        IrInsn::ConstF64 { dst: 2, val: 2.0 },
        IrInsn::Div { dst: 3, a: 1, b: 2 },
    ];
    assert!(VCallFieldExpr::from_vcall_ir(&IrFunction {
        insns_ptr: f64_div.as_ptr(),
        ..ir_f64
    })
    .is_none());

    // 1-arg arg.field <op> imm16: `return arg0.Amount - 1;`
    let af_insns = [
        IrInsn::FieldGet { dst: 2, obj: 1, ic_ptr: dummy0, name_idx: 0 },
        IrInsn::ConstI64 { dst: 3, val: 1 },
        IrInsn::Sub { dst: 4, a: 2, b: 3 },
    ];
    let af_blk = [IrBlock { insns_start: 0, insns_len: 3, terminator: IrTerm::RetVal { reg: 4 } }];
    let af_ty = [IrType::Ref, IrType::Ref, IrType::Unknown, IrType::I64, IrType::I32];
    let ir_af = IrFunction {
        param_count: 2,
        method_flags: IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE,
        reg_types_ptr: af_ty.as_ptr(),
        reg_types_len: af_ty.len(),
        blocks_ptr: af_blk.as_ptr(),
        blocks_len: af_blk.len(),
        insns_ptr: af_insns.as_ptr(),
        insns_len: af_insns.len(),
        ..IrFunction::EMPTY
    };
    assert_eq!(
        VCallFieldExpr::from_vcall_ir(&ir_af),
        Some(VCallFieldExpr::UnaryArgFieldConstOp {
            op: FieldExprOp::Sub,
            ic0: dummy0,
            imm: 1,
            i32_result: true,
        })
    );
    // Reject out-of-range i16 constant and null ic_ptr.
    let af_big = [
        IrInsn::FieldGet { dst: 2, obj: 1, ic_ptr: dummy0, name_idx: 0 },
        IrInsn::ConstI64 { dst: 3, val: i64::from(i16::MAX) + 1 },
        IrInsn::Add { dst: 4, a: 2, b: 3 },
    ];
    assert!(VCallFieldExpr::from_vcall_ir(&IrFunction { insns_ptr: af_big.as_ptr(), ..ir_af }).is_none());
    let af_null = [
        IrInsn::FieldGet { dst: 2, obj: 1, ic_ptr: core::ptr::null(), name_idx: 0 },
        IrInsn::ConstI64 { dst: 3, val: 1 },
        IrInsn::Add { dst: 4, a: 2, b: 3 },
    ];
    assert!(VCallFieldExpr::from_vcall_ir(&IrFunction { insns_ptr: af_null.as_ptr(), ..ir_af }).is_none());
    assert_eq!(FIELD_EXPR_ARG_FIELD_BIT & FIELD_EXPR_F64_BIT, 0);

    // 1-arg str.Length <op> imm: `return arg0.Length + 1;`
    let vs = [IrVCallSite {
        method: AbiStr::EMPTY,
        args: AbiU32Span::EMPTY,
        mta: AbiOpaqueSpan::EMPTY,
        ic_ptr: core::ptr::null(),
        field_reader_entry_ptr: core::ptr::null(),
        linear_offset: 0,
        has_forwarded_mta: 0,
        str_intrinsic: IrStrIntrinsic::Length,
        _pad: [0; 2],
    }];
    let sl_insns = [
        IrInsn::VCall { dst: 2, obj: 1, site: 0 },
        IrInsn::ConstI64 { dst: 3, val: 1 },
        IrInsn::Add { dst: 4, a: 2, b: 3 },
    ];
    let sl_ty = [IrType::Ref, IrType::Str, IrType::Unknown, IrType::I64, IrType::I32];
    let ir_sl = IrFunction {
        param_count: 2,
        method_flags: IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE,
        reg_types_ptr: sl_ty.as_ptr(),
        reg_types_len: sl_ty.len(),
        blocks_ptr: af_blk.as_ptr(),
        blocks_len: af_blk.len(),
        insns_ptr: sl_insns.as_ptr(),
        insns_len: sl_insns.len(),
        vcall_sites_ptr: vs.as_ptr(),
        vcall_sites_len: vs.len(),
        ..IrFunction::EMPTY
    };
    let expr_sl = VCallFieldExpr::from_vcall_ir(&ir_sl).expect("match UnaryStrLenConstOp");
    assert_eq!(
        expr_sl,
        VCallFieldExpr::UnaryStrLenConstOp { op: FieldExprOp::Add, imm: 1, i32_result: true }
    );
    let (sl_meta, sl_pay) = unsafe { expr_sl.resolve_slot(&layout, 11, None) }.expect("encode str len slot");
    assert_eq!(sl_meta & 0xFFFF_FFFF, 11);
    assert_ne!(sl_meta & FIELD_EXPR_STR_LEN_BIT, 0);
    assert_ne!(sl_meta & FIELD_EXPR_I32_RESULT_BIT, 0);
    assert_eq!((sl_meta >> FIELD_EXPR_OP_SHIFT) & 0xF, FieldExprOp::Add as u64);
    assert_eq!(sl_pay, 1);

    // Reject non-Length intrinsic.
    let vs_bad = [IrVCallSite { str_intrinsic: IrStrIntrinsic::ByteLength, ..vs[0] }];
    assert!(VCallFieldExpr::from_vcall_ir(&IrFunction {
        vcall_sites_ptr: vs_bad.as_ptr(),
        ..ir_sl
    })
    .is_none());
}

