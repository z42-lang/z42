use super::*;
use crate::zpkg::index::name::NameIndex;
use crate::object::tokens::UNRESOLVED;

fn desc(name: &str, id: TypeId) -> Arc<TypeDesc> {
    Arc::new(TypeDesc {
        name: name.to_string(),
        id,
        base_name: None,
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        class_flags: 0,
        visibility: 0,
        cold: None,
    })
}

fn fresh_id() -> TypeId {
    TypeId(alloc_type_id_block(1))
}

fn entry_module(types: &[Arc<TypeDesc>]) -> Module {
    Module::new(crate::zpkg::image::ModuleData {
        name: "Entry".to_string(),
        string_pool: vec![],
        classes: vec![],
        func_index: FxHashMap::default(),
    }, vec![], types.iter().map(|t| (t.name.clone(), Arc::clone(t))).collect())
}

#[test]
fn concurrent_entry_fallback_registers_one_type_per_generation() {
    use std::sync::{Arc, Barrier};
    use crate::zpkg::ClassDesc;

    let types = TypeTable::new(None);
    // Give concurrent misses a nontrivial local ancestry to resolve.
    let classes = (0..512).map(|i| ClassDesc {
        name: format!("Local{i}"),
        base_class: (i > 0).then(|| format!("Local{}", i - 1)),
        ..Default::default()
    }).collect();
    let module = Module::new(crate::zpkg::image::ModuleData {
        name: "Entry".into(), classes, string_pool: vec![], func_index: Default::default(),
    }, vec![], Default::default());
    let start = Barrier::new(8);
    let resolve = || types.cached_entry_fallback(&module, "Local511");
    let first = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8).map(|_| scope.spawn(|| {
            start.wait();
            resolve()
        })).collect();
        let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        assert!(results.iter().all(|td| Arc::ptr_eq(td, &results[0])));
        Arc::clone(&results[0])
    });
    assert_eq!(types.len(), 1);
    assert!(Arc::ptr_eq(&first, &resolve()));
    drop(types.detach_entry_fallbacks());
    let next = resolve();
    assert_ne!(first.id, next.id);
    assert_eq!(types.len(), 2);
    assert!(types.is_current(&first));
}

#[test]
fn a_late_fallback_builder_cannot_repopulate_the_new_namespace() {
    let table = TypeTable::default();
    let build = || (*desc("Local", TypeId::UNRESOLVED)).clone();
    let old = table.entry_fallback_with("Local", || {
        drop(table.detach_entry_fallbacks());
        table.entry_fallback_with("Local", build);
        build()
    });
    let current = table.entry_fallback_with("Local", || panic!("lost new binding"));
    assert_ne!(old.id, current.id);
    assert!(table.is_current(&old));
    assert!(table.is_current(&current));
    assert_eq!(table.len(), 2);
}

#[test]
fn entry_types_are_registered_at_construction() {
    let a = desc("App.A", fresh_id());
    let b = desc("App.B", fresh_id());
    let t = TypeTable::new(Some(&entry_module(&[Arc::clone(&a), Arc::clone(&b)])));
    assert_eq!(t.len(), 2);
    assert!(std::ptr::eq(t.get(a.id).unwrap(), Arc::as_ptr(&a)));
    assert!(std::ptr::eq(t.get(b.id).unwrap(), Arc::as_ptr(&b)));
    assert!(t.get(fresh_id()).is_none(), "an id this table never registered");
    assert!(t.get(TypeId(UNRESOLVED)).is_none());
}

#[test]
fn transient_descriptors_are_not_registered() {
    let t = TypeTable::default();
    assert!(!t.publish(&desc("Local", TypeId::UNRESOLVED)));
    assert!(t.is_empty());
}

#[test]
fn republishing_the_same_descriptor_is_a_no_op() {
    let t = TypeTable::default();
    let a = desc("Pkg.A", fresh_id());
    assert!(t.publish(&a));
    assert!(!t.publish(&a));
    assert_eq!(t.len(), 1);
}

/// The inheritance fixup replaces a registry entry with a merged copy (same id, same name):
/// the slot follows it, and a reference to the previous version stays valid.
#[test]
fn a_newer_version_of_the_same_type_repoints_the_slot() {
    let t = TypeTable::default();
    let id = fresh_id();
    let own_only = desc("Pkg.Derived", id);
    t.publish(&own_only);
    let before = t.get(id).unwrap();

    let mut merged = (*own_only).clone();
    merged.base_name = Some("Pkg.Base".to_string());
    let merged = Arc::new(merged);
    drop(own_only);
    assert!(t.publish(&merged));
    assert_eq!(t.len(), 1, "same id, still one registered type");
    assert!(std::ptr::eq(t.get(id).unwrap(), Arc::as_ptr(&merged)));
    assert_eq!(before.name, "Pkg.Derived", "the previous version is kept alive");
    assert_eq!(before.base_name, None);
}

#[test]
fn a_different_type_under_a_taken_id_is_refused_first_wins() {
    let t = TypeTable::default();
    let id = fresh_id();
    let first = desc("Pkg.First", id);
    t.publish(&first);
    assert!(!t.publish(&desc("Pkg.Second", id)));
    assert!(std::ptr::eq(t.get(id).unwrap(), Arc::as_ptr(&first)));
}

