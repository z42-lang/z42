extern crate std;

use core::ffi::c_void;
#[cfg(target_pointer_width = "64")]
use core::sync::atomic::{AtomicU64, Ordering};

use super::GuardedAppend;
use crate::engine::ir::{IrBlock, IrFunction, IrInsn, IrTerm, IR_VERSION};
#[cfg(target_pointer_width = "64")]
use crate::engine::layout::VmLayout;
#[cfg(target_pointer_width = "64")]
use z42_abi::types::{value_tag, AbiValue};

fn field_get(dst: u32, obj: u32, ic_ptr: *const c_void) -> IrInsn {
    IrInsn::FieldGet {
        dst,
        obj,
        name_idx: 0,
        ic_ptr,
    }
}

fn field_set(obj: u32, val: u32, ic_ptr: *const c_void) -> IrInsn {
    IrInsn::FieldSet {
        obj,
        val,
        name_idx: 0,
        ic_ptr,
    }
}

#[test]
fn guarded_append_from_ir_recognizes_canonical_shape_and_rejects_variants() {
    let c_ic = 0x100usize as *const c_void;
    let l_ic = 0x200usize as *const c_void;
    let a_ic = 0x300usize as *const c_void;
    let w_ic = 0x400usize as *const c_void;

    let insns = [
        field_get(2, 0, c_ic),
        field_get(3, 0, l_ic),
        IrInsn::Eq { dst: 4, a: 2, b: 3 },
        field_get(5, 0, a_ic),
        IrInsn::ArraySet {
            arr: 5,
            idx: 2,
            val: 1,
        },
        IrInsn::ConstI64 { dst: 6, val: 1 },
        IrInsn::Add { dst: 7, a: 2, b: 6 },
        field_set(0, 7, w_ic),
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 3,
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 0,
            terminator: IrTerm::Br { target: 2 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 5,
            terminator: IrTerm::RetVoid,
        },
    ];
    let ir = IrFunction {
        abi_version: IR_VERSION,
        struct_size: core::mem::size_of::<IrFunction>() as u32,
        max_reg: 8,
        param_count: 2,
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        ..IrFunction::EMPTY
    };

    let recognized = GuardedAppend::from_ir(&ir, ir.max_reg).expect("canonical shape must match");
    assert_eq!(recognized.count, c_ic);
    assert_eq!(recognized.limit, l_ic);
    assert_eq!(recognized.array, a_ic);
    assert_eq!(recognized.write, w_ic);

    // JIT lowering sets `ir.max_reg` to the inclusive maximum register index (7 here).
    let jit_ir = IrFunction { max_reg: 7, ..ir };
    assert!(GuardedAppend::from_ir(&jit_ir, jit_ir.max_reg.saturating_add(1)).is_some());

    assert!(GuardedAppend::from_ir(
        &IrFunction {
            param_count: 3,
            ..ir
        },
        ir.max_reg,
    )
    .is_none());
    assert!(GuardedAppend::from_ir(
        &IrFunction {
            exceptions_len: 1,
            ..ir
        },
        ir.max_reg,
    )
    .is_none());
    assert!(GuardedAppend::from_ir(
        &IrFunction {
            method_flags: 1,
            ..ir
        },
        ir.max_reg,
    )
    .is_none());
    assert!(GuardedAppend::from_ir(&ir, 7).is_none());
}

