//! Unit tests for the value-struct field layout replication (`struct_reflect`).
//! Verifies the Rust replication of the compiler's `_compute` matches expected byte
//! offsets, that `validate_against` accepts a matching delivered layout + rejects a
//! tampered one, and that `tag_from_name` is a faithful `Tag.FromName` mirror (the
//! signedness guardrail).

use super::*;
use crate::object::{
    self as ty, FieldSlot, StructTypeLayout, TypeDesc, TypeDescCold, STRUCT_REF_ARC_STRING,
};
use crate::object::tokens::TypeId;
use crate::zpkg::NameIndex;
use std::collections::HashMap;
use std::sync::Arc;

/// Build a value-struct `TypeDesc` with the given `(field_name, type_tag)` fields + an
/// authoritative `struct_layout`.
fn struct_td(name: &str, fields: &[(&str, &str)], layout: StructTypeLayout) -> Arc<TypeDesc> {
    let mut cold = TypeDescCold::default();
    cold.struct_layout = Some(Arc::new(layout));
    let mut field_index = NameIndex::new();
    let mut fs = Vec::new();
    for (i, (n, t)) in fields.iter().enumerate() {
        field_index.insert(n.to_string(), i);
        fs.push(FieldSlot { name: (*n).into(), type_tag: (*t).into(), visibility: 0 });
    }
    Arc::new(TypeDesc {
        name: name.to_string(),
        base_name: None,
        class_flags: crate::zpkg::ir::CLASS_FLAG_STRUCT,
        visibility: 0,
        fields: fs,
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: Some(Box::new(cold)),
        id: TypeId::UNRESOLVED,
    })
}

/// Build a **non-struct class** `TypeDesc` with the given `(field_name, type_tag)` fields +
/// an authoritative composed `inline_layout` (object-relative byte region + ref bitmap).
fn class_td(name: &str, fields: &[(&str, &str)], inline: StructTypeLayout) -> Arc<TypeDesc> {
    let mut cold = TypeDescCold::default();
    cold.inline_layout = Some(Arc::new(inline));
    let mut field_index = NameIndex::new();
    let mut fs = Vec::new();
    for (i, (n, t)) in fields.iter().enumerate() {
        field_index.insert(n.to_string(), i);
        fs.push(FieldSlot { name: (*n).into(), type_tag: (*t).into(), visibility: 0 });
    }
    Arc::new(TypeDesc {
        name: name.to_string(),
        base_name: None,
        class_flags: 0, // not a struct
        visibility: 0,
        fields: fs,
        field_index,
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: Some(Box::new(cold)),
        id: TypeId::UNRESOLVED,
    })
}

fn layout(size: usize, ref_offsets: &[u32]) -> StructTypeLayout {
    StructTypeLayout { union_layout: None, embedded_unions: Box::new([]), float_field_ranges: Default::default(),
        size,
        ref_offsets: ref_offsets.to_vec().into_boxed_slice(),
        ref_kinds: vec![STRUCT_REF_ARC_STRING; ref_offsets.len()].into_boxed_slice(),
        fields: Box::new([]),
    }
}

fn nested_float_layout(offset: u32) -> (Arc<TypeDesc>, Arc<TypeDesc>) {
    use crate::object::StructFieldLayout;
    let mut inner = layout(4, &[]);
    inner.fields = Box::new([
        StructFieldLayout { offset, size: 4, kind: ty::STRUCT_LEAF_PRIM },
    ]);
    let mut outer = layout(8, &[]);
    outer.fields = Box::new([
        StructFieldLayout { offset: 0, size: 4, kind: ty::STRUCT_LEAF_STRUCT },
        StructFieldLayout { offset: 4, size: 4, kind: ty::STRUCT_LEAF_PRIM },
    ]);
    (
        struct_td("Inner", &[("x", "float")], inner),
        struct_td("Outer", &[("inner", "Inner"), ("bits", "int")], outer),
    )
}

#[test]
fn nested_field_bounds_do_not_let_a_float_alias_its_parents_integer() {
    let (inner, outer) = nested_float_layout(4);
    let resolve = resolver(vec![inner, outer.clone()]);
    let delivered = outer.struct_layout_ref().unwrap();
    // 4..8 fits Outer but belongs to bits. It must never be cached as a float.
    let ranges = float_field_ranges(delivered, &resolve, "Outer");
    assert!(ranges.is_err(), "{ranges:?}");
    assert!(delivered.float_field_ranges.get().is_none());
}

