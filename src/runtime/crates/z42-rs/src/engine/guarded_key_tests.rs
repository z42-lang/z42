use core::ffi::c_void;

use crate::engine::guarded_key::GuardedKeyGet;
use crate::engine::ir::{IrBlock, IrFunction, IrInsn, IrTerm, IrType};

fn make_binary_ir(blocks: &[IrBlock], insns: &[IrInsn], reg_types: &[IrType]) -> IrFunction {
    IrFunction {
        param_count: 2,
        max_reg: reg_types.len() as u32,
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
fn recognizes_tag_and_max_linear_guarded_key_get() {
    let tag_ic = 0x100usize as *const c_void;
    let count_ic = 0x200usize as *const c_void;
    let keys_ic = 0x300usize as *const c_void;
    let items_ic = 0x400usize as *const c_void;
    // r0=this, r1=key, r2=tag, r3=6, r4=ne, r5=n, r6=8, r7=gt, r8=keys, r9=i,
    // r10=lt, r11=k, r12=eq, r13=items, r14=val, r15=one
    let reg_types = [
        IrType::Ref,
        IrType::Str,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::Ref,
        IrType::I32,
        IrType::Bool,
        IrType::Str,
        IrType::Bool,
        IrType::Ref,
        IrType::Ref,
        IrType::I32,
    ];
    let insns = [
        // b0: tag guard
        IrInsn::FieldGet { dst: 2, obj: 0, ic_ptr: tag_ic, name_idx: 0 },
        IrInsn::ConstI32 { dst: 3, val: 6 },
        IrInsn::Ne { dst: 4, a: 2, b: 3 },
        // b2: n = this._count; if (n > 8) goto b3 else b4
        IrInsn::FieldGet { dst: 5, obj: 0, ic_ptr: count_ic, name_idx: 1 },
        IrInsn::ConstI32 { dst: 6, val: 8 },
        IrInsn::Gt { dst: 7, a: 5, b: 6 },
        // b4: keys = this._keys; i = 0; br b5
        IrInsn::FieldGet { dst: 8, obj: 0, ic_ptr: keys_ic, name_idx: 2 },
        IrInsn::ConstI32 { dst: 9, val: 0 },
        // b5 (hdr): lt = i < n; br.cond lt, b6, b9
        IrInsn::Lt { dst: 10, a: 9, b: 5 },
        // b6 (body): k = keys[i]; eq = k == key; br.cond eq, b7, b8
        IrInsn::ArrayGet { dst: 11, arr: 8, idx: 9, erased: 0 },
        IrInsn::Eq { dst: 12, a: 11, b: 1 },
        // b7 (hit): items = this._items; val = items[i]; ret val
        IrInsn::FieldGet { dst: 13, obj: 0, ic_ptr: items_ic, name_idx: 3 },
        IrInsn::ArrayGet { dst: 14, arr: 13, idx: 9, erased: 0 },
        // b8 (step): one = 1; i = i + one; br b5
        IrInsn::ConstI32 { dst: 15, val: 1 },
        IrInsn::Add { dst: 9, a: 9, b: 15 },
    ];
    let blocks = [
        IrBlock { insns_start: 0, insns_len: 3, terminator: IrTerm::BrCond { cond: 4, true_target: 1, false_target: 2 } },
        IrBlock { insns_start: 3, insns_len: 0, terminator: IrTerm::Throw { reg: 0, linear_offset: 0 } },
        IrBlock { insns_start: 3, insns_len: 3, terminator: IrTerm::BrCond { cond: 7, true_target: 3, false_target: 4 } },
        IrBlock { insns_start: 6, insns_len: 0, terminator: IrTerm::Throw { reg: 0, linear_offset: 0 } },
        IrBlock { insns_start: 6, insns_len: 2, terminator: IrTerm::Br { target: 5 } },
        IrBlock { insns_start: 8, insns_len: 1, terminator: IrTerm::BrCond { cond: 10, true_target: 6, false_target: 9 } },
        IrBlock { insns_start: 9, insns_len: 2, terminator: IrTerm::BrCond { cond: 12, true_target: 7, false_target: 8 } },
        IrBlock { insns_start: 11, insns_len: 2, terminator: IrTerm::RetVal { reg: 14 } },
        IrBlock { insns_start: 13, insns_len: 2, terminator: IrTerm::Br { target: 5 } },
        IrBlock { insns_start: 15, insns_len: 0, terminator: IrTerm::Throw { reg: 0, linear_offset: 0 } },
    ];
    let ir = make_binary_ir(&blocks, &insns, &reg_types);
    let gk = GuardedKeyGet::from_ir(&ir, reg_types.len() as u32).expect("should match");
    assert_eq!(gk.tag_guard, Some((tag_ic, 6)));
    assert_eq!(gk.count, count_ic);
    assert_eq!(gk.keys, keys_ic);
    assert_eq!(gk.items, items_ic);
    assert_eq!(gk.max_linear, 8);
}

#[test]
fn rejects_wrong_step_or_wrong_key_param() {
    let count_ic = 0x200usize as *const c_void;
    let keys_ic = 0x300usize as *const c_void;
    let items_ic = 0x400usize as *const c_void;
    let reg_types = [
        IrType::Ref,
        IrType::Str,
        IrType::I32,
        IrType::Ref,
        IrType::I32,
        IrType::Bool,
        IrType::Str,
        IrType::Bool,
        IrType::Ref,
        IrType::Ref,
        IrType::I32,
    ];
    // Step by 2 instead of 1 -> must be rejected.
    let insns = [
        IrInsn::FieldGet { dst: 2, obj: 0, ic_ptr: count_ic, name_idx: 0 },
        IrInsn::FieldGet { dst: 3, obj: 0, ic_ptr: keys_ic, name_idx: 1 },
        IrInsn::ConstI32 { dst: 4, val: 0 },
        IrInsn::Lt { dst: 5, a: 4, b: 2 },
        IrInsn::ArrayGet { dst: 6, arr: 3, idx: 4, erased: 0 },
        IrInsn::Eq { dst: 7, a: 6, b: 1 },
        IrInsn::FieldGet { dst: 8, obj: 0, ic_ptr: items_ic, name_idx: 2 },
        IrInsn::ArrayGet { dst: 9, arr: 8, idx: 4, erased: 0 },
        IrInsn::ConstI32 { dst: 10, val: 2 },
        IrInsn::Add { dst: 4, a: 4, b: 10 },
    ];
    let blocks = [
        IrBlock { insns_start: 0, insns_len: 3, terminator: IrTerm::Br { target: 1 } },
        IrBlock { insns_start: 3, insns_len: 1, terminator: IrTerm::BrCond { cond: 5, true_target: 2, false_target: 5 } },
        IrBlock { insns_start: 4, insns_len: 2, terminator: IrTerm::BrCond { cond: 7, true_target: 3, false_target: 4 } },
        IrBlock { insns_start: 6, insns_len: 2, terminator: IrTerm::RetVal { reg: 9 } },
        IrBlock { insns_start: 8, insns_len: 2, terminator: IrTerm::Br { target: 1 } },
        IrBlock { insns_start: 10, insns_len: 0, terminator: IrTerm::Throw { reg: 0, linear_offset: 0 } },
    ];
    let ir = make_binary_ir(&blocks, &insns, &reg_types);
    assert!(GuardedKeyGet::from_ir(&ir, reg_types.len() as u32).is_none());
}

#[test]
fn recognizes_loop_rotated_guarded_key_get() {
    let tag_ic = 0x100usize as *const c_void;
    let count_ic = 0x200usize as *const c_void;
    let keys_ic = 0x300usize as *const c_void;
    let items_ic = 0x400usize as *const c_void;
    let reg_types = [
        IrType::Ref,
        IrType::Str,
        IrType::I32,
        IrType::I64,
        IrType::Bool,
        IrType::I32,
        IrType::I64,
        IrType::Bool,
        IrType::Ref,
        IrType::I64,
        IrType::I64,
        IrType::Bool,
        IrType::Str,
        IrType::Bool,
        IrType::Ref,
        IrType::Ref,
        IrType::Bool,
    ];
    let insns = [
        // b0: tag guard
        IrInsn::FieldGet { dst: 2, obj: 0, ic_ptr: tag_ic, name_idx: 0 },
        IrInsn::ConstI64 { dst: 3, val: 6 },
        IrInsn::Ne { dst: 4, a: 2, b: 3 },
        // b2: n = this._count; if (n > 8) goto b3 else b4
        IrInsn::FieldGet { dst: 5, obj: 0, ic_ptr: count_ic, name_idx: 1 },
        IrInsn::ConstI64 { dst: 6, val: 8 },
        IrInsn::Gt { dst: 7, a: 5, b: 6 },
        // b4 (rotated preheader): keys = this._keys; i = 0; one = 1; lt = i < n; br.cond lt, b5, b8
        IrInsn::FieldGet { dst: 8, obj: 0, ic_ptr: keys_ic, name_idx: 2 },
        IrInsn::ConstI64 { dst: 9, val: 0 },
        IrInsn::ConstI64 { dst: 10, val: 1 },
        IrInsn::Lt { dst: 11, a: 9, b: 5 },
        // b5 (body): k = keys[i]; eq = k == key; br.cond eq, b6, b7
        IrInsn::ArrayGet { dst: 12, arr: 8, idx: 9, erased: 0 },
        IrInsn::Eq { dst: 13, a: 12, b: 1 },
        // b6 (hit): items = this._items; val = items[i]; ret val
        IrInsn::FieldGet { dst: 14, obj: 0, ic_ptr: items_ic, name_idx: 3 },
        IrInsn::ArrayGet { dst: 15, arr: 14, idx: 9, erased: 0 },
        // b7 (rotated latch): i = i + one; lt2 = i < n; br.cond lt2, b5, b8
        IrInsn::Add { dst: 9, a: 9, b: 10 },
        IrInsn::Lt { dst: 16, a: 9, b: 5 },
    ];
    let blocks = [
        IrBlock { insns_start: 0, insns_len: 3, terminator: IrTerm::BrCond { cond: 4, true_target: 1, false_target: 2 } },
        IrBlock { insns_start: 3, insns_len: 0, terminator: IrTerm::Throw { reg: 0, linear_offset: 0 } },
        IrBlock { insns_start: 3, insns_len: 3, terminator: IrTerm::BrCond { cond: 7, true_target: 3, false_target: 4 } },
        IrBlock { insns_start: 6, insns_len: 0, terminator: IrTerm::Throw { reg: 0, linear_offset: 0 } },
        IrBlock { insns_start: 6, insns_len: 4, terminator: IrTerm::BrCond { cond: 11, true_target: 5, false_target: 8 } },
        IrBlock { insns_start: 10, insns_len: 2, terminator: IrTerm::BrCond { cond: 13, true_target: 6, false_target: 7 } },
        IrBlock { insns_start: 12, insns_len: 2, terminator: IrTerm::RetVal { reg: 15 } },
        IrBlock { insns_start: 14, insns_len: 2, terminator: IrTerm::BrCond { cond: 16, true_target: 5, false_target: 8 } },
        IrBlock { insns_start: 16, insns_len: 0, terminator: IrTerm::Throw { reg: 0, linear_offset: 0 } },
    ];
    let ir = make_binary_ir(&blocks, &insns, &reg_types);
    let gk = GuardedKeyGet::from_ir(&ir, reg_types.len() as u32).expect("should match rotated");
    assert_eq!(gk.tag_guard, Some((tag_ic, 6)));
    assert_eq!(gk.count, count_ic);
    assert_eq!(gk.keys, keys_ic);
    assert_eq!(gk.items, items_ic);
    assert_eq!(gk.max_linear, 8);
}

