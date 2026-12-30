//! Unit tests for `StructService` allocation, field read/write, copy, and staleness checks.

use super::*;
use crate::object::{StructTypeCell, Value, TAG_I32};
use crate::vm::VmContext;
use z42_abi::component::{ComponentInterface, ComponentStatus};
use z42_rs::engine::services::StructService;
use z42_abi::types::{AbiStr, AbiValue};

const PAIR: &str = "Demo.Pair";

fn struct_svc() -> &'static StructService {
    unsafe { &*lookup(StructService::ID, StructService::VERSION).unwrap().cast::<StructService>() }
}

fn register_pair(vm: &VmContext) {
    use crate::object::tokens::TypeId;
    use crate::object::{FieldSlot, StructFieldLayout, StructTypeLayout, TypeDesc, TypeDescCold};
    use crate::zpkg::index::name::NameIndex;
    let layout = StructTypeLayout {
        union_layout: None,
        embedded_unions: Box::new([]),
        float_field_ranges: Default::default(),
        size: 8,
        ref_offsets: Box::new([]),
        ref_kinds: Box::new([]),
        fields: Box::new([
            StructFieldLayout { offset: 0, size: 4, kind: 0 },
            StructFieldLayout { offset: 4, size: 4, kind: 0 },
        ]),
    };
    let td = std::sync::Arc::new(TypeDesc {
        name: PAIR.into(),
        class_flags: crate::zpkg::ir::CLASS_FLAG_STRUCT,
        fields: vec![
            FieldSlot { name: "a".into(), type_tag: "int".into(), visibility: 0 },
            FieldSlot { name: "b".into(), type_tag: "int".into(), visibility: 0 },
        ],
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        base_name: None,
        visibility: 0,
        cold: Some(Box::new(TypeDescCold {
            struct_layout: Some(std::sync::Arc::new(layout)),
            ..Default::default()
        })),
        id: TypeId::UNRESOLVED,
    });
    vm.loader().install_lazy_loader(None, 0);
    if let Some(l) = vm.core().loader().lazy_loader.write().as_mut() {
        l.insert_type(PAIR.to_string(), td);
    }
}

fn alloc_pair(vm: &VmContext, frame_id: &mut u32) -> AbiValue {
    static SITE: StructTypeCell = StructTypeCell::new();
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (struct_svc().struct_alloc)(
            (vm as *const VmContext).cast(),
            (&SITE as *const StructTypeCell).cast(),
            AbiStr::from_str(PAIR),
            8,
            frame_id,
            &mut out,
        )
    };
    assert_eq!(st, ComponentStatus::OK);
    out
}

fn set_prim(vm: &VmContext, base: AbiValue, path: &[u16], kind: u8, val: AbiValue) -> ComponentStatus {
    unsafe {
        (struct_svc().struct_field_set_prim)(
            (vm as *const VmContext).cast(),
            base,
            AbiStr::from_str(PAIR),
            z42_abi::types::AbiU16Span { ptr: path.as_ptr(), len: path.len() },
            kind,
            core::ptr::null(),
            val,
        )
    }
}

fn get_prim(vm: &VmContext, base: AbiValue, path: &[u16], kind: u8) -> (ComponentStatus, AbiValue) {
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (struct_svc().struct_field_get_prim)(
            (vm as *const VmContext).cast(),
            base,
            AbiStr::from_str(PAIR),
            z42_abi::types::AbiU16Span { ptr: path.as_ptr(), len: path.len() },
            kind,
            core::ptr::null(),
            &mut out,
        )
    };
    (st, out)
}