#[test]
fn nested_field_bounds_reject_bad_reflection_offsets() {
    let (inner, outer) = nested_float_layout(u32::MAX);
    let resolve = resolver(vec![inner, outer]);
    assert!(compute(&resolve, "Outer").is_err());
}

#[test]
fn nested_field_bounds_require_the_child_to_fit_its_slot() {
    let (inner, _) = nested_float_layout(0);
    let mut outer = layout(8, &[]);
    outer.fields = Box::new([
        ty::StructFieldLayout { offset: 0, size: 2, kind: ty::STRUCT_LEAF_STRUCT },
    ]);
    let td = struct_td("Outer", &[("inner", "Inner")], outer);
    let resolve = resolver(vec![inner, td.clone()]);
    assert!(compute(&resolve, "Outer").is_err());
    let delivered = td.struct_layout_ref().unwrap();
    assert!(float_field_ranges(delivered, &resolve, "Outer").is_err());
    assert!(delivered.float_field_ranges.get().is_none());
}

#[test]
fn nested_field_bounds_accept_the_last_byte_of_a_child() {
    let (inner, outer) = nested_float_layout(0);
    let resolve = resolver(vec![inner, outer.clone()]);
    let delivered = outer.struct_layout_ref().unwrap();
    compute(&resolve, "Outer").unwrap().validate_against(delivered, "Outer").unwrap();
    assert_eq!(float_field_ranges(delivered, &resolve, "Outer").unwrap(), &[0..4]);
}

/// Build a resolver closure over a set of types.
fn resolver(types: Vec<Arc<TypeDesc>>) -> impl Fn(&str) -> Option<Arc<TypeDesc>> {
    let map: HashMap<String, Arc<TypeDesc>> =
        types.into_iter().map(|t| (t.name.clone(), t)).collect();
    move |n: &str| map.get(n).cloned()
}

#[test]
fn pure_primitive_struct_offsets() {
    // Demo.Pt { x:i32@0, y:i32@4 } size 8, no refs.
    let pt = struct_td("Demo.Pt", &[("x", "int"), ("y", "int")], layout(8, &[]));
    let r = resolver(vec![pt]);
    let c = compute(&r, "Demo.Pt").unwrap();
    assert_eq!(c.size, 8);
    assert_eq!(c.leaves.len(), 2);
    assert_eq!((c.leaves[0].byte_off, c.leaves[0].tag, c.leaves[0].is_ref), (0, ty::TAG_I32, false));
    assert_eq!((c.leaves[1].byte_off, c.leaves[1].tag), (4, ty::TAG_I32));
    assert!(c.ref_offsets.is_empty());
    c.validate_against(&layout(8, &[]), "Demo.Pt").unwrap();
}

#[test]
fn struct_with_string_ref_leaf_alignment() {
    // Demo.P { x:i32@0, y:i32@4, tag:str@8(8B,align8) } → size 16, ref@8 (PR-3 chunk 2c: 8B ref).
    let p = struct_td(
        "Demo.P",
        &[("x", "int"), ("y", "int"), ("tag", "str")],
        layout(16, &[8]),
    );
    let r = resolver(vec![p]);
    let c = compute(&r, "Demo.P").unwrap();
    assert_eq!(c.size, 16);
    assert_eq!(c.leaves[2].byte_off, 8);
    assert!(c.leaves[2].is_ref, "string leaf is a reference");
    assert_eq!(c.ref_offsets, vec![8]);
    c.validate_against(&layout(16, &[8]), "Demo.P").unwrap();
}

#[test]
fn nested_struct_flattens_ref_leaves() {
    // Demo.Seg { p:Demo.P, n:i32 } where P{x:i32,y:i32,tag:str} size16 ref@8 (chunk 2c: 8B ref).
    // p@0 size16; n:i32 align4 → @16 size4 → offset20; size = align_up(20,8)=24; ref@8.
    let p = struct_td(
        "Demo.P",
        &[("x", "int"), ("y", "int"), ("tag", "str")],
        layout(16, &[8]),
    );
    let seg = struct_td("Demo.Seg", &[("p", "Demo.P"), ("n", "int")], layout(24, &[8]));
    let r = resolver(vec![p, seg]);
    let c = compute(&r, "Demo.Seg").unwrap();
    assert_eq!(c.size, 24);
    assert!(c.leaves[0].is_struct, "p is a nested struct field");
    assert_eq!(c.leaves[0].byte_off, 0);
    assert_eq!(c.leaves[1].byte_off, 16, "n follows the 16-byte nested struct");
    assert_eq!(c.ref_offsets, vec![8], "nested P's string ref flattens into parent at offset 8");
    c.validate_against(&layout(24, &[8]), "Demo.Seg").unwrap();
}

