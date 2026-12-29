use super::*;
use crate::object::Value;

fn v(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|s| s.to_string()).collect()
}

#[test]
fn intern_dedupes_by_content_and_is_thin() {
    let a = TypeArgs::intern(&v(&["Std.Int32", "Std.String"]));
    let b = TypeArgs::intern(&v(&["Std.Int32", "Std.String"]));
    assert!(std::ptr::eq(a.as_raw(), b.as_raw()), "same content ⇒ same entry");
    assert_eq!(a, b);
    assert_eq!(a.as_slice(), &["Std.Int32".to_string(), "Std.String".to_string()][..]);
    assert_eq!(std::mem::size_of::<TypeArgs>(), 8);
    assert!(std::mem::align_of::<TypeArgsInfo>() >= 2, "ObjMeta tags the low bit");
}

#[test]
fn different_content_or_order_is_a_different_entry() {
    let a = TypeArgs::intern(&v(&["K1", "V1"]));
    let b = TypeArgs::intern(&v(&["V1", "K1"]));
    let c = TypeArgs::intern(&v(&["K1"]));
    assert_ne!(a, b);
    assert_ne!(a, c);
    assert!(!std::ptr::eq(a.as_raw(), b.as_raw()));
}

#[test]
fn empty_never_touches_the_table_and_compares_equal() {
    let e = TypeArgs::intern(&[]);
    assert!(e.is_empty());
    assert_eq!(e, TypeArgs::empty());
    assert_eq!(e, TypeArgs::default());
    assert!(std::ptr::eq(e.as_raw(), TypeArgs::empty().as_raw()));
}

#[test]
fn raw_round_trip() {
    let a = TypeArgs::intern(&v(&["T"]));
    // SAFETY: round-trips a pointer obtained from `as_raw`.
    let b = unsafe { TypeArgs::from_raw(a.as_raw()) };
    assert_eq!(a, b);
    assert_eq!(&*b, &["T".to_string()][..]);
}

/// Interning is process-global: two threads (standing in for two VMs / lazily loaded
/// packages) that intern the same instantiation get the same handle.
#[test]
fn concurrent_interning_converges_on_one_entry() {
    let hs: Vec<_> = (0..8)
        .map(|_| std::thread::spawn(|| TypeArgs::intern(&v(&["Conc.Probe", "Std.Int64"])).as_raw() as usize))
        .collect();
    let ptrs: Vec<usize> = hs.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(ptrs.windows(2).all(|w| w[0] == w[1]));
}

/// M13: the interned entry precomputes each argument's packed kind (`ElemKind::of_type_param`),
/// and `elem_kind` agrees with running the match on the name again.
#[test]
fn elem_kind_cache_matches_the_names() {
    let ta = TypeArgs::intern(&v(&["int", "geometry.Point", "string", "long", "T", "int[]"]));
    assert_eq!(ta.elem_kind(0), ElemKind::I32);
    assert_eq!(ta.elem_kind(1), ElemKind::Mixed); // user type resolved against type table at alloc
    assert_eq!(ta.elem_kind(2), ElemKind::Ref); // built-in reference type packs into 8B Ref
    assert_eq!(ta.elem_kind(3), ElemKind::I64);
    assert_eq!(ta.elem_kind(4), ElemKind::Mixed); // the open parameter's own literal name
    assert_eq!(ta.elem_kind(5), ElemKind::Ref); // array type packs into 8B Ref
    assert_eq!(ta.elem_kind(99), ElemKind::Mixed); // out of bounds
    assert_eq!(TypeArgs::empty().elem_kind(0), ElemKind::Mixed);
}

/// M13's vocabulary invariant: every name `default_value_for` answers with a primitive zero
/// selects a packed kind in `ElemKind::of_type_param`, and the kind's zero round-trips — the
/// two tables (packing width, default value) must not drift apart.
#[test]
fn type_param_vocabularies_agree_with_default_value_for() {
    for (name, zero, kind) in [
        ("int", Value::I64(0), ElemKind::I32),
        ("long", Value::I64(0), ElemKind::I64),
        ("short", Value::I64(0), ElemKind::I32),
        ("byte", Value::I64(0), ElemKind::Bytes),
        ("sbyte", Value::I64(0), ElemKind::I32),
        ("ushort", Value::I64(0), ElemKind::I32),
        ("uint", Value::I64(0), ElemKind::I64),
        ("ulong", Value::I64(0), ElemKind::I64),
        ("isize", Value::I64(0), ElemKind::I64),
        ("f32", Value::F64(0.0), ElemKind::F64),
        ("double", Value::F64(0.0), ElemKind::F64),
        ("bool", Value::Bool(false), ElemKind::Bool),
        ("char", Value::Char('\0'), ElemKind::Chars),
        ("Std.Int32", Value::I64(0), ElemKind::I32),
        ("Std.UInt16", Value::I64(0), ElemKind::I32),
        ("Std.UInt32", Value::I64(0), ElemKind::I64),
        ("Std.Int64", Value::I64(0), ElemKind::I64),
        ("Std.Single", Value::F64(0.0), ElemKind::F64),
        ("Std.Boolean", Value::Bool(false), ElemKind::Bool),
        ("Std.Char", Value::Char('\0'), ElemKind::Chars),
    ] {
        assert_eq!(ElemKind::of_type_param(name), kind, "packing kind for {name:?}");
        assert_eq!(crate::object::default_value_for(name), zero, "zero for {name:?}");
    }
    // Known reference types pack directly into 8B ArrayMode::Ref with Null default.
    for name in ["string", "object", "Std.String", "Std.Object", "int[]", "string[]?"] {
        assert_eq!(ElemKind::of_type_param(name), ElemKind::Ref, "{name:?} must pack as Ref");
        assert!(matches!(crate::object::default_value_for(name), Value::Null), "{name:?}");
    }
    // Unknown / user / open names stay Mixed here (classes upgrade via type table at alloc).
    for name in ["", "T", "geometry.Point"] {
        assert_eq!(ElemKind::of_type_param(name), ElemKind::Mixed, "{name:?} must stay Mixed");
        assert!(matches!(crate::object::default_value_for(name), Value::Null), "{name:?}");
    }
}

