//! Unit tests for the load-context registry (add-load-context-model).
//!
//! Covers the core semantics backing the z42-facing API: root vs collectible
//! contexts, `load_into` assembly registration, collectibility propagation, and
//! the (sorted) `assembly_types` reflection data path. The z42-level API
//! (`Default()` / `CreateCollectible` / `Name` / `IsCollectible` / `Unload`
//! throws) is exercised end-to-end by the golden test
//! `src/tests/reflection/load_context/`.

use crate::metadata::Module;
use crate::loader::contexts::{AssemblyId, ContextId, ContextRegistry};
use crate::object::tokens::TypeId;
use crate::object::TypeDesc;
use crate::zpkg::NameIndex;
use std::sync::Arc;

fn dummy_type_desc(name: &str) -> Arc<TypeDesc> {
    Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: name.to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: None,
        id: TypeId::UNRESOLVED,
    })
}

fn mk_module(type_names: &[&str]) -> Module {
    let mut type_registry = rustc_hash::FxHashMap::default();
    for n in type_names {
        type_registry.insert(n.to_string(), dummy_type_desc(n));
    }
    Module::new(crate::zpkg::image::ModuleData {
        name: "dep".to_string(),
        string_pool: Vec::new(),
        classes: Vec::new(),
        func_index: rustc_hash::FxHashMap::default(),
    }, Vec::new(), type_registry)
}

#[test]
fn root_context_and_assembly_are_not_collectible() {
    let r = ContextRegistry::new();
    assert!(r.context_exists(ContextId::ROOT));
    assert_eq!(r.context_name(ContextId::ROOT).as_deref(), Some("root"));
    assert_eq!(r.context_is_collectible(ContextId::ROOT), Some(false));
    assert_eq!(r.assembly_name(AssemblyId::ROOT).as_deref(), Some("root"));
    assert!(!r.assembly_is_collectible(AssemblyId::ROOT));
    assert!(r.assembly_types(AssemblyId::ROOT).is_empty());
}

#[test]
fn create_collectible_is_collectible_and_distinct() {
    let mut r = ContextRegistry::new();
    let cid = r.create_collectible("plugin-a");
    assert_ne!(cid, ContextId::ROOT);
    assert_eq!(r.context_name(cid).as_deref(), Some("plugin-a"));
    assert_eq!(r.context_is_collectible(cid), Some(true));
    assert!(r.context_assemblies(cid).is_empty());
}

#[test]
fn load_into_collectible_registers_sorted_reflectable_assembly() {
    let mut r = ContextRegistry::new();
    let cid = r.create_collectible("plugin-a");
    let aid = r.load_into(cid, "dep", mk_module(&["Demo.Zebra", "Demo.Apple"])).unwrap();

    assert_ne!(aid, AssemblyId::ROOT);
    assert_eq!(r.assembly_name(aid).as_deref(), Some("dep"));
    assert_eq!(r.assembly_context(aid), Some(cid));
    // collectibility propagates from the owning context
    assert!(r.assembly_is_collectible(aid));
    assert_eq!(r.context_assemblies(cid), vec![aid]);

    // GetTypes order is deterministic (sorted by FQ name), not HashMap order
    let names: Vec<String> = r.assembly_types(aid).iter().map(|t| t.name.clone()).collect();
    assert_eq!(names, vec!["Demo.Apple".to_string(), "Demo.Zebra".to_string()]);
}

#[test]
fn load_into_root_yields_non_collectible_assembly() {
    let mut r = ContextRegistry::new();
    let aid = r.load_into(ContextId::ROOT, "extra", mk_module(&[])).unwrap();
    assert!(!r.assembly_is_collectible(aid)); // owning context = root
    // root context now lists the pre-populated root assembly + this one
    assert_eq!(r.context_assemblies(ContextId::ROOT).len(), 2);
}

#[test]
fn multiple_collectible_contexts_are_independent() {
    let mut r = ContextRegistry::new();
    let a = r.create_collectible("a");
    let b = r.create_collectible("b");
    assert_ne!(a, b);
    let aid = r.load_into(a, "dep-a", mk_module(&["A.T"])).unwrap();
    assert_eq!(r.context_assemblies(a), vec![aid]);
    assert!(r.context_assemblies(b).is_empty());
}

#[test]
fn unknown_ids_degrade_safely() {
    let r = ContextRegistry::new();
    assert_eq!(r.context_name(ContextId(999)), None);
    assert_eq!(r.context_is_collectible(ContextId(999)), None);
    assert_eq!(r.assembly_context(AssemblyId(999)), None);
    assert!(!r.assembly_is_collectible(AssemblyId(999)));
    assert!(r.assembly_types(AssemblyId(999)).is_empty());
}