#[test]
fn mixed_alignment_padding() {
    // Demo.Mix { a:i8@0, b:i64@8, c:bool@16 } → size align_up(17,8)=24, no refs.
    let mix = struct_td(
        "Demo.Mix",
        &[("a", "sbyte"), ("b", "long"), ("c", "bool")],
        layout(24, &[]),
    );
    let r = resolver(vec![mix]);
    let c = compute(&r, "Demo.Mix").unwrap();
    assert_eq!(c.leaves[0].byte_off, 0);
    assert_eq!(c.leaves[1].byte_off, 8, "i64 aligns to 8");
    assert_eq!(c.leaves[2].byte_off, 16);
    assert_eq!(c.size, 24);
    c.validate_against(&layout(24, &[]), "Demo.Mix").unwrap();
}

#[test]
fn validate_rejects_wrong_size() {
    let pt = struct_td("Demo.Pt", &[("x", "int"), ("y", "int")], layout(8, &[]));
    let r = resolver(vec![pt]);
    let c = compute(&r, "Demo.Pt").unwrap();
    // Delivered size disagrees → replication-drift bail.
    assert!(c.validate_against(&layout(12, &[]), "Demo.Pt").is_err());
}

#[test]
fn validate_rejects_wrong_ref_bitmap() {
    let p = struct_td(
        "Demo.P",
        &[("x", "int"), ("y", "int"), ("tag", "str")],
        layout(24, &[8]),
    );
    let r = resolver(vec![p]);
    let c = compute(&r, "Demo.P").unwrap();
    // Delivered bitmap says a ref at offset 4 (wrong) → bail.
    assert!(c.validate_against(&layout(24, &[4]), "Demo.P").is_err());
    // Delivered bitmap empty while we computed a ref → bail.
    assert!(c.validate_against(&layout(24, &[]), "Demo.P").is_err());
}

#[test]
fn tag_from_name_signedness_guardrail() {
    // Every primitive spelling maps to the exact zbc Tag the codegen bakes, so reflection
    // decodes with matching width + signedness.
    //
    // drop-short-primitive-aliases : the short aliases (`i8` / `u8` / …) are gone
    // from the language AND from the wire, so there is exactly one spelling per type now —
    // this table used to carry both and assert they agreed.
    let cases: &[(&str, u8)] = &[
        ("bool", ty::TAG_BOOL),
        ("sbyte", ty::TAG_I8),
        ("short", ty::TAG_I16),
        ("int", ty::TAG_I32),
        ("long", ty::TAG_I64),
        ("byte", ty::TAG_U8),
        ("ushort", ty::TAG_U16),
        ("uint", ty::TAG_U32),
        ("ulong", ty::TAG_U64),
        ("nint", ty::TAG_I64),
        ("nuint", ty::TAG_U64),
        ("float", ty::TAG_F32),
        ("double", ty::TAG_F64),
        ("char", ty::TAG_CHAR),
        ("str", ty::TAG_STR),
    ];
    for &(spelling, expected) in cases {
        // A one-field struct isolates the leaf's tag.
        let is_ref = matches!(expected, ty::TAG_STR);
        let (size, refs): (usize, &[u32]) = if is_ref { (8, &[0]) } else {
            let w = match expected {
                ty::TAG_BOOL | ty::TAG_I8 | ty::TAG_U8 => 1,
                ty::TAG_I16 | ty::TAG_U16 => 2,
                ty::TAG_I32 | ty::TAG_U32 | ty::TAG_F32 | ty::TAG_CHAR => 4,
                _ => 8,
            };
            (w, &[])
        };
        let td = struct_td("Demo.One", &[("v", spelling)], layout(size, refs));
        let r = resolver(vec![td]);
        let c = compute(&r, "Demo.One").unwrap();
        assert_eq!(c.leaves[0].tag, expected, "tag for `{spelling}`");
        c.validate_against(&layout(size, refs), "Demo.One").unwrap();
    }
}

// ── add-object-inline-struct-reflection (P4b-B): class inline layout replication ─────────