// fix-generic-subclass-of-base: an instantiation's members may live under the erased
// definition; the vtable-slot key derivation must strip that prefix too.
#[test]
fn erased_definition_name_and_member_keys() {
    assert_eq!(crate::object::TypeDesc::erased_definition_name("Demo.G<int>"), Some("Demo.G"));
    assert_eq!(crate::object::TypeDesc::erased_definition_name("Demo.G$1<Demo.P<int>>"), Some("Demo.G$1"));
    assert_eq!(crate::object::TypeDesc::erased_definition_name("Demo.G"), None);
    assert_eq!(crate::object::TypeDesc::derive_simple_method_name("Demo.G<int>", "Demo.G<int>.Who"), "Who");
    assert_eq!(crate::object::TypeDesc::derive_simple_method_name("Demo.G<int>", "Demo.G.Who$1$int"), "Who$1$int");
    assert_eq!(crate::object::TypeDesc::derive_simple_method_name("Demo.G", "Demo.G.Who"), "Who");
    assert_eq!(crate::object::TypeDesc::derive_simple_method_name("Demo.H<int>", "Demo.G.Who"), "Demo.G.Who");
}

#[test]
fn intern_strs_shares_handle_across_slice_types() {
    use std::sync::Arc;
    let owned = v(&["Demo.PairKey", "Std.String"]);
    let by_string = TypeArgs::intern(&owned);
    let by_str = TypeArgs::intern_strs(&["Demo.PairKey", "Std.String"]);
    let arcs: [Arc<str>; 2] = [Arc::from("Demo.PairKey"), Arc::from("Std.String")];
    let by_arc = TypeArgs::intern_strs(&arcs);
    assert!(std::ptr::eq(by_string.as_raw(), by_str.as_raw()));
    assert!(std::ptr::eq(by_string.as_raw(), by_arc.as_raw()));
    assert_eq!(by_string.id(), by_arc.id());
    assert_eq!(by_string.as_arc_slice()[0].as_ref(), "Demo.PairKey");
    assert_eq!(by_string.as_arc_slice()[1].as_ref(), "Std.String");
}

#[test]
fn forward_plan_classifies_identity_method_direct_class_and_general_shapes() {
    let closed = TypeArgs::intern_strs(&["int", "Std.String"]);
    assert_eq!(closed.forward_shape(), MtaForwardShape::Closed);
    assert!(closed.forward_plan().is_none());
    assert!(
        TypeArgs::lookup_open_slow(closed.as_arc_slice().as_ptr(), closed.len()).is_none(),
        "closed entries do not enter open_by_ptr"
    );

    let id_mta = TypeArgs::intern_strs(&["$mta:0", "$mta:1"]);
    assert_eq!(id_mta.forward_shape(), MtaForwardShape::IdentityMethod(2));
    let slice = id_mta.as_arc_slice();
    assert_eq!(TypeArgs::lookup_open_slow(slice.as_ptr(), slice.len()), Some(id_mta));
    assert_eq!(TypeArgs::lookup_open_tls(slice.as_ptr(), slice.len()), Some(id_mta));

    let reordered_mta = TypeArgs::intern_strs(&["$mta:1", "$mta:0"]);
    assert_eq!(reordered_mta.forward_shape(), MtaForwardShape::General);

    let direct_cta = TypeArgs::intern_strs(&["$cta:1@Demo.Pair", "$cta:2@Demo.Pair"]);
    assert_eq!(
        direct_cta.forward_shape(),
        MtaForwardShape::DirectClass { start: 1, len: 2 }
    );

    let trailing_delim = TypeArgs::intern_strs(&["$cta:1@Demo.Pair<K,V>"]);
    assert_eq!(trailing_delim.forward_shape(), MtaForwardShape::General);

    let mixed = TypeArgs::intern_strs(&["$cta:0@Demo.Box", "Std.Collections.List<$mta:0>"]);
    assert_eq!(mixed.forward_shape(), MtaForwardShape::General);
    assert_eq!(mixed.forward_plan().map(<[_]>::len), Some(2));
}
