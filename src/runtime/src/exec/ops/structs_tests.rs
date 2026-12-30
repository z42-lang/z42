//! Unit tests for the blob value-type primitive codec + byte-level value semantics
//! (add-struct-value-semantics Phase A) and inline struct field access.
use super::*;
use crate::exec::ops::object::{struct_field_get_val, struct_field_set_val};
use crate::object::{self as ty, decode_prim, encode_prim, prim_width, StructTypeLayout, Value};
use crate::vm::VmContext;
use std::sync::Arc;

fn enc(bytes: &mut [u8], off: usize, tag: u8, v: Value) {
    let w = prim_width(tag).unwrap();
    encode_prim(bytes, off, w, tag, &v).unwrap();
}

fn dec(bytes: &[u8], off: usize, tag: u8) -> Value {
    let w = prim_width(tag).unwrap();
    decode_prim(bytes, off, w, tag).unwrap()
}

#[test]
fn codec_roundtrip_integers() {
    for &(tag, n) in &[
        (ty::TAG_I8, -5i64),
        (ty::TAG_U8, 200),
        (ty::TAG_I16, -300),
        (ty::TAG_I32, -70000),
        (ty::TAG_U32, 4_000_000_000i64),
        (ty::TAG_I64, i64::MIN + 1),
    ] {
        let mut b = [0u8; 8];
        enc(&mut b, 0, tag, Value::I64(n));
        match dec(&b, 0, tag) {
            Value::I64(got) => assert_eq!(got, n, "tag {tag:#x}"),
            o => panic!("tag {tag:#x}: expected I64, got {o:?}"),
        }
    }
}

#[test]
fn codec_roundtrip_bool_char_float() {
    let mut b = [0u8; 8];
    enc(&mut b, 0, ty::TAG_BOOL, Value::Bool(true));
    assert!(matches!(dec(&b, 0, ty::TAG_BOOL), Value::Bool(true)));
    enc(&mut b, 0, ty::TAG_CHAR, Value::Char('世'));
    assert!(matches!(dec(&b, 0, ty::TAG_CHAR), Value::Char('世')));
    enc(&mut b, 0, ty::TAG_F64, Value::F64(3.5));
    assert!(matches!(dec(&b, 0, ty::TAG_F64), Value::F64(f) if f == 3.5));
    enc(&mut b, 0, ty::TAG_F32, Value::F64(1.25));
    assert!(matches!(dec(&b, 0, ty::TAG_F32), Value::F64(f) if f == 1.25));
}

#[test]
fn out_of_bounds_access_errors() {
    let b = [0u8; 4];
    assert!(decode_prim(&b, 2, 4, ty::TAG_I32).is_err(), "read past blob end must error");
    let mut m = [0u8; 4];
    assert!(encode_prim(&mut m, 2, 4, ty::TAG_I32, &Value::I64(0)).is_err());
}

/// Mutating a copied struct must leave the source unchanged.
#[test]
fn value_semantics_copy_then_mutate_leaves_source_unchanged() {
    let ctx = VmContext::new();
    let a = struct_alloc_val(&ctx, 1, "P", 8);
    let b = struct_alloc_val(&ctx, 1, "P", 8);
    struct_field_set_val(&ctx, &a, 0, ty::TAG_I32, &Value::I64(1)).unwrap();
    struct_field_set_val(&ctx, &a, 4, ty::TAG_I32, &Value::I64(7)).unwrap();
    struct_copy_val(&ctx, &b, &a, 8).unwrap();
    struct_field_set_val(&ctx, &b, 0, ty::TAG_I32, &Value::I64(99)).unwrap();

    assert_eq!(struct_field_get_val(&ctx, &a, 0, ty::TAG_I32).unwrap(), Value::I64(1));
    assert_eq!(struct_field_get_val(&ctx, &a, 4, ty::TAG_I32).unwrap(), Value::I64(7));
    assert_eq!(struct_field_get_val(&ctx, &b, 0, ty::TAG_I32).unwrap(), Value::I64(99));
}