#[test]
fn struct_field_cache_populates_and_reuses_offset() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let vm = VmContext::new();
    register_pair(&vm);
    let mut frame_id = 0u32;
    let s = alloc_pair(&vm, &mut frame_id);
    let cache = AtomicU64::new(0);
    let path = [1u16];
    let st = unsafe {
        (struct_svc().struct_field_set_prim)(
            (&*vm as *const VmContext).cast(),
            s,
            AbiStr::from_str(PAIR),
            z42_abi::types::AbiU16Span { ptr: path.as_ptr(), len: path.len() },
            TAG_I32,
            (&cache as *const AtomicU64).cast(),
            AbiValue::from_i64(99),
        )
    };
    assert_eq!(st, ComponentStatus::OK);
    let cached_word = cache.load(Ordering::Relaxed);
    assert_ne!(cached_word & (1u64 << 63), 0, "cache valid bit must be set");
    assert_eq!(cached_word as u32, 4, "second i32 field offset must be 4");

    let mut out = AbiValue::NULL;
    let st = unsafe {
        (struct_svc().struct_field_get_prim)(
            (&*vm as *const VmContext).cast(),
            s,
            AbiStr::from_str(PAIR),
            z42_abi::types::AbiU16Span { ptr: path.as_ptr(), len: path.len() },
            TAG_I32,
            (&cache as *const AtomicU64).cast(),
            &mut out,
        )
    };
    assert_eq!(st, ComponentStatus::OK);
    assert_eq!(out.payload as i64, 99);
}

#[test]
fn alloc_stamps_nonzero_frame_id_and_struct_ref() {
    let vm = VmContext::new();
    register_pair(&vm);
    let mut frame_id = 0u32;
    let s0 = alloc_pair(&vm, &mut frame_id);
    assert_ne!(frame_id, 0);
    assert!(matches!(abi_to_val(s0), Value::StructRef { .. }));
    let fid = frame_id;
    let _s1 = alloc_pair(&vm, &mut frame_id);
    assert_eq!(frame_id, fid, "frame_id is stable across allocations");
}

#[test]
fn field_set_get_prim_round_trips() {
    let vm = VmContext::new();
    register_pair(&vm);
    let mut frame_id = 0u32;
    let s = alloc_pair(&vm, &mut frame_id);
    assert_eq!(set_prim(&vm, s, &[0], TAG_I32, AbiValue::from_i64(42)), ComponentStatus::OK);
    assert_eq!(set_prim(&vm, s, &[1], TAG_I32, AbiValue::from_i64(-7)), ComponentStatus::OK);
    assert_eq!(get_prim(&vm, s, &[0], TAG_I32), (ComponentStatus::OK, AbiValue::from_i64(42)));
    assert_eq!(get_prim(&vm, s, &[1], TAG_I32), (ComponentStatus::OK, AbiValue::from_i64(-7)));
}

#[test]
fn copy_is_value_independent() {
    let vm = VmContext::new();
    register_pair(&vm);
    let mut frame_id = 0u32;
    let src = alloc_pair(&vm, &mut frame_id);
    let dst = alloc_pair(&vm, &mut frame_id);
    assert_eq!(set_prim(&vm, src, &[0], TAG_I32, AbiValue::from_i64(100)), ComponentStatus::OK);
    let st = unsafe {
        (struct_svc().struct_copy)((&*vm as *const VmContext).cast(), dst, src, 8)
    };
    assert_eq!(st, ComponentStatus::OK);
    assert_eq!(set_prim(&vm, src, &[0], TAG_I32, AbiValue::from_i64(999)), ComponentStatus::OK);
    assert_eq!(get_prim(&vm, dst, &[0], TAG_I32), (ComponentStatus::OK, AbiValue::from_i64(100)));
}

#[test]
fn field_op_on_non_struct_base_raises() {
    let vm = VmContext::new();
    register_pair(&vm);
    let not_struct = AbiValue::from_i64(5);
    assert_ne!(set_prim(&vm, not_struct, &[0], TAG_I32, AbiValue::from_i64(1)), ComponentStatus::OK);
    assert_ne!(get_prim(&vm, not_struct, &[0], TAG_I32).0, ComponentStatus::OK);
}

#[test]
fn stale_struct_ref_is_an_internal_error() {
    let vm = VmContext::new();
    register_pair(&vm);
    let stale = val_to_abi(Value::StructRef { idx: 999, frame_id: 424242 });
    assert_ne!(get_prim(&vm, stale, &[0], TAG_I32).0, ComponentStatus::OK);
    assert!(crate::exec::stack_guard::is_fatal(&vm));
}

#[test]
fn invalid_static_copy_is_an_internal_error() {
    let vm = VmContext::new();
    let st = unsafe {
        (struct_svc().struct_copy)(
            (&*vm as *const VmContext).cast(),
            AbiValue::NULL,
            AbiValue::NULL,
            8,
        )
    };
    assert_ne!(st, ComponentStatus::OK);
    assert!(crate::exec::stack_guard::is_fatal(&vm));
}