/// Ids are process-global, so one VM sees a sparse subset; far-apart ids cost one segment each.
#[test]
fn sparse_ids_far_apart() {
    let t = TypeTable::default();
    let lo = desc("Pkg.Lo", TypeId(3));
    let hi = desc("Pkg.Hi", TypeId(1 << 16));
    t.publish(&lo);
    t.publish(&hi);
    assert_eq!(t.get(TypeId(3)).unwrap().name, "Pkg.Lo");
    assert_eq!(t.get(TypeId(1 << 16)).unwrap().name, "Pkg.Hi");
    assert!(t.get(TypeId(4)).is_none());
}

#[test]
fn name_keys_are_stable_distinct_and_never_a_registered_id() {
    let t = TypeTable::default();
    let a = desc("Pkg.A", fresh_id());
    t.publish(&a);
    let k1 = t.name_key("Demo.GBox");
    assert_eq!(t.name_key("Demo.GBox"), k1, "stable per name");
    let k2 = t.name_key("Demo.GBox$1");
    assert_ne!(k1, k2, "distinct per name");
    assert_ne!(k1, a.id.0);
    assert!(t.get(TypeId(k1)).is_none(), "a reserved key is never given to a descriptor");
    // Another VM reserves its own key for the same name — both stay unique process-wide.
    let other = TypeTable::default();
    assert_ne!(other.name_key("Demo.GBox"), k1);
}

#[test]
fn concurrent_publish_and_read() {
    let t = Arc::new(TypeTable::default());
    let descs: Vec<Arc<TypeDesc>> = (0..256).map(|i| desc(&format!("P.T{i}"), fresh_id())).collect();
    std::thread::scope(|s| {
        for chunk in descs.chunks(64) {
            let t = Arc::clone(&t);
            s.spawn(move || for d in chunk { t.publish(d); });
        }
        let t = Arc::clone(&t);
        let descs = &descs;
        s.spawn(move || {
            for _ in 0..1000 {
                for d in descs {
                    if let Some(got) = t.get(d.id) { assert_eq!(got.name, d.name); }
                }
            }
        });
    });
    assert_eq!(t.len(), 256);
}

#[test]
fn current_arc_follows_publication_and_outlives_the_table() {
    let table = TypeTable::default();
    let id = fresh_id();
    let initial = desc("Pkg.Target", id);
    table.publish(&initial);
    let held = table.get_arc(id).unwrap();
    assert!(Arc::ptr_eq(&held, &initial));
    let mut updated = (*initial).clone();
    updated.base_name = Some("Pkg.Base".into());
    let updated = Arc::new(updated);
    table.publish(&updated);
    let current = table.get_arc(id).unwrap();
    assert!(Arc::ptr_eq(&current, &updated));
    drop(table);
    assert_eq!(held.base_name, None);
    assert_eq!(current.base_name.as_deref(), Some("Pkg.Base"));
}

#[test]
fn by_name_lookup_prefers_entry_follows_fixup_and_resets_lazy_names() {
    let entry_id = fresh_id();
    let entry_a = desc("App.A", entry_id);
    let table = TypeTable::new(Some(&entry_module(&[Arc::clone(&entry_a)])));

    assert_eq!(table.id_of("App.A"), Some(entry_id));
    assert!(Arc::ptr_eq(&table.get_by_name("App.A").unwrap(), &entry_a));

    // Entry fixup repoints the same TypeId; get_by_name returns the latest version.
    let mut fixed = (*entry_a).clone();
    fixed.base_name = Some("Std.Object".into());
    let fixed = Arc::new(fixed);
    assert!(table.publish(&fixed));
    assert!(Arc::ptr_eq(&table.get_by_name("App.A").unwrap(), &fixed));

    // A lazy type with a colliding name never shadows the entry type.
    let lazy_dup = desc("App.A", fresh_id());
    assert!(table.publish(&lazy_dup));
    assert_eq!(table.id_of("App.A"), Some(entry_id));

    // A distinct lazy type is indexed by name and cleared by reset_lazy_names, while
    // entry names and id slots remain intact.
    let lazy_b = desc("Pkg.B", fresh_id());
    assert!(table.publish(&lazy_b));
    assert_eq!(table.id_of("Pkg.B"), Some(lazy_b.id));
    assert!(Arc::ptr_eq(&table.get_by_name("Pkg.B").unwrap(), &lazy_b));

    table.reset_lazy_names();
    assert_eq!(table.id_of("Pkg.B"), None);
    assert!(table.get_by_name("Pkg.B").is_none());
    assert!(table.get(lazy_b.id).is_some(), "existing id slots stay valid");
    assert_eq!(table.id_of("App.A"), Some(entry_id), "entry names survive reset");
}

#[test]
fn register_fallback_assigns_slot_backed_id_without_entering_name_indices() {
    let table = TypeTable::default();
    let raw = (*desc("Synthetic.Local", TypeId::UNRESOLVED)).clone();
    let registered = table.register_fallback(raw);
    assert!(registered.id.is_resolved());
    assert!(std::ptr::eq(
        table.get(registered.id).unwrap(),
        Arc::as_ptr(&registered)
    ));
    assert!(Arc::ptr_eq(&table.get_arc(registered.id).unwrap(), &registered));
    assert_eq!(
        table.id_of("Synthetic.Local"),
        None,
        "fallback registration must not masquerade as a declared type by name"
    );
    assert!(table.get_by_name("Synthetic.Local").is_none());
}
