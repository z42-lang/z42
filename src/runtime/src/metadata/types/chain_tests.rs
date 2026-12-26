//! The inheritance-chain walk, with a resolver that reads a fixed table and loads nothing.
use super::*;
use crate::object::tokens::{alloc_type_id_block, TypeId};
use crate::object::TypeDescCold;
use crate::zpkg::index::name::NameIndex;
use std::sync::Arc;

fn descriptor(name: &str, base: Option<&str>, interfaces: &[&str]) -> Arc<crate::object::TypeDesc> {
    let mut cold = TypeDescCold::default();
    cold.interfaces = interfaces.iter().copied().map(Box::<str>::from).collect();
    Arc::new(crate::object::TypeDesc {
        name: name.to_string(),
        id: TypeId(alloc_type_id_block(1)),
        base_name: base.map(str::to_string),
        class_flags: 0,
        visibility: 0,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        vtable_index: NameIndex::new(),
        cold: Some(Box::new(cold)),
    })
}

#[test]
fn wide_inherited_indexes_keep_field_slots_and_interface_aliases() {
    use crate::object::FieldSlot;
    use super::inheritance::merge_with_base;

    let field = |i: usize| FieldSlot {
        name: format!("F{i}").into(), type_tag: "int".into(), visibility: 0,
    };
    let fields: Vec<_> = (0..64).map(field).collect();
    let methods: Vec<Box<str>> = (0..64).map(|i| format!("Base.M{i}").into()).collect();
    let aliases = [("IReader#Get".into(), "M42".into())];
    let mut base = descriptor("Base", None, &[]);
    let td = Arc::get_mut(&mut base).unwrap();
    (td.fields, td.field_index, td.vtable, td.vtable_index) =
        merge_with_base(&fields, &methods, &[], &aliases, "Base", None);

    let (fields, field_index, vtable, vtable_index) = merge_with_base(
        &[field(42), field(64)], &["Derived.M42".into(), "Derived.M64".into()],
        &[false, false], &[], "Derived", Some(&base),
    );
    assert_eq!(fields.len(), 65);
    assert_eq!(field_index.get("F42"), Some(&42));
    assert_eq!(field_index.get("F64"), Some(&64));
    assert_eq!(vtable_index.get("M64"), Some(&64));
    assert_eq!(vtable_index.get("IReader#Get"), Some(&42));
    assert_eq!(vtable[42].1, "Derived.M42");
    assert_eq!(base.vtable[42].1, "Base.M42");
}

/// `Base <- Derived <- Leaf`, `Impl : IFoo`, and `IA <- IB <- Indirect`.
fn table() -> Vec<Arc<crate::object::TypeDesc>> {
    vec![
        descriptor("Pkg.Base", None, &[]),
        descriptor("Pkg.Derived", Some("Pkg.Base"), &[]),
        descriptor("Pkg.Leaf", Some("Pkg.Derived"), &[]),
        descriptor("Pkg.IFoo", None, &[]),
        descriptor("Pkg.Impl", None, &["Pkg.IFoo"]),
        descriptor("Pkg.IA", None, &[]),
        descriptor("Pkg.IB", None, &["Pkg.IA"]),
        descriptor("Pkg.Indirect", None, &["Pkg.IB"]),
    ]
}

#[test]
fn chain_reaches_bases_and_direct_and_transitive_interfaces() {
    let table = table();
    let resolve = |name: &str| table.iter().find(|d| d.name == name).cloned();
    assert_eq!(chain_reaches("Pkg.Leaf", "Pkg.Base", &[], &resolve), Some(true));
    assert_eq!(chain_reaches("Pkg.Leaf", "Pkg.Derived", &[], &resolve), Some(true));
    assert_eq!(chain_reaches("Pkg.Impl", "Pkg.IFoo", &[], &resolve), Some(true));
    assert_eq!(chain_reaches("Pkg.Indirect", "Pkg.IA", &[], &resolve), Some(true));
    assert_eq!(chain_reaches("Pkg.Base", "Pkg.Leaf", &[], &resolve), Some(false));
    assert_eq!(chain_reaches("Pkg.Leaf", "Pkg.IFoo", &[], &resolve), Some(false));
    assert_eq!(chain_reaches("Pkg.Missing", "Pkg.Base", &[], &resolve), None);
}

#[test]
fn only_unresolved_paths_make_misses_provisional() {
    let types = [
        descriptor("Leaf", Some("Missing"), &[]),
        descriptor("Child", Some("Generic<int>"), &[]),
        descriptor("Generic", None, &[]),
        descriptor("Impl", None, &["Middle", "Known"]),
        descriptor("Middle", None, &["Missing"]),
    ];
    let resolve = |name: &str| types.iter().find(|d| d.name == name).cloned();
    assert_eq!(chain_reaches("Leaf", "Other", &[], &resolve), None);
    assert_eq!(chain_reaches("Child", "Other", &[], &resolve), Some(false));
    assert_eq!(chain_reaches("Impl", "Other", &[], &resolve), None);
    assert_eq!(chain_reaches("Impl", "Known", &[], &resolve), Some(true));
}