#[test]
fn cached_frame_entries_miss_when_cold_and_hit_when_warm_including_aliasing() {
    use std::sync::atomic::AtomicU64;
    use z42_rs::engine::layout::NativeFrame;
    use z42_rs::engine::services::AbiRegBuffer;

    let vm = VmContext::new();
    register_pair(&vm);
    let thread: z42_abi::types::ThreadHandle = (&*vm as *const VmContext).cast();
    let mut regs = [AbiValue::NULL; 4];
    let mut frame = NativeFrame {
        regs: AbiRegBuffer {
            ptr: regs.as_mut_ptr(),
            len: regs.len(),
            cap: regs.len(),
        },
        ret: AbiValue::NULL,
        has_ret: 0,
        _pad: [0; 3],
        frame_id: 0,
        method_type_args: z42_abi::types::AbiOpaqueSpan::EMPTY,
    };

    let alloc_cell = StructTypeCell::new();
    let field_cache = AtomicU64::new(0);

    // Cold `StructTypeCell` must return fallback status `1` without allocating.
    let rc = unsafe {
        (struct_svc().struct_alloc_cached_frame)(
            &mut frame,
            thread,
            0,
            (&alloc_cell as *const StructTypeCell).cast(),
        )
    };
    assert_eq!(rc, 1);

    // Populate `alloc_cell` via slow `struct_alloc_frame`, then verify warm hit (`rc == 0`).
    unsafe {
        (struct_svc().struct_alloc_frame)(
            &mut frame,
            thread,
            0,
            PAIR.as_ptr(),
            PAIR.len(),
            8,
            (&alloc_cell as *const StructTypeCell).cast(),
        );
    }
    let rc = unsafe {
        (struct_svc().struct_alloc_cached_frame)(
            &mut frame,
            thread,
            1,
            (&alloc_cell as *const StructTypeCell).cast(),
        )
    };
    assert_eq!(rc, 0);
    assert!(matches!(abi_to_val(regs[1]), Value::StructRef { .. }));

    // Cold `field_cache` must return fallback `1`.
    regs[2] = AbiValue::from_i64(77);
    let rc = unsafe {
        (struct_svc().struct_field_set_cached_frame)(
            &mut frame,
            thread,
            1,
            2,
            TAG_I32,
            (&field_cache as *const AtomicU64).cast(),
        )
    };
    assert_eq!(rc, 1);

    // Warm `field_cache` via slow `struct_field_set_prim`, then verify warm set/get and `dst == base`.
    let path = [1u16];
    let st = unsafe {
        (struct_svc().struct_field_set_prim)(
            thread,
            regs[1],
            AbiStr::from_str(PAIR),
            z42_abi::types::AbiU16Span {
                ptr: path.as_ptr(),
                len: path.len(),
            },
            TAG_I32,
            (&field_cache as *const AtomicU64).cast(),
            AbiValue::from_i64(77),
        )
    };
    assert_eq!(st, ComponentStatus::OK);

    regs[2] = AbiValue::from_i64(1234);
    let rc = unsafe {
        (struct_svc().struct_field_set_cached_frame)(
            &mut frame,
            thread,
            1,
            2,
            TAG_I32,
            (&field_cache as *const AtomicU64).cast(),
        )
    };
    assert_eq!(rc, 0);

    // `dst == base` (`dst = 1, base = 1`) must copy `base` before overwriting `regs[1]`.
    let rc = unsafe {
        (struct_svc().struct_field_get_cached_frame)(
            &mut frame,
            thread,
            1,
            1,
            TAG_I32,
            (&field_cache as *const AtomicU64).cast(),
        )
    };
    assert_eq!(rc, 0);
    assert_eq!(regs[1], AbiValue::from_i64(1234));

    // Space/type mismatch (`regs[1]` is now `I64`, not a struct ref) must cleanly fall back (`rc == 1`)
    // without setting any pending exception.
    let rc = unsafe {
        (struct_svc().struct_field_get_cached_frame)(
            &mut frame,
            thread,
            3,
            1,
            TAG_I32,
            (&field_cache as *const AtomicU64).cast(),
        )
    };
    assert_eq!(rc, 1);
    assert!(vm.exec().take_exception().is_none());
}

