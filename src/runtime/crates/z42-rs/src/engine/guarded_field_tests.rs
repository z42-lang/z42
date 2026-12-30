use core::ffi::c_void;

use crate::engine::append::MONO_EMPTY;
use crate::engine::guarded_field::{
    GuardedFieldGet, GUARDED_FIELD_OP_LOAD, GUARDED_FIELD_OP_LOAD_NE_ZERO, GUARDED_FIELD_OP_TAG_EQ,
    GUARDED_FIELD_OP_TAG_NE,
};
use crate::engine::ir::{IrBlock, IrFunction, IrInsn, IrTerm, IrType};

fn make_unary_ir(blocks: &[IrBlock], insns: &[IrInsn], reg_types: &[IrType]) -> IrFunction {
    IrFunction {
        param_count: 1,
        max_reg: 8,
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        reg_types_ptr: reg_types.as_ptr(),
        reg_types_len: reg_types.len(),
        ..IrFunction::EMPTY
    }
}

#[test]
fn recognizes_tag_eq_and_ne_predicates() {
    let tag_ic = 0x1000usize as *const c_void;
    let insns_eq = [
        IrInsn::FieldGet { dst: 1, obj: 0, name_idx: 0, ic_ptr: tag_ic },
        IrInsn::ConstI32 { dst: 2, val: 6 },
        IrInsn::Eq { dst: 3, a: 1, b: 2 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 3,
        terminator: IrTerm::RetVal { reg: 3 },
    }];
    let reg_types = [IrType::Ref, IrType::I32, IrType::I32, IrType::Bool];
    let ir = make_unary_ir(&blocks, &insns_eq, &reg_types);
    let got = GuardedFieldGet::from_ir(&ir, 8).expect("should match TagEq");
    assert_eq!(got.tag_ic, tag_ic);
    assert_eq!(got.expected, 6);
    assert_eq!(got.op, GUARDED_FIELD_OP_TAG_EQ);
    assert_eq!(got.fast_mono_and_meta(), (MONO_EMPTY, 0));

    let insns_ne = [
        IrInsn::FieldGet { dst: 1, obj: 0, name_idx: 0, ic_ptr: tag_ic },
        IrInsn::ConstI32 { dst: 2, val: 0 },
        IrInsn::Ne { dst: 3, a: 1, b: 2 },
    ];
    let ir_ne = make_unary_ir(&blocks, &insns_ne, &reg_types);
    let got_ne = GuardedFieldGet::from_ir(&ir_ne, 8).expect("should match TagNe");
    assert_eq!(got_ne.op, GUARDED_FIELD_OP_TAG_NE);
    assert_eq!(got_ne.expected, 0);
}

#[test]
fn recognizes_guarded_field_load_and_ne_zero() {
    let tag_ic = 0x1000usize as *const c_void;
    let val_ic = 0x2000usize as *const c_void;
    let insns_load = [
        IrInsn::FieldGet { dst: 1, obj: 0, name_idx: 0, ic_ptr: tag_ic },
        IrInsn::ConstI32 { dst: 2, val: 2 },
        IrInsn::Ne { dst: 3, a: 1, b: 2 },
        IrInsn::FieldGet { dst: 4, obj: 0, name_idx: 1, ic_ptr: val_ic },
    ];
    let blocks_load = [
        IrBlock {
            insns_start: 0,
            insns_len: 3,
            terminator: IrTerm::BrCond { cond: 3, true_target: 1, false_target: 2 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 0,
            terminator: IrTerm::Throw { reg: 0, linear_offset: 0 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 1,
            terminator: IrTerm::RetVal { reg: 4 },
        },
    ];
    let reg_types = [IrType::Ref, IrType::I32, IrType::I32, IrType::Bool, IrType::I64];
    let ir_load = make_unary_ir(&blocks_load, &insns_load, &reg_types);
    let got = GuardedFieldGet::from_ir(&ir_load, 8).expect("should match AsLong shape");
    assert_eq!(got.tag_ic, tag_ic);
    assert_eq!(got.val_ic, val_ic);
    assert_eq!(got.expected, 2);
    assert_eq!(got.op, GUARDED_FIELD_OP_LOAD);

    let insns_ne0 = [
        IrInsn::FieldGet { dst: 1, obj: 0, name_idx: 0, ic_ptr: tag_ic },
        IrInsn::ConstI32 { dst: 2, val: 1 },
        IrInsn::Ne { dst: 3, a: 1, b: 2 },
        IrInsn::FieldGet { dst: 4, obj: 0, name_idx: 1, ic_ptr: val_ic },
        IrInsn::ConstI32 { dst: 5, val: 0 },
        IrInsn::Ne { dst: 6, a: 4, b: 5 },
    ];
    let blocks_ne0 = [
        IrBlock {
            insns_start: 0,
            insns_len: 3,
            terminator: IrTerm::BrCond { cond: 3, true_target: 1, false_target: 2 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 0,
            terminator: IrTerm::Throw { reg: 0, linear_offset: 0 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 3,
            terminator: IrTerm::RetVal { reg: 6 },
        },
    ];
    let reg_types_b = [
        IrType::Ref,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
    ];
    let ir_ne0 = make_unary_ir(&blocks_ne0, &insns_ne0, &reg_types_b);
    let got_ne0 = GuardedFieldGet::from_ir(&ir_ne0, 8).expect("should match AsBool shape");
    assert_eq!(got_ne0.op, GUARDED_FIELD_OP_LOAD_NE_ZERO);
    assert_eq!(got_ne0.expected, 1);

    // Reject functions with exceptions or non-1 param count.
    let mut bad = ir_load;
    bad.exceptions_len = 1;
    assert!(GuardedFieldGet::from_ir(&bad, 8).is_none());
    let mut bad2 = ir_load;
    bad2.param_count = 2;
    assert!(GuardedFieldGet::from_ir(&bad2, 8).is_none());

    let mut eligible_flag = ir_ne0;
    eligible_flag.method_flags = crate::engine::ir::IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE;
    assert!(GuardedFieldGet::from_ir(&eligible_flag, 8).is_some());

    let mut no_inline = ir_ne0;
    no_inline.method_flags = 1;
    assert!(GuardedFieldGet::from_ir(&no_inline, 8).is_none());
}