#[test]
fn class_inline_layout_packs_only_struct_fields() {
    // class Demo.C { int id; Point pt; string label; } where Point{x:i32,y:i32,tag:str}
    // size16 ref@8 (chunk 2c: 8B ref). Only `pt` is byte-packed: id/label keep real slots.
    // Inline region: pt@0 (align8) size16, ref leaf flattened to 8 → region size 16, ref@8.
    let p = struct_td(
        "Demo.Point",
        &[("x", "int"), ("y", "int"), ("tag", "str")],
        layout(16, &[8]),
    );
    let c = class_td(
        "Demo.C",
        &[("id", "int"), ("pt", "Demo.Point"), ("label", "str")],
        layout(16, &[8]),
    );
    let r = resolver(vec![p, c]);
    let inline = compute_class_inline(&r, "Demo.C").unwrap();
    assert_eq!(inline.leaves.len(), 1, "only the struct field is inlined");
    assert_eq!(inline.leaves[0].name, "pt");
    assert!(inline.leaves[0].is_struct);
    assert_eq!(inline.leaves[0].byte_off, 0);
    assert_eq!(inline.leaves[0].size, 16);
    assert_eq!(inline.ref_offsets, vec![8], "nested Point's string ref flattens to region offset 8");
    assert_eq!(inline.size, 16);
    // Validates against the authoritative delivered composed inline layout.
    inline.validate_against(&layout(16, &[8]), "Demo.C").unwrap();
    // struct_field_fq classifies fields correctly.
    assert_eq!(struct_field_fq(&r, "Demo.C", "pt").as_deref(), Some("Demo.Point"));
    assert!(struct_field_fq(&r, "Demo.C", "id").is_none(), "primitive field is not inline struct");
    assert!(struct_field_fq(&r, "Demo.C", "label").is_none(), "string field is not inline struct");
}

#[test]
fn class_inline_layout_two_struct_fields_pack_contiguously() {
    // class Demo.D { Point a; int n; Point b; } → a@0 size16 (ref@8), b@16 size16 (ref@24),
    // n stays a slot (not inlined). Region size 32, refs @8,@24 (chunk 2c: 8B ref).
    let p = struct_td(
        "Demo.Point",
        &[("x", "int"), ("y", "int"), ("tag", "str")],
        layout(16, &[8]),
    );
    let d = class_td(
        "Demo.D",
        &[("a", "Demo.Point"), ("n", "int"), ("b", "Demo.Point")],
        layout(32, &[8, 24]),
    );
    let r = resolver(vec![p, d]);
    let inline = compute_class_inline(&r, "Demo.D").unwrap();
    assert_eq!(inline.leaves.len(), 2);
    assert_eq!((inline.leaves[0].name.as_str(), inline.leaves[0].byte_off), ("a", 0));
    assert_eq!((inline.leaves[1].name.as_str(), inline.leaves[1].byte_off), ("b", 16));
    assert_eq!(inline.ref_offsets, vec![8, 24]);
    assert_eq!(inline.size, 32);
    inline.validate_against(&layout(32, &[8, 24]), "Demo.D").unwrap();
}

#[test]
fn class_with_no_struct_fields_has_empty_inline_layout() {
    let c = class_td("Demo.Plain", &[("id", "int"), ("label", "str")], layout(0, &[]));
    let r = resolver(vec![c]);
    let inline = compute_class_inline(&r, "Demo.Plain").unwrap();
    assert!(inline.leaves.is_empty());
    assert_eq!(inline.size, 0);
    assert!(struct_field_fq(&r, "Demo.Plain", "id").is_none());
}

#[test]
fn validated_caches_per_type_desc_without_poisoning_on_error() {
    use std::cell::Cell;

    // 1. Mismatched delivered layout returns Err and leaves OnceLock empty.
    let bad = struct_td("Demo.Bad", &[("x", "int"), ("y", "int")], layout(12, &[]));
    let r_bad = resolver(vec![bad.clone()]);
    assert!(validated(&bad, &r_bad).is_err());
    assert!(bad.cold.as_ref().unwrap().named_struct_layout.get().is_none());

    // 2. Valid layout computes once; subsequent calls hit TypeDescCold::named_struct_layout
    //    without invoking the type resolver again.
    let p = struct_td(
        "Demo.P",
        &[("x", "int"), ("y", "int"), ("tag", "str")],
        layout(16, &[8]),
    );
    let base_r = resolver(vec![p.clone()]);
    let calls = Cell::new(0usize);
    let counting = |name: &str| {
        calls.set(calls.get() + 1);
        base_r(name)
    };
    let first = validated(&p, &counting).unwrap().unwrap();
    assert_eq!(first.size, 16);
    let first_calls = calls.get();
    assert!(first_calls >= 1);

    let second = validated(&p, &counting).unwrap().unwrap();
    assert_eq!(calls.get(), first_calls, "cached hit must not touch resolver");
    assert!(std::ptr::eq(first, second));
}