#[test]
fn unload_path_is_shortest_bounded_and_does_not_pin_the_target() {
    use crate::{diagnostics::unload_path, object::{NativeData, Value}, vm::VmContext};
    let ctx = VmContext::with_module(mk_module(&[]));
    let id = ctx.loader().create_collectible_context("plugin");
    let handle = ctx.heap().alloc_object(dummy_type_desc("Handle"), vec![], NativeData::LoadContextHandle(id));
    let inner = ctx.heap().alloc_array(vec![Value::Null, handle]);
    let outer = ctx.heap().alloc_array(vec![inner, handle]);
    let pin = ctx.heap().pin_root(outer);
    assert!(unload_path(&ctx, id, 10).is_empty());
    assert_eq!(ctx.loader().context_diagnostics(id), "Active");
    ctx.loader().unload_context(id);
    assert_eq!(unload_path(&ctx, id, 1), ["Truncated"]);
    assert_eq!(unload_path(&ctx, id, 3), ["Pinned", "Array[1]", "Handle", "Context"]);
    ctx.heap().unpin_root(pin);
    assert!(unload_path(&ctx, id, 10).is_empty());
    assert!(ctx.loader().context_diagnostics(id).starts_with("Unloading"));
    ctx.heap().collect_full();
    assert_eq!(ctx.loader().context_diagnostics(id), "Reclaimed");
    assert!(unload_path(&ctx, id, 10).is_empty());
}

#[test]
fn unload_paths_follow_shared_children_from_independent_roots() {
    use crate::{diagnostics::unload_paths, object::{NativeData, Value}, vm::VmContext};
    let ctx = VmContext::with_module(mk_module(&[]));
    let id = ctx.loader().create_collectible_context("shared");
    let handle = ctx.heap().alloc_object(dummy_type_desc("Handle"), vec![], NativeData::LoadContextHandle(id));
    let shared = ctx.heap().alloc_array(vec![handle]);
    let left = ctx.heap().alloc_array(vec![shared]);
    let right = ctx.heap().alloc_array(vec![Value::Null, shared]);
    let a = ctx.heap().pin_root(left);
    let b = ctx.heap().pin_root(right);
    assert!(unload_paths(&ctx, id, 100, 2).is_empty());
    ctx.loader().unload_context(id);
    let mut paths = unload_paths(&ctx, id, 100, 2);
    paths.sort();
    assert_eq!(paths, [
        "Pinned -> Array[0] -> Array[0] -> Handle -> Context",
        "Pinned -> Array[1] -> Array[0] -> Handle -> Context",
    ]);
    assert_eq!(unload_paths(&ctx, id, 1, 2), ["Truncated"]);
    assert_eq!(unload_paths(&ctx, id, 100, 1)[1], "Truncated");
    let report = crate::diagnostics::unload_report(&ctx, id, 100, 2);
    let mut indices: Vec<_> = report.groups.iter().map(|g| g.tail[0].array_index()).collect();
    indices.sort_unstable();
    assert_eq!(indices, [0, 1]);
    assert!(report.groups.iter().all(|g| g.tail[1].array_index() == 0));
    ctx.heap().unpin_root(a);
    assert_eq!(unload_paths(&ctx, id, 100, 2), [paths[1].clone()]);
    ctx.heap().unpin_root(b);
    ctx.heap().collect_full();
    assert_eq!(ctx.loader().context_diagnostics(id), "Reclaimed");
    assert!(unload_paths(&ctx, id, 100, 2).is_empty());
}

#[test]
fn live_projections_have_identity_but_neither_slot_is_a_gc_root() {
    use super::{build_assembly, build_loadcontext, STD_ASSEMBLY, STD_LOADCONTEXT};
    let ctx = crate::vm::VmContext::with_module(mk_module(&[]));
    ctx.loader().install_lazy_loader(None, 0);
    ctx.loader().seed_type_lookup(&dummy_type_desc(STD_LOADCONTEXT));
    ctx.loader().seed_type_lookup(&dummy_type_desc(STD_ASSEMBLY));
    let aid = ctx.loader().load_reflection_fixture(mk_module(&[]));
    let cid = ctx.loader().assembly_context(aid).unwrap();
    let context = build_loadcontext(&ctx, cid).unwrap();
    let root = ctx.heap().pin_root(context);
    let assembly = build_assembly(&ctx, aid).unwrap();
    let weak = ctx.heap().make_weak(&assembly).unwrap();
    let listed = || {
        let crate::object::Value::Array(array) = super::typed::lctx_assemblies(&ctx, &context).unwrap()
            else { panic!("expected assembly array") };
        let value = array.borrow().get_boxed(0);
        value
    };
    assert_eq!(listed(), assembly);
    assert_eq!(build_assembly(&ctx, aid).unwrap(), assembly);
    ctx.heap().collect_full();
    assert!(ctx.heap().upgrade_weak(&weak).is_none());
    assert_eq!(build_loadcontext(&ctx, cid).unwrap(), context);
    assert_eq!(ctx.loader().context_diagnostics(cid), "Active");

    let fresh = listed();
    let pin = ctx.heap().pin_root(fresh);
    ctx.loader().unload_context(cid);
    ctx.heap().unpin_root(root);
    ctx.heap().collect_full();
    assert_eq!(build_assembly(&ctx, aid).unwrap(), fresh);
    assert!(ctx.loader().context_diagnostics(cid).contains("Assembly=1"));
    ctx.heap().unpin_root(pin);
    ctx.heap().collect_full();
    assert_eq!(ctx.loader().context_diagnostics(cid), "Reclaimed");
}
