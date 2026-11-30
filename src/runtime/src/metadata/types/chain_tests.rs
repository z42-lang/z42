//! The inheritance-chain walk, with a resolver that reads a fixed table and loads nothing.
use super::*;
use crate::metadata::ids::tokens::{alloc_type_id_block, TypeId};
use crate::object::types::TypeDescCold;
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
    assert!(chain_reaches("Pkg.Leaf", "Pkg.Base", &[], &resolve));
    assert!(chain_reaches("Pkg.Leaf", "Pkg.Derived", &[], &resolve));
    assert!(chain_reaches("Pkg.Impl", "Pkg.IFoo", &[], &resolve));
    assert!(chain_reaches("Pkg.Indirect", "Pkg.IA", &[], &resolve), "through IB's own interfaces");
    assert!(!chain_reaches("Pkg.Base", "Pkg.Leaf", &[], &resolve), "up the chain only");
    assert!(!chain_reaches("Pkg.Leaf", "Pkg.IFoo", &[], &resolve));
    assert!(!chain_reaches("Pkg.Missing", "Pkg.Base", &[], &resolve), "an unresolvable start");
}