/// A struct field inlined into a heap object is read/written through
/// `struct_field_get_val`/`struct_field_set_val` with a `Value::Object` base.
#[test]
fn heap_object_inline_struct_field_roundtrips() {
    use crate::object::tokens::TypeId;
    use crate::object::{NativeData, TypeDesc, TypeDescCold};
    use crate::zpkg::NameIndex;

    let composed = Arc::new(crate::object::ObjectLayout {
        size: 16,
        field_offsets: Box::new([]),
        field_sizes: Box::new([]),
        field_kinds: Box::new([]),
        ref_cells: Box::new([8]),
        union_refs: Box::new([]),
        tparam_cells: Box::new([]),
        field_access: Box::new([]),
    });
    let td = Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: "C".to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: Some(Box::new(TypeDescCold {
            composed_object_layout: Some(composed),
            ..Default::default()
        })),
        id: TypeId::UNRESOLVED,
    });

    let ctx = VmContext::new();
    let obj = ctx.heap().alloc_object(td, Vec::new(), NativeData::None);
    assert!(matches!(obj, Value::Object(_)), "alloc_object must yield a heap object");

    struct_field_set_val(&ctx, &obj, 0, ty::TAG_I32, &Value::I64(42)).unwrap();
    struct_field_set_val(&ctx, &obj, 4, ty::TAG_I32, &Value::I64(7)).unwrap();
    struct_field_set_val(&ctx, &obj, 8, ty::TAG_STR, &Value::Str("hi".into())).unwrap();

    assert!(matches!(struct_field_get_val(&ctx, &obj, 0, ty::TAG_I32).unwrap(), Value::I64(42)));
    assert!(matches!(struct_field_get_val(&ctx, &obj, 4, ty::TAG_I32).unwrap(), Value::I64(7)));
    match struct_field_get_val(&ctx, &obj, 8, ty::TAG_STR).unwrap() {
        Value::Str(s) => assert_eq!(&*s, "hi", "inline ref leaf `tag` must round-trip"),
        o => panic!("expected the string ref leaf, got {o:?}"),
    }

    struct_field_set_val(&ctx, &obj, 0, ty::TAG_I32, &Value::I64(99)).unwrap();
    assert!(matches!(struct_field_get_val(&ctx, &obj, 4, ty::TAG_I32).unwrap(), Value::I64(7)));
}

/// A `Point[]` element leaf is read/written through a `Value::StructRefHeap` handle.
#[test]
fn struct_array_element_leaf_access_via_handle() {
    use crate::object::{ArrayObject, StructArrayElem, STRUCT_REF_ARC_STRING};

    let layout = Arc::new(StructTypeLayout {
        union_layout: None,
        embedded_unions: Box::new([]),
        float_field_ranges: Default::default(),
        size: 16,
        ref_offsets: Box::new([8]),
        ref_kinds: Box::new([STRUCT_REF_ARC_STRING]),
        fields: Box::new([]),
    });
    let arr_gc = ArrayObject::struct_leaked("Demo.P", 2, layout);

    let ctx = VmContext::new();
    let e0 = ctx.exec().alloc_struct_elem(7, StructArrayElem { arr: arr_gc, index: 0 });
    let e1 = ctx.exec().alloc_struct_elem(7, StructArrayElem { arr: arr_gc, index: 1 });

    struct_field_set_val(&ctx, &e0, 0, ty::TAG_I32, &Value::I64(11)).unwrap();
    struct_field_set_val(&ctx, &e0, 8, ty::TAG_STR, &Value::Str("zero".into())).unwrap();
    struct_field_set_val(&ctx, &e1, 0, ty::TAG_I32, &Value::I64(22)).unwrap();

    assert!(matches!(struct_field_get_val(&ctx, &e0, 0, ty::TAG_I32).unwrap(), Value::I64(11)));
    match struct_field_get_val(&ctx, &e0, 8, ty::TAG_STR).unwrap() {
        Value::Str(s) => assert_eq!(&*s, "zero"),
        o => panic!("arr[0].tag expected string, got {o:?}"),
    }
    assert!(matches!(struct_field_get_val(&ctx, &e1, 0, ty::TAG_I32).unwrap(), Value::I64(22)));
}

