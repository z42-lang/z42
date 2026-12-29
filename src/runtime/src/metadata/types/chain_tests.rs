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
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: Some(Box::new(cold)),
    })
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
fn a_cycle_below_the_root_cannot_prove_a_negative_verdict() {
    let types = [
        descriptor("Leaf", Some("A"), &[]),
        descriptor("A", Some("B"), &[]),
        descriptor("B", Some("A"), &["Known"]),
    ];
    let resolve = |name: &str| types.iter().find(|d| d.name == name).cloned();
    assert_eq!(chain_reaches("Leaf", "Known", &[], &resolve), Some(true));
    assert_eq!(chain_reaches("Leaf", "Other", &[], &resolve), None);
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
