use core::ffi::c_void;
use core::ptr;

use crate::engine::append::MONO_EMPTY;
use crate::engine::index_get::GuardedIndexGet;
use crate::engine::ir::{IrBlock, IrFunction, IrInsn, IrTerm, IrType};

fn make_short_circuit_ir(
    blocks: &[IrBlock],
    insns: &[IrInsn],
    reg_types: &[IrType],
) -> IrFunction {
    IrFunction {
        param_count: 2,
        max_reg: 10,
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
fn recognizes_short_circuit_list_get_item_shape() {
    let count_ic = 0x1000usize as *const c_void;
    let array_ic = 0x2000usize as *const c_void;
    let insns = [
        // entry (0): %3 = 0; %4 = lt %1, %3
        IrInsn::ConstI64 { dst: 3, val: 0 },
        IrInsn::Lt { dst: 4, a: 1, b: 3 },
        // rhs (1): %5 = field_get %0._count; %2 = ge %1, %5
        IrInsn::FieldGet {
            dst: 5,
            obj: 0,
            name_idx: 0,
            ic_ptr: count_ic,
        },
        IrInsn::Ge { dst: 2, a: 1, b: 5 },
        // short (2): %2 = const.bool true
        IrInsn::ConstBool { dst: 2, val: 1 },
        // tail (5): %8 = field_get %0._items; %9 = array_get %8[%1]
        IrInsn::FieldGet {
            dst: 8,
            obj: 0,
            name_idx: 1,
            ic_ptr: array_ic,
        },
        IrInsn::ArrayGet {
            dst: 9,
            arr: 8,
            idx: 1,
            erased: 1,
        },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 2,
                false_target: 1,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 2,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 1,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 0,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 4,
                false_target: 5,
            },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 0,
            terminator: IrTerm::Throw {
                reg: 0,
                linear_offset: 0,
            },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 2,
            terminator: IrTerm::RetVal { reg: 9 },
        },
    ];
    let reg_types = [
        IrType::Ref,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::Unknown,
        IrType::Unknown,
        IrType::Ref,
        IrType::Unknown,
    ];
    let ir = make_short_circuit_ir(&blocks, &insns, &reg_types);
    let got = GuardedIndexGet::from_ir(&ir, ir.max_reg).expect("should match List.get_Item IR");
    assert_eq!(got.count, count_ic);
    assert_eq!(got.array, array_ic);
    assert_eq!(got.fast_mono_word(), MONO_EMPTY);

    // Reject u64 index parameter (unsigned comparisons do not match `idx < 0 || idx >= count`).
    let mut u64_types = reg_types;
    u64_types[1] = IrType::U64;
    let ir_u64 = make_short_circuit_ir(&blocks, &insns, &u64_types);
    assert!(GuardedIndexGet::from_ir(&ir_u64, ir_u64.max_reg).is_none());

    // Reject exception handlers or non-zero method flags.
    let ir_ex = IrFunction {
        exceptions_len: 1,
        ..ir
    };
    assert!(GuardedIndexGet::from_ir(&ir_ex, ir_ex.max_reg).is_none());
    let ir_flags = IrFunction {
        method_flags: 1,
        ..ir
    };
    assert!(GuardedIndexGet::from_ir(&ir_flags, ir_flags.max_reg).is_none());
}