/// Inline struct fields on a stack-allocated object (`Value::StackObject`) round-trip.
#[test]
fn stack_object_inline_struct_field_roundtrips() {
    use crate::object::tokens::TypeId;
    use crate::object::{TypeDesc, TypeDescCold};
    use crate::zpkg::NameIndex;

    let composed = Arc::new(crate::object::ObjectLayout {
        size: 16,
        field_offsets: Box::new([]),
        field_sizes: Box::new([]),
        field_kinds: Box::new([]),
        ref_cells: Box::new([8]),
        union_refs: Box::new([]),
        tparam_cells: Box::new([]),
        field_access: Box::new([]),
    });
    let td = Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: "C".to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: Some(Box::new(TypeDescCold {
            composed_object_layout: Some(composed),
            ..Default::default()
        })),
        id: TypeId::UNRESOLVED,
    });

    let ctx = VmContext::new();
    let frame_id = ctx.exec().next_frame_id();
    let obj = crate::object::OwnedObject::of_type(td);
    let base = ctx.exec().alloc_stack_object(frame_id, obj);

    struct_field_set_val(&ctx, &base, 0, ty::TAG_I32, &Value::I64(42)).unwrap();
    struct_field_set_val(&ctx, &base, 4, ty::TAG_I32, &Value::I64(7)).unwrap();
    struct_field_set_val(&ctx, &base, 8, ty::TAG_STR, &Value::Str("hi".into())).unwrap();

    assert!(matches!(struct_field_get_val(&ctx, &base, 0, ty::TAG_I32).unwrap(), Value::I64(42)));
    assert!(matches!(struct_field_get_val(&ctx, &base, 4, ty::TAG_I32).unwrap(), Value::I64(7)));
    match struct_field_get_val(&ctx, &base, 8, ty::TAG_STR).unwrap() {
        Value::Str(s) => assert_eq!(&*s, "hi", "inline ref leaf must round-trip on a stack object"),
        o => panic!("expected the string ref leaf, got {o:?}"),
    }

    struct_field_set_val(&ctx, &base, 0, ty::TAG_I32, &Value::I64(99)).unwrap();
    assert!(matches!(struct_field_get_val(&ctx, &base, 4, ty::TAG_I32).unwrap(), Value::I64(7)));
    match struct_field_get_val(&ctx, &base, 8, ty::TAG_STR).unwrap() {
        Value::Str(s) => assert_eq!(&*s, "hi", "ref leaf must survive a prim-leaf rewrite"),
        o => panic!("expected the string ref leaf, got {o:?}"),
    }
}

#[test]
#[ignore]
fn symbolization_cost_by_path_depth() {
    use crate::object::tokens::TypeId;
    use crate::object::{FieldSlot, StructFieldLayout, StructTypeLayout, TypeDesc, TypeDescCold};
    use crate::zpkg::index::name::NameIndex;
    use std::time::Instant;

    fn struct_desc(name: &str, n: usize, nest: Option<&str>) -> Arc<TypeDesc> {
        Arc::new(TypeDesc {
            name: name.into(),
            class_flags: crate::zpkg::ir::CLASS_FLAG_STRUCT,
            fields: (0..n)
                .map(|i| FieldSlot {
                    name: format!("f{i}").into(),
                    type_tag: if i == 0 { nest.unwrap_or("long").into() } else { "long".into() },
                    visibility: 0,
                })
                .collect(),
            field_index: NameIndex::new(),
            vtable: Vec::new(),
            owner_assembly: Default::default(), vtable_index: NameIndex::new(),
            base_name: None,
            visibility: 0,
            cold: Some(Box::new(TypeDescCold {
                struct_layout: Some(Arc::new(StructTypeLayout {
                    union_layout: None,
                    embedded_unions: Box::new([]),
                    float_field_ranges: Default::default(),
                    size: n * 8,
                    ref_offsets: Box::new([]),
                    ref_kinds: Box::new([]),
                    fields: (0..n)
                        .map(|i| StructFieldLayout { offset: (i * 8) as u32, size: 8, kind: 0 })
                        .collect(),
                })),
                ..Default::default()
            })),
            id: TypeId::UNRESOLVED,
        })
    }

    const ITERS: u32 = 200_000;
    for depth in 1..=4usize {
        let vm = VmContext::new();
        vm.loader().install_lazy_loader(None, 0);
        if let Some(l) = vm.core().loader().lazy_loader.write().as_mut() {
            for i in 0..depth {
                let nest = if i + 1 < depth { Some(format!("Bench.L{}", i + 1)) } else { None };
                l.insert_type(
                    format!("Bench.L{i}"),
                    struct_desc(&format!("Bench.L{i}"), 4, nest.as_deref()),
                );
            }
        }
        let path: Vec<u16> = vec![0u16; depth];
        for _ in 0..1000 {
            let _ = super::resolve_field_path(&vm, "Bench.L0", &path);
        }
        let t0 = Instant::now();
        let mut acc = 0u64;
        for _ in 0..ITERS {
            acc += super::resolve_field_path(
                std::hint::black_box(&vm),
                std::hint::black_box("Bench.L0"),
                std::hint::black_box(&path),
            )
            .unwrap() as u64;
        }
        let el = t0.elapsed();
        std::hint::black_box(acc);
        println!("{:<12} {:>12?} {:>13.1}ns", depth, el, el.as_nanos() as f64 / ITERS as f64);
    }
}
