use core::ffi::c_void;

use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiU32Span};

use super::{GuardedHashLookup, VALUES_NONE_OFFSET};
use crate::engine::ir::{
    IrAuxSite, IrBlock, IrFunction, IrInsn, IrStrIntrinsic, IrTerm, IrType, IrVCallSite,
};

fn make_ir(dict_get: bool, perturb_shift: i64) -> Option<GuardedHashLookup> {
    let mut reg_types = [IrType::I32; 34];
    reg_types[0] = IrType::Ref;
    reg_types[1] = IrType::I32;
    reg_types[8] = IrType::Ref;
    reg_types[19] = IrType::Ref;
    reg_types[22] = IrType::Ref;
    reg_types[24] = if dict_get { IrType::Ref } else { IrType::Bool };

    let strs = [AbiStr::from_str("Length"), AbiStr::from_str("TValue")];
    let eq_args = [1u32];
    let default_args = [0u32, 27u32, 28u32];
    let vcalls = [
        IrVCallSite {
            method: AbiStr::from_str("GetHashCode"),
            args: AbiU32Span::EMPTY,
            mta: AbiOpaqueSpan::EMPTY,
            ic_ptr: core::ptr::null(),
            field_reader_entry_ptr: core::ptr::null(),
            linear_offset: 0,
            has_forwarded_mta: 0,
            str_intrinsic: IrStrIntrinsic::None,
            _pad: [0; 2],
        },
        IrVCallSite {
            method: AbiStr::from_str("Equals"),
            args: AbiU32Span::from_slice(&eq_args),
            mta: AbiOpaqueSpan::EMPTY,
            ic_ptr: core::ptr::null(),
            field_reader_entry_ptr: core::ptr::null(),
            linear_offset: 0,
            has_forwarded_mta: 0,
            str_intrinsic: IrStrIntrinsic::None,
            _pad: [0; 2],
        },
    ];
    let aux = [IrAuxSite::Builtin {
        name: AbiStr::from_str("__class_default"),
        args: AbiU32Span::from_slice(&default_args),
        builtin_id: 0,
    }];

    let ic_index = 0x100usize as *const c_void;
    let ic_hashes = 0x200usize as *const c_void;
    let ic_keys = 0x300usize as *const c_void;
    let ic_values = 0x400usize as *const c_void;
    let ic_len = 0x500usize as *const c_void;

    let mut insns = [IrInsn::ConstNull { dst: 0 }; 35];
    // entry (0..14)
    insns[0] = IrInsn::VCall { dst: 2, obj: 1, site: 0 };
    insns[1] = IrInsn::ConstI64 { dst: 3, val: 31 };
    insns[2] = IrInsn::Shr { dst: 4, a: 2, b: 3 };
    insns[3] = IrInsn::Add { dst: 5, a: 2, b: 4 };
    insns[4] = IrInsn::ConstI64 { dst: 6, val: 0x7FFF_FFFF };
    insns[5] = IrInsn::BitAnd { dst: 7, a: 5, b: 6 };
    insns[6] = IrInsn::FieldGet { dst: 8, obj: 0, ic_ptr: ic_index, name_idx: 0 };
    insns[7] = IrInsn::FieldGet { dst: 9, obj: 8, ic_ptr: ic_len, name_idx: 0 };
    insns[8] = IrInsn::ConstI64 { dst: 10, val: 1 };
    insns[9] = IrInsn::Sub { dst: 11, a: 9, b: 10 };
    insns[10] = IrInsn::BitAnd { dst: 12, a: 7, b: 11 };
    insns[11] = IrInsn::Copy { dst: 13, src: 7 };
    insns[12] = IrInsn::ConstI64 { dst: 15, val: 0 };
    insns[13] = IrInsn::ConstI64 { dst: 30, val: perturb_shift };
    // cond_0 (14..16)
    insns[14] = IrInsn::ArrayGet { dst: 14, arr: 8, idx: 12, erased: 0 };
    insns[15] = IrInsn::Gt { dst: 16, a: 14, b: 15 };
    // then_3 (16..20)
    insns[16] = IrInsn::Sub { dst: 17, a: 14, b: 10 };
    insns[17] = IrInsn::FieldGet { dst: 19, obj: 0, ic_ptr: ic_hashes, name_idx: 0 };
    insns[18] = IrInsn::ArrayGet { dst: 20, arr: 19, idx: 17, erased: 0 };
    insns[19] = IrInsn::Eq { dst: 21, a: 20, b: 7 };
    // and_rhs_6 (20..23)
    insns[20] = IrInsn::FieldGet { dst: 22, obj: 0, ic_ptr: ic_keys, name_idx: 0 };
    insns[21] = IrInsn::ArrayGet { dst: 23, arr: 22, idx: 17, erased: 1 };
    insns[22] = IrInsn::VCall { dst: 18, obj: 23, site: 1 };

    let (found_len, else_start, miss_start, miss_len, step_start) = if dict_get {
        insns[23] = IrInsn::FieldGet { dst: 24, obj: 0, ic_ptr: ic_values, name_idx: 0 };
        insns[24] = IrInsn::ArrayGet { dst: 25, arr: 24, idx: 17, erased: 1 };
        insns[25] = IrInsn::Eq { dst: 26, a: 14, b: 15 };
        insns[26] = IrInsn::ConstI32 { dst: 27, val: 1 };
        insns[27] = IrInsn::ConstStr { dst: 28, idx: 1 };
        insns[28] = IrInsn::Builtin { dst: 29, site: 0 };
        (2u32, 25u32, 26u32, 3u32, 29usize)
    } else {
        insns[23] = IrInsn::ConstBool { dst: 25, val: 1 };
        insns[24] = IrInsn::Eq { dst: 26, a: 14, b: 15 };
        insns[25] = IrInsn::ConstBool { dst: 29, val: 0 };
        (1u32, 24u32, 25u32, 1u32, 26usize)
    };

    insns[step_start] = IrInsn::Shr { dst: 13, a: 13, b: 30 };
    insns[step_start + 1] = IrInsn::Mul { dst: 31, a: 12, b: 30 };
    insns[step_start + 2] = IrInsn::Add { dst: 32, a: 31, b: 13 };
    insns[step_start + 3] = IrInsn::Add { dst: 33, a: 32, b: 10 };
    insns[step_start + 4] = IrInsn::BitAnd { dst: 12, a: 33, b: 11 };

    let blocks = [
        IrBlock { insns_start: 0, insns_len: 14, terminator: IrTerm::Br { target: 1 } },
        IrBlock {
            insns_start: 14,
            insns_len: 2,
            terminator: IrTerm::BrCond { cond: 16, true_target: 2, false_target: 5 },
        },
        IrBlock {
            insns_start: 16,
            insns_len: 4,
            terminator: IrTerm::BrCond { cond: 21, true_target: 3, false_target: 7 },
        },
        IrBlock {
            insns_start: 20,
            insns_len: 3,
            terminator: IrTerm::BrCond { cond: 18, true_target: 4, false_target: 7 },
        },
        IrBlock {
            insns_start: 23,
            insns_len: found_len,
            terminator: IrTerm::RetVal { reg: 25 },
        },
        IrBlock {
            insns_start: else_start,
            insns_len: 1,
            terminator: IrTerm::BrCond { cond: 26, true_target: 6, false_target: 7 },
        },
        IrBlock {
            insns_start: miss_start,
            insns_len: miss_len,
            terminator: IrTerm::RetVal { reg: 29 },
        },
        IrBlock {
            insns_start: step_start as u32,
            insns_len: 5,
            terminator: IrTerm::Br { target: 1 },
        },
    ];
    let ir = IrFunction {
        param_count: 2,
        max_reg: 34,
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: step_start + 5,
        reg_types_ptr: reg_types.as_ptr(),
        reg_types_len: reg_types.len(),
        strs_ptr: strs.as_ptr(),
        strs_len: strs.len(),
        vcall_sites_ptr: vcalls.as_ptr(),
        vcall_sites_len: vcalls.len(),
        aux_sites_ptr: aux.as_ptr(),
        aux_sites_len: aux.len(),
        ..IrFunction::EMPTY
    };
    GuardedHashLookup::from_ir(&ir, 34)
}

#[test]
fn recognizes_hashset_contains_and_dictionary_get_item_shapes() {
    let contains = make_ir(false, 5).expect("HashSet.Contains / Dictionary.ContainsKey shape");
    assert_eq!(contains.index as usize, 0x100);
    assert_eq!(contains.hashes as usize, 0x200);
    assert_eq!(contains.keys as usize, 0x300);
    assert!(contains.values.is_none());
    assert_eq!(VALUES_NONE_OFFSET, 0xFF);

    let get_item = make_ir(true, 5).expect("Dictionary.get_Item shape");
    assert_eq!(get_item.index as usize, 0x100);
    assert_eq!(get_item.hashes as usize, 0x200);
    assert_eq!(get_item.keys as usize, 0x300);
    assert_eq!(get_item.values.map(|p| p as usize), Some(0x400));
}

#[test]
fn rejects_non_canonical_perturb_shift() {
    assert!(make_ir(false, 3).is_none());
    assert!(make_ir(true, 7).is_none());
}