#[test]
fn recognizes_two_branch_form_and_rejects_wrong_return_reg() {
    let count_ic = 0x3000usize as *const c_void;
    let array_ic = 0x4000usize as *const c_void;
    let insns = [
        IrInsn::ConstI32 { dst: 2, val: 0 },
        IrInsn::Gt { dst: 3, a: 2, b: 1 },
        IrInsn::FieldGet {
            dst: 4,
            obj: 0,
            name_idx: 0,
            ic_ptr: count_ic,
        },
        IrInsn::Le { dst: 5, a: 4, b: 1 },
        IrInsn::FieldGet {
            dst: 6,
            obj: 0,
            name_idx: 1,
            ic_ptr: array_ic,
        },
        IrInsn::ArrayGet {
            dst: 7,
            arr: 6,
            idx: 1,
            erased: 0,
        },
    ];
    let mut blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 3,
                true_target: 2,
                false_target: 1,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 5,
                true_target: 2,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 0,
            terminator: IrTerm::Throw {
                reg: 0,
                linear_offset: 0,
            },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 2,
            terminator: IrTerm::RetVal { reg: 7 },
        },
    ];
    let reg_types = [
        IrType::Ref,
        IrType::I64,
        IrType::I64,
        IrType::Bool,
        IrType::I32,
        IrType::Bool,
        IrType::Ref,
        IrType::I32,
    ];
    let ir = IrFunction {
        param_count: 2,
        max_reg: 8,
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        reg_types_ptr: reg_types.as_ptr(),
        reg_types_len: reg_types.len(),
        ..IrFunction::EMPTY
    };
    let got = GuardedIndexGet::from_ir(&ir, ir.max_reg).expect("should match 2-branch form");
    assert_eq!(got.count, count_ic);
    assert_eq!(got.array, array_ic);

    // Wrong return register must be rejected.
    blocks[3].terminator = IrTerm::RetVal { reg: 6 };
    let bad = IrFunction {
        blocks_ptr: blocks.as_ptr(),
        ..ir
    };
    assert!(GuardedIndexGet::from_ir(&bad, bad.max_reg).is_none());
    assert!(ptr::eq(count_ic, got.count));
}

#[test]
fn recognizes_tag_guarded_index_get_shape() {
    let tag_ic = 0x3000usize as *const c_void;
    let count_ic = 0x1000usize as *const c_void;
    let array_ic = 0x2000usize as *const c_void;
    let insns = [
        // b0: tag guard: %2 = this._kind; %3 = 5; %4 = ne %2, %3; br.cond %4, b4(throw), b1
        IrInsn::FieldGet {
            dst: 2,
            obj: 0,
            name_idx: 0,
            ic_ptr: tag_ic,
        },
        IrInsn::ConstI32 { dst: 3, val: 5 },
        IrInsn::Ne { dst: 4, a: 2, b: 3 },
        // b1: %5 = 0; %6 = lt %1, %5
        IrInsn::ConstI32 { dst: 5, val: 0 },
        IrInsn::Lt { dst: 6, a: 1, b: 5 },
        // b2: %7 = this._count; %8 = ge %1, %7
        IrInsn::FieldGet {
            dst: 7,
            obj: 0,
            name_idx: 1,
            ic_ptr: count_ic,
        },
        IrInsn::Ge { dst: 8, a: 1, b: 7 },
        // b3 (tail): %9 = this._items; %10 = arr[%1]
        IrInsn::FieldGet {
            dst: 9,
            obj: 0,
            name_idx: 2,
            ic_ptr: array_ic,
        },
        IrInsn::ArrayGet {
            dst: 10,
            arr: 9,
            idx: 1,
            erased: 0,
        },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 3,
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 4,
                false_target: 1,
            },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 6,
                true_target: 4,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 8,
                true_target: 4,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 7,
            insns_len: 2,
            terminator: IrTerm::RetVal { reg: 10 },
        },
        IrBlock {
            insns_start: 9,
            insns_len: 0,
            terminator: IrTerm::Throw {
                reg: 0,
                linear_offset: 0,
                message: crate::engine::ir::AbiStr::EMPTY,
            },
        },
    ];
    let reg_types = [IrType::Ref, IrType::I32];
    let mut ir = make_short_circuit_ir(&blocks, &insns, &reg_types);
    ir.max_reg = 11;
    let got = GuardedIndexGet::from_ir(&ir, 11).expect("should match tag-guarded index_get");
    assert_eq!(got.tag_guard, Some((tag_ic, 5)));
    assert_eq!(got.count, count_ic);
    assert_eq!(got.array, array_ic);
    assert_eq!(got.fast_mono_word(), MONO_EMPTY);
}