#[cfg(target_pointer_width = "64")]
#[test]
fn guarded_append_try_append_populates_mono_cache_and_handles_growth_and_poly() {
    #[repr(C)]
    struct FakeTypeDesc {
        tid: u32,
    }
    #[repr(C)]
    struct FakeList {
        td: *const FakeTypeDesc,
        count: i32,
        limit: i32,
        items: u64,
    }
    #[repr(C)]
    struct FakeArrayI32 {
        gen_num: u16,
        _pad: [u8; 6],
        kind: u64,
        size: u32,
        _pad2: u32,
        data: [i32; 4],
    }

    static KIND_TO_TAG: [u8; 4] = [
        value_tag::NULL,
        value_tag::ARRAY,
        value_tag::OBJECT,
        value_tag::STR,
    ];

    let mut layout: VmLayout = unsafe { core::mem::zeroed() };
    layout.unresolved_token = u32::MAX;
    layout.vcall_ic_slots = 4;
    layout.obj_handle_addr_mask = !0x7u64;
    layout.obj_type_desc_offset = 0;
    layout.obj_type_id_offset = 0;
    layout.obj_fields_offset = core::mem::offset_of!(FakeList, count) as i32;
    layout.field_loc_offset_shift = 16;
    layout.field_loc_kind_ref = 1;
    layout.field_tag_i32 = 2;
    layout.ref_word_kind_mask = 0x3;
    layout.kind_to_value_tag_ptr = KIND_TO_TAG.as_ptr();
    layout.arr_handle_addr_mask = (1u64 << 48) - 1;
    layout.arr_handle_gen_shift = 48;
    layout.arr_gen_offset = core::mem::offset_of!(FakeArrayI32, gen_num) as i32;
    layout.arr_kind_offset = core::mem::offset_of!(FakeArrayI32, kind) as i32;
    layout.arr_size_offset = core::mem::offset_of!(FakeArrayI32, size) as i32;
    layout.arr_data_offset = core::mem::offset_of!(FakeArrayI32, data) as i64;
    layout.arr_mode_mask_bits = 0x7;
    layout.arr_mode_i32 = 1;
    layout.arr_mode_i64 = 2;
    layout.arr_mode_f64 = 3;
    layout.arr_mode_chars = 4;
    layout.ref_word_rk_array = 1;

    let pack_ic = |tid: u32, off: usize, kind: u8| -> u64 {
        ((tid as u64) << 32) | ((off as u64) << 16) | (kind as u64)
    };
    let count_off = 0usize;
    let limit_off = core::mem::offset_of!(FakeList, limit) - core::mem::offset_of!(FakeList, count);
    let items_off = core::mem::offset_of!(FakeList, items) - core::mem::offset_of!(FakeList, count);

    let td1 = FakeTypeDesc { tid: 42 };
    let td2 = FakeTypeDesc { tid: 77 };
    let count_ic = [
        AtomicU64::new(pack_ic(42, count_off, layout.field_tag_i32)),
        AtomicU64::new(pack_ic(77, count_off, layout.field_tag_i32)),
        AtomicU64::new(u64::MAX),
        AtomicU64::new(u64::MAX),
    ];
    let limit_ic = [
        AtomicU64::new(pack_ic(42, limit_off, layout.field_tag_i32)),
        AtomicU64::new(pack_ic(77, limit_off, layout.field_tag_i32)),
        AtomicU64::new(u64::MAX),
        AtomicU64::new(u64::MAX),
    ];
    let array_ic = [
        AtomicU64::new(pack_ic(42, items_off, layout.field_loc_kind_ref)),
        AtomicU64::new(pack_ic(77, items_off, layout.field_loc_kind_ref)),
        AtomicU64::new(u64::MAX),
        AtomicU64::new(u64::MAX),
    ];

    let append = GuardedAppend::new(
        count_ic.as_ptr().cast(),
        limit_ic.as_ptr().cast(),
        array_ic.as_ptr().cast(),
        count_ic.as_ptr().cast(),
    );

    let mut arr = FakeArrayI32 {
        gen_num: 3,
        _pad: [0; 6],
        kind: layout.arr_mode_i32 as u64,
        size: 16, // 4 * i32
        _pad2: 0,
        data: [0; 4],
    };
    let arr_handle = ((&raw mut arr as usize) as u64) | (3u64 << 48);
    let mut list = FakeList {
        td: &raw const td1,
        count: 0,
        limit: 2,
        items: arr_handle | 1, // kind = 1 -> ARRAY
    };
    let obj_val = AbiValue {
        tag: value_tag::OBJECT,
        _pad: [0; 7],
        payload: (&raw mut list as usize) as u64,
    };

    // Call 1: populates fast_mono for tid 42 and appends 100.
    let regs = [obj_val, AbiValue::from_i64(100)];
    assert!(unsafe { append.try_append(&layout, &regs, &[0, 1]) });
    assert_eq!(list.count, 1);
    assert_eq!(arr.data[0], 100);
    assert_eq!((append.fast_mono.load(Ordering::Relaxed) >> 32) as u32, 42);

    // Call 2: hits fast_mono directly and appends 200.
    let regs2 = [obj_val, AbiValue::from_i64(200)];
    assert!(unsafe { append.try_append(&layout, &regs2, &[0, 1]) });
    assert_eq!(list.count, 2);
    assert_eq!(arr.data[1], 200);

    // Call 3: count == limit (2 == 2) -> must return false without mutating.
    let regs3 = [obj_val, AbiValue::from_i64(300)];
    assert!(!unsafe { append.try_append(&layout, &regs3, &[0, 1]) });
    assert_eq!(list.count, 2);
    assert_eq!(arr.data[2], 0);

    // REF item -> must return false without mutating.
    list.limit = 4;
    let ref_val = AbiValue {
        tag: value_tag::REF,
        _pad: [0; 7],
        payload: 0,
    };
    assert!(!unsafe { append.try_append(&layout, &[obj_val, ref_val], &[0, 1]) });
    assert_eq!(list.count, 2);

    // Polymorphic receiver (tid 77) -> misses fast_mono, hits slot 1, updates fast_mono to 77.
    list.td = &raw const td2;
    let regs4 = [obj_val, AbiValue::from_i64(400)];
    assert!(unsafe { append.try_append(&layout, &regs4, &[0, 1]) });
    assert_eq!(list.count, 3);
    assert_eq!(arr.data[2], 400);
    let mono77 = append.fast_mono_word();
    assert_eq!((mono77 >> 32) as u32, 77);

    // Direct monomorphic helper: zero mono rejects, mismatched tid rejects, matching tid appends.
    assert!(!unsafe { GuardedAppend::try_append_mono(&layout, 0, obj_val, AbiValue::from_i64(500)) });
    list.td = &raw const td1;
    assert!(!unsafe {
        GuardedAppend::try_append_mono(&layout, mono77, obj_val, AbiValue::from_i64(500))
    });
    assert_eq!(list.count, 3);
    list.td = &raw const td2;
    assert!(unsafe {
        GuardedAppend::try_append_mono(&layout, mono77, obj_val, AbiValue::from_i64(500))
    });
    assert_eq!(list.count, 4);
    assert_eq!(arr.data[3], 500);
}
