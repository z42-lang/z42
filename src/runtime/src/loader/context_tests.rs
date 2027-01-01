//! Unit tests for context lifecycle + GC-driven reclamation
//! (add-lazy-context-unload). Covers the state machine (`unload`), the
//! `td_to_ctx` reverse map, and the `reclaim` decision, including full collections
//! with pinned reflection handles. z42-level end-to-end (Unload + ForceCollect) is
//! covered by `src/tests/reflection/load_context_unload/`.

use super::{ContextId, ContextRegistry, ContextState, UnloadOutcome};
use crate::metadata::Module;
use crate::object::tokens::TypeId;
use crate::object::identity::AssemblyId;
use crate::object::{NativeData, TypeDesc};
use crate::zpkg::NameIndex;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;

fn retained_context(id: ContextId) -> HashMap<ContextId, super::Retention> {
    HashMap::from([(id, super::Retention { contexts: 1, ..Default::default() })])
}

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
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_clear_context() {
    use crate::corelib::core::assemblyloadcontext::typed::drop_plans;
    use crate::metadata::private_imports::{PrivateImports, SharedTarget};
    for (count, linked, rounds) in [(0, false, 20000), (1, false, 20000), (512, false, 512), (512, true, 512)] {
        let ctx = crate::vm::VmContext::new();
        let id = ctx.loader().create_collectible_context("client");
        {
            let mut registry = ctx.core().loader().context_registry.lock();
            let owner = registry.create_collectible("owner");
            let mut dependency = mk_module(&[]);
            dependency.functions.push(stub_function("Demo.Read"));
            let assembly = registry.load_into(owner, "dependency", dependency).unwrap();
            let module = registry.assembly_module(assembly).unwrap();
            for _ in 0..count {
                let mut imports = PrivateImports::default();
                if linked {
                    let target = SharedTarget { assembly, module: module.clone() };
                    imports.bind("dep".into(), target, crate::object::Value::Null);
                    imports.fixture_direct_call("dep", "Demo.Read");
                }
                registry.load_linked(id, "client", mk_module(&[]), imports, true).unwrap();
            }
        }
        let handle = ctx.heap().alloc_object(dummy_type_desc("Context"), vec![], NativeData::LoadContextHandle(id));
        let _root = ctx.heap().pin_root(handle);
        let start = std::time::Instant::now();
        for _ in 0..rounds {
            assert!(drop_plans(&ctx, &handle).is_ok());
        }
        println!("clear_{count}_{linked} {}", start.elapsed().as_nanos() / rounds);
        assert_eq!(ctx.loader().context_assemblies(id).len(), count);
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_assembly_array() {
    use crate::corelib::core::assemblyloadcontext::typed::lctx_assemblies;
    for (count, rounds) in [(0, 1000), (1, 1000), (512, 64)] {
        let ctx = crate::vm::VmContext::with_module(mk_module(&[]));
        ctx.loader().install_lazy_loader(None, 0);
        ctx.loader().seed_type_lookup(&dummy_type_desc("Std.Reflection.Assembly"));
        let id = ctx.loader().create_collectible_context("client");
        {
            let mut registry = ctx.core().loader().context_registry.lock();
            for _ in 0..count {
                registry.load_into(id, "client", mk_module(&[])).unwrap();
            }
        }
        let handle = ctx.heap().alloc_object(dummy_type_desc("Context"), vec![], NativeData::LoadContextHandle(id));
        let _root = ctx.heap().pin_root(handle);
        let start = std::time::Instant::now();
        let first = lctx_assemblies(&ctx, &handle).unwrap();
        println!("cold_{count} {}", start.elapsed().as_nanos());
        let _keep = ctx.heap().pin_root(first);
        let start = std::time::Instant::now();
        for _ in 0..rounds {
            std::hint::black_box(lctx_assemblies(&ctx, &handle).unwrap());
        }
        println!("warm_{count} {}", start.elapsed().as_nanos() / rounds);
    }
}

#[test]
fn cache_cleanup_snapshots_plan_ids_and_clears_only_owned_receivers() {
    use crate::metadata::private_imports::{PrivateImports, SharedTarget};
    let ctx = crate::vm::VmContext::new();
    let loader = ctx.loader();
    assert!(loader.clear_context_receivers(ContextId::ROOT).is_none());
    let client = loader.create_collectible_context("client");
    assert_eq!(loader.clear_context_receivers(client), Some(vec![]));
    let registry = &ctx.core().loader().context_registry;
    let (plain, linked, sibling, first, other, target) = {
        let mut r = registry.lock();
        let owner = r.create_collectible("owner");
        let mut dependency = mk_module(&[]);
        dependency.functions.push(stub_function("Demo.Read"));
        let assembly = r.load_into(owner, "dependency", dependency).unwrap();
        let module = r.assembly_module(assembly).unwrap();
        let plain = r.load_into(client, "plain", mk_module(&[])).unwrap();
        let sibling = r.create_collectible("sibling");
        let mut publish = |id| {
            let mut imports = PrivateImports::default();
            let target = SharedTarget { assembly, module: module.clone() };
            imports.bind("dep".into(), target, crate::object::Value::Null);
            imports.fixture_direct_call("dep", "Demo.Read");
            r.load_linked(id, "caller", mk_module(&[]), imports, true).unwrap()
        };
        let linked = publish(client);
        let other = publish(sibling);
        (plain, linked, sibling, r.assembly_module(linked).unwrap(),
            r.assembly_module(other).unwrap(), SharedTarget { assembly, module })
    };
    let (_, a) = first.private_call("Demo.Read").unwrap().unwrap();
    let (_, b) = other.private_call("Demo.Read").unwrap().unwrap();
    assert!(a.accepts(TypeId(1), || true) && b.accepts(TypeId(1), || true));
    assert_eq!(loader.clear_context_receivers(client), Some(vec![plain, linked]));
    assert!(!a.accepts(TypeId(1), || false));
    assert!(b.accepts(TypeId(1), || false));
    assert!(loader.context_active(sibling));

    let (ids, held) = registry.lock().cache_cleanup(client).unwrap();
    let late = std::thread::scope(|scope| scope.spawn(|| {
        let mut r = registry.lock();
        let mut imports = PrivateImports::default();
        imports.bind("dep".into(), target, crate::object::Value::Null);
        imports.fixture_direct_call("dep", "Demo.Read");
        let late = r.load_linked(client, "late", mk_module(&[]), imports, true).unwrap();
        r.unload(client);
        late
    }).join().unwrap());
    assert_eq!(ids, [plain, linked]);
    let held = held.unwrap();
    assert_eq!(held.len(), 1);
    assert!(Arc::ptr_eq(&held[0].1, &first));
    assert_eq!(registry.lock().cache_cleanup(client).unwrap().1.unwrap().len(), 2);
    assert_eq!(loader.clear_context_receivers(client), Some(vec![plain, linked, late]));
    let mut r = registry.lock();
    let snapshot = r.liveness_snapshot();
    assert_eq!(r.reclaim(snapshot, &HashMap::new()).0, 1);
    assert!(r.cache_cleanup(client).is_none());
}

#[test]
fn concurrent_publication_binds_one_assembly_and_rejects_dependency_drift() {
    let registry = Arc::new(parking_lot::Mutex::new(ContextRegistry::new()));
    let context = registry.lock().create_collectible("parallel");
    let barrier = std::sync::Barrier::new(8);
    let publish = |digest: &str| {
        let mut imports = crate::metadata::private_imports::PrivateImports::default();
        imports.package = Some("api".into());
        imports.contents = vec!["entry".into(), digest.into()];
        let module = mk_module(&["Api.Counter"]);
        registry.lock().load_linked(context, "api", module, imports, false)
    };
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8).map(|_| scope.spawn(|| {
            barrier.wait();
            publish("first").unwrap()
        })).collect();
        let ids: HashSet<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        assert_eq!(ids.len(), 1);
    });
    assert!(matches!(publish("changed"), Err(super::ContextLoadError::Conflict(_))));
    assert_eq!(registry.lock().context_assemblies(context).len(), 1);
}

#[test]
fn automatic_owner_survives_late_publication_and_explicit_unload_counts_once() {
    let mut registry = ContextRegistry::new();
    let id = registry.create_collectible("auto");
    registry.enable_automatic(id);
    let before = registry.liveness_snapshot();
    let aid = registry.load_into(id, "api", mk_module(&["Api"])).unwrap();
    assert_eq!(registry.reclaim(before, &HashMap::new()).0, 0);
    assert_eq!(registry.context_assemblies(id), [aid]);
    assert_eq!(registry.unload(id), UnloadOutcome::Marked);
    assert_eq!(registry.unloading_flag().load(Ordering::Relaxed), 1);
    assert_eq!(registry.reclaim(registry.liveness_snapshot(), &HashMap::new()).0, 1);
    assert_eq!(registry.unloading_flag().load(Ordering::Relaxed), 0);
}

#[test]
fn package_binding_is_stable_until_unload() {
    let mut r = ContextRegistry::new();
    let a = r.create_collectible("client");
    let b = r.create_collectible("client");
    let load = |r: &mut ContextRegistry, owner, name: &str| {
        let mut imports = crate::metadata::private_imports::PrivateImports::default();
        imports.package = Some(name.to_owned());
        r.load_linked(owner, "renamed", mk_module(&[]), imports, false).unwrap()
    };
    let first = load(&mut r, a, "api");
    let other = load(&mut r, b, "api");
    assert_eq!(r.active_ids(), [ContextId::ROOT, a, b]);
    assert_eq!(r.package_assembly(a, "renamed"), None);
    assert_eq!(r.package_assembly(a, "api"), Some(first));
    let extra = load(&mut r, a, "extra");
    let before = r.assembly_projections(a).unwrap();
    assert_eq!(load(&mut r, a, "api"), first);
    assert_eq!(r.package_assembly(a, "extra"), Some(extra));
    let mut imports = crate::metadata::private_imports::PrivateImports::default();
    imports.package = Some("api".into());
    let second = r.load_linked(a, "copy", mk_module(&[]), imports, true).unwrap();
    assert_eq!(r.package_assembly(a, "api"), Some(first));
    assert_eq!(r.context_assemblies(a), [first, extra, second]);
    let snapshot = r.assembly_projections(a).unwrap();
    assert_eq!(snapshot.slots().iter().map(|(id, _)| *id).collect::<Vec<_>>(), [first, extra, second]);
    assert_eq!(before.slots().len(), 2);
    assert!(std::ptr::eq(snapshot.slots(), r.assembly_projections(a).unwrap().slots()));
    for (id, slot) in snapshot.slots() {
        assert!(Arc::ptr_eq(slot, &r.projection(&NativeData::AssemblyHandle(*id)).unwrap()));
    }
    r.unload(a);
    assert_eq!(r.active_ids(), [ContextId::ROOT, b]);
    assert_eq!(r.package_assembly(a, "api"), None);
    assert_eq!(r.reclaim(r.liveness_snapshot(), &HashMap::new()).0, 1);
    assert_eq!(r.package_assembly(b, "api"), Some(other));
    assert!(r.assembly_projections(a).is_none());
}

#[test]
fn unload_root_is_rejected() {
    let mut r = ContextRegistry::new();
    assert_eq!(r.unload(ContextId::ROOT), UnloadOutcome::RootRejected);
    assert_eq!(r.context_state(ContextId::ROOT), Some(ContextState::Active));
}

#[test]
fn unload_collectible_marks_unloading_and_is_idempotent() {
    let mut r = ContextRegistry::new();
    let flag = r.unloading_flag();
    let c = r.create_collectible("x");
    assert_eq!(r.context_state(c), Some(ContextState::Active));
    assert_eq!(flag.load(Ordering::Relaxed), 0);

    assert_eq!(r.unload(c), UnloadOutcome::Marked);
    assert_eq!(r.context_state(c), Some(ContextState::Unloading));
    assert_eq!(flag.load(Ordering::Relaxed), 1);

    // idempotent — second unload is a no-op
    assert_eq!(r.unload(c), UnloadOutcome::AlreadyUnloading);
    assert_eq!(flag.load(Ordering::Relaxed), 1);
}

#[test]
fn resident_projection_snapshot_excludes_retired_assemblies_after_reset() {
    let mut r = ContextRegistry::new();
    let root = ContextId::ROOT;
    let original = r.assembly_projections(root).unwrap();
    r.publish_resident(super::ResidentPackage { name: "demo".into(), ..Default::default() });
    let loaded = r.assembly_projections(root).unwrap();
    r.reset_resident();
    assert_eq!(original.slots().len(), 1);
    assert_eq!(loaded.slots().len(), 2);
    assert_eq!(loaded.slots()[1].0, AssemblyId(1));
    let reset = r.assembly_projections(root).unwrap();
    assert_eq!(reset.slots().len(), 1);
    assert!(Arc::ptr_eq(&original.slots()[0].1, &reset.slots()[0].1));
}

#[test]
fn unload_unknown_context_not_found() {
    let mut r = ContextRegistry::new();
    assert_eq!(r.unload(ContextId(999)), UnloadOutcome::NotFound);
}

// Model the gap between checking the context before I/O and publishing the decoded module.
#[test]
fn late_context_load_cannot_publish_after_unload_or_reclamation() {
    let mut registry = ContextRegistry::new();
    for reclaim in [false, true] {
        let context = registry.create_collectible("plugin");
        assert_eq!(registry.context_state(context), Some(ContextState::Active));
        let module = mk_module(&["Demo.Late"]);
        let descriptor = Arc::downgrade(&module.type_registry["Demo.Late"]);
        assert_eq!(registry.unload(context), UnloadOutcome::Marked);
        if reclaim {
            assert_eq!(registry.reclaim(registry.liveness_snapshot(), &HashMap::new()).0, 1);
        }
        assert!(matches!(
            registry.load_into(context, "late", module),
            Err(super::ContextLoadError::Inactive)
        ));
        assert!(registry.context_assemblies(context).is_empty());
        assert!(descriptor.upgrade().is_none(), "rejected module retained its type");
        assert!(registry.pending.td_to_ctx.is_empty());
        if !reclaim {
            assert_eq!(registry.reclaim(registry.liveness_snapshot(), &HashMap::new()).0, 1);
        }
    }
    assert!(matches!(
        registry.load_into(ContextId(999), "missing", mk_module(&[])),
        Err(super::ContextLoadError::Inactive)
    ));
    let active = registry.create_collectible("next");
    let first = registry.load_into(active, "valid", mk_module(&["Demo.Late"])).unwrap();
    assert_eq!(first.0, 1, "rejected loads must not reserve an assembly id");
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_context_snapshot() {
    for (history, active, pending, iterations) in [
        (0, 0, 1, 100_000),
        (4096, 512, 1, 2_000),
        (0, 0, 512, 1_000),
    ] {
        let mut registry = ContextRegistry::new();
        for i in 0..history + active + pending {
            let context = registry.create_collectible("plugin");
            registry.load_into(context, "dep", mk_module(&["A", "B", "C", "D"])).unwrap();
            if i < history || i >= history + active {
                registry.unload(context);
            }
            if i + 1 == history {
                assert_eq!(registry.reclaim(registry.liveness_snapshot(), &HashMap::new()).0, history);
            }
        }
        let start = std::time::Instant::now();
        for _ in 0..iterations {
            std::hint::black_box(registry.liveness_snapshot());
        }
        println!("snapshot history={history} active={active} pending={pending} ns={}",
            start.elapsed().as_nanos() / iterations);
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_context_cycles() {
    for (retained, batch, rounds) in [(0, 1, 1024), (0, 128, 16), (256, 1, 256)] {
        let mut registry = ContextRegistry::new();
        let mut live = HashMap::new();
        let load = |registry: &mut ContextRegistry| {
            let id = registry.create_collectible("plugin");
            registry.load_into(id, "dep", mk_module(&["A", "B", "C", "D"])).unwrap();
            registry.unload(id);
            id
        };
        for _ in 0..retained {
            live.insert(load(&mut registry), super::Retention { contexts: 1, ..Default::default() });
        }
        let start = std::time::Instant::now();
        for _ in 0..rounds {
            for _ in 0..batch {
                load(&mut registry);
            }
            assert_eq!(registry.reclaim(registry.liveness_snapshot(), &live).0, batch);
        }
        println!("cycles retained={retained} batch={batch} ns={}", start.elapsed().as_nanos() / rounds);
    }
}

#[test]
fn snapshots_share_unchanged_indexes_and_isolate_reclamation() {
    let mut registry = ContextRegistry::new();
    let id = registry.create_collectible("plugin");
    let aid = registry.load_into(id, "dep", mk_module(&["Demo.A"])).unwrap();
    registry.unload(id);
    let report = registry.liveness_snapshot();
    let sweep = registry.liveness_snapshot();
    assert!(std::sync::Arc::ptr_eq(&report, &sweep));
    assert_eq!(registry.reclaim(sweep, &retained_context(id)).0, 0);
    assert!(std::sync::Arc::ptr_eq(&report, &registry.liveness_snapshot()));
    assert_eq!(registry.reclaim(registry.liveness_snapshot(), &HashMap::new()).0, 1);
    assert!(registry.liveness_snapshot().is_empty());
    assert_eq!(report.asm_to_ctx.get(&aid.0), Some(&id));
    assert_eq!(report.td_to_ctx.len(), 1);
}

#[test]
fn snapshot_indexes_only_contexts_eligible_for_this_collection() {
    let mut registry = ContextRegistry::new();
    let active = registry.create_collectible("active");
    registry.load_into(active, "dep", mk_module(&["A"])).unwrap();
    let pending = registry.create_collectible("pending");
    registry.load_into(pending, "dep", mk_module(&["A"])).unwrap();
    registry.unload(pending);
    let snapshot = registry.liveness_snapshot();
    assert_eq!(snapshot.td_to_ctx.len(), 1);
    assert_eq!(snapshot.asm_to_ctx.len(), 1);
    assert_eq!(snapshot.retained_context(0, &NativeData::LoadContextHandle(active)), None);
    assert_eq!(snapshot.retained_context(0, &NativeData::LoadContextHandle(pending)), Some(pending));
}

#[test]
fn snapshot_preserves_empty_context_handles_and_late_unloads_across_sweeps() {
    let mut registry = ContextRegistry::new();
    let empty = registry.create_collectible("empty");
    registry.unload(empty);
    let first = registry.liveness_snapshot();
    assert!(!first.is_empty());
    let live = first.retained_context(0, &NativeData::LoadContextHandle(empty)).unwrap();
    let late = registry.create_collectible("late");
    let aid = registry.load_into(late, "dep", mk_module(&["Demo.Late"])).unwrap();
    registry.unload(late);
    assert_eq!(registry.reclaim(first.clone(), &retained_context(live)).0, 0);
    assert_eq!(registry.reclaim(first, &HashMap::new()).0, 1);
    let second = registry.liveness_snapshot();
    assert_eq!(second.retained_context(0, &NativeData::AssemblyHandle(aid)), Some(late));
    assert_eq!(registry.reclaim(second, &HashMap::new()).0, 1);
    assert_eq!(registry.pending.td_to_ctx.capacity(), 0);
    assert_eq!(registry.pending.asm_to_ctx.capacity(), 0);
    assert_eq!(registry.pending.unloading.capacity(), 0);
}

#[test]
fn publication_rechecks_the_dependency_after_resolver_reentry() {
    use crate::metadata::private_imports::{PrivateImports, SharedTarget};
    let mut registry = ContextRegistry::new();
    let owner = registry.create_collectible("owner");
    let client = registry.create_collectible("client");
    let assembly = registry.load_into(owner, "library", mk_module(&["Demo.Lib"])).unwrap();
    let module = registry.assembly_module(assembly).unwrap();
    let mut imports = PrivateImports::default();
    imports.bind("library.zbin".into(), SharedTarget { assembly, module }, crate::object::Value::Null);
    registry.unload(owner);
    assert!(matches!(registry.load_linked(client, "entry", mk_module(&[]), imports, false),
        Err(super::ContextLoadError::Inactive)));
    assert!(registry.context_assemblies(client).is_empty());
}

#[test]
fn repeated_unload_releases_private_metadata_but_keeps_the_live_sibling() {
    let mut registry = ContextRegistry::new();
    let sibling = registry.create_collectible("sibling");
    let live = registry.load_into(sibling, "dep", mk_module(&["Demo.A"])).unwrap();
    let original = registry.assembly_types(live)[0].clone();
    for _ in 0..128 {
        let context = registry.create_collectible("plugin");
        let id = registry.load_into(context, "dep", mk_module(&["Demo.A"])).unwrap();
        let module = Arc::downgrade(&registry.assembly_module(id).unwrap());
        let ty = Arc::downgrade(&registry.assembly_types(id)[0]);
        assert_eq!(registry.unload(context), UnloadOutcome::Marked);
        assert_eq!(registry.reclaim(registry.liveness_snapshot(), &HashMap::new()).0, 1);
        assert!(module.upgrade().is_none() && ty.upgrade().is_none());
        assert!(registry.pending.td_to_ctx.is_empty());
        assert!(registry.pending.asm_to_ctx.is_empty());
        assert!(Arc::ptr_eq(&registry.assembly_types(live)[0], &original));
    }
}

#[test]
fn unload_indexes_only_the_collectible_types_not_root() {
    let mut r = ContextRegistry::new();
    // root load → NOT in td_to_ctx (snapshot has empty td map)
    let _ra = r.load_into(ContextId::ROOT, "extra", mk_module(&["R.T"])).unwrap();
    // Only the unloading context contributes type pointers.
    let c = r.create_collectible("x");
    let aid = r.load_into(c, "dep", mk_module(&["Demo.A"])).unwrap();
    let td_ptr = Arc::as_ptr(&r.assembly_types(aid)[0]) as usize;

    assert!(r.liveness_snapshot().is_empty());
    r.unload(c);
    let snap = r.liveness_snapshot();
    assert_eq!(snap.retained_context(td_ptr, &NativeData::None), Some(c));
    // an unrelated ptr resolves to None
    assert_eq!(snap.retained_context(0xDEAD, &NativeData::None), None);
}

#[test]
fn reclaim_frees_unreferenced_unloading_context() {
    let mut r = ContextRegistry::new();
    let flag = r.unloading_flag();
    let c = r.create_collectible("x");
    let aid = r.load_into(c, "dep", mk_module(&["Demo.A", "Demo.B"])).unwrap();
    assert_eq!(r.assembly_types(aid).len(), 2);

    r.unload(c);
    assert_eq!(flag.load(Ordering::Relaxed), 1);

    // no live references → reclaimed
    let reclaimed = r.reclaim(r.liveness_snapshot(), &HashMap::new());
    assert_eq!(reclaimed.0, 1);
    assert_eq!(r.context_state(c), Some(ContextState::Reclaimed));
    assert!(r.assembly_types(aid).is_empty()); // arena (module) freed
    assert_eq!(flag.load(Ordering::Relaxed), 0);

    // snapshot no longer maps the freed types
    assert!(r.liveness_snapshot().is_empty());
}

#[test]
fn reclaim_keeps_referenced_unloading_context() {
    let mut r = ContextRegistry::new();
    let c = r.create_collectible("x");
    let aid = r.load_into(c, "dep", mk_module(&["Demo.A"])).unwrap();
    r.unload(c);

    // c is live this cycle → NOT reclaimed (Erlang: wait for it to die)
    let mut live = HashMap::new();
    live.insert(c, super::Retention { contexts: 1, ..Default::default() });
    let reclaimed = r.reclaim(r.liveness_snapshot(), &live);
    assert_eq!(reclaimed.0, 0);
    assert_eq!(r.context_state(c), Some(ContextState::Unloading));
    assert_eq!(r.assembly_types(aid).len(), 1); // arena still alive

    // next cycle, no longer referenced → reclaimed
    assert_eq!(r.reclaim(r.liveness_snapshot(), &HashMap::new()).0, 1);
    assert_eq!(r.context_state(c), Some(ContextState::Reclaimed));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_context_retention() {
    let ty = dummy_type_desc("Std.Runtime.AssemblyLoadContext");
    for (kept, expired, rounds) in [(0, 1, 4096), (1, 0, 4096), (256, 0, 256), (256, 256, 64)] {
        let loader = crate::loader::LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
        let reclaimer = loader.context_reclaimer(Arc::new(|_, _| {}));
        let mut objects = Vec::new();
        for _ in 0..kept {
            let mut registry = loader.context_registry.lock();
            let id = registry.create_collectible("kept");
            registry.unload(id);
            let mut handle = crate::object::OwnedObject::of_type(ty.clone());
            handle.set_native(NativeData::LoadContextHandle(id));
            objects.push(handle);
        }
        let mut elapsed = std::time::Duration::ZERO;
        for _ in 0..rounds {
            if expired > 0 {
                let mut registry = loader.context_registry.lock();
                for _ in 0..expired {
                    let id = registry.create_collectible("expired");
                    registry.unload(id);
                }
            }
            let start = std::time::Instant::now();
            let mut snapshot = reclaimer.snapshot(&|_| false);
            for object in &objects {
                snapshot.observe_live_object(object);
            }
            snapshot.reclaim();
            elapsed += start.elapsed();
            assert_eq!(loader.context_registry.lock().unloading_flag().load(Ordering::Relaxed), kept);
        }
        println!("retention_{kept}_{expired} {} ns", elapsed.as_nanos() / rounds);
    }
}

#[test]
fn retention_counts_are_replaced_each_sweep_before_reclamation() {
    let loader = crate::loader::LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
    let id = loader.context_registry.lock().create_collectible("plugin");
    loader.context_registry.lock().unload(id);
    let mut handle = crate::object::OwnedObject::of_type(dummy_type_desc("Std.Runtime.AssemblyLoadContext"));
    handle.set_native(NativeData::LoadContextHandle(id));
    let reclaimer = loader.context_reclaimer(Arc::new(|_, _| {}));
    for count in [2, 1] {
        let mut snapshot = reclaimer.snapshot(&|_| false);
        for _ in 0..count {
            snapshot.observe_live_object(&handle);
        }
        snapshot.reclaim();
        let report = loader.context_registry.lock().diagnostics(id);
        assert!(report.starts_with(&format!("Unloading Context={count} ")), "{report}");
    }
    reclaimer.snapshot(&|_| false).reclaim();
    assert_eq!(loader.context_registry.lock().context_state(id), Some(ContextState::Reclaimed));
}

#[test]
fn reclaim_considers_only_contexts_unloading_when_marking_finished() {
    let loader = crate::loader::LoaderState::new(
        Arc::new(crate::pal::fs::MemoryFs::new()),
    );
    let (pending, active) = {
        let mut registry = loader.context_registry.lock();
        let pending = registry.create_collectible("pending");
        let active = registry.create_collectible("active");
        registry.unload(pending);
        (pending, active)
    };
    let reclaimer = loader.context_reclaimer(Arc::new(|_, _| {}));
    let marked = reclaimer.snapshot(&|_| false);

    let (new_context, new_assembly) = {
        let mut registry = loader.context_registry.lock();
        registry.unload(active);
        let context = registry.create_collectible("created during sweep");
        let assembly = registry.load_into(context, "dep", mk_module(&["Demo.New"])).unwrap();
        registry.unload(context);
        (context, assembly)
    };
    marked.reclaim();

    {
        let registry = loader.context_registry.lock();
        assert_eq!(registry.context_state(pending), Some(ContextState::Reclaimed));
        assert_eq!(registry.context_state(active), Some(ContextState::Unloading));
        assert_eq!(registry.context_state(new_context), Some(ContextState::Unloading));
        assert_eq!(registry.assembly_types(new_assembly).len(), 1);
    }

    reclaimer.snapshot(&|_| false).reclaim();
    let registry = loader.context_registry.lock();
    assert_eq!(registry.context_state(active), Some(ContextState::Reclaimed));
    assert_eq!(registry.context_state(new_context), Some(ContextState::Reclaimed));
    assert!(registry.assembly_types(new_assembly).is_empty());
}

#[test]
fn losing_the_last_managed_handle_does_not_request_unload() {
    use crate::gc::{GcConfig, GcMode, Heap};

    for mode in [GcMode::GenerationalMarkSweep, GcMode::StwMarkSweep] {
        let heap = Heap::new(GcConfig { mode, ..Default::default() });
        let loader = crate::loader::LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
        heap.set_context_reclaimer(loader.context_reclaimer(Arc::new(|_, _| {})));
        let (ctx, module, ty) = {
            let mut registry = loader.context_registry.lock();
            let ctx = registry.create_collectible("plugin");
            let aid = registry.load_into(ctx, "dep", mk_module(&["Demo.A"])).unwrap();
            let module = Arc::downgrade(&registry.assembly_module(aid).unwrap());
            let ty = Arc::downgrade(&registry.assembly_types(aid)[0]);
            (ctx, module, ty)
        };
        let handle = heap.alloc_object(
            dummy_type_desc("Std.Runtime.AssemblyLoadContext"), vec![], NativeData::LoadContextHandle(ctx),
        );
        let weak = heap.make_weak(&handle).unwrap();
        heap.collect_full();
        assert!(heap.upgrade_weak(&weak).is_none());

        // Exercise the reclaim path as well as the no-pending-unloads fast path.
        let sibling = loader.context_registry.lock().create_collectible("sibling");
        assert_eq!(loader.context_registry.lock().unload(sibling), UnloadOutcome::Marked);
        heap.collect_full();
        {
            let mut registry = loader.context_registry.lock();
            assert_eq!(registry.context_state(sibling), Some(ContextState::Reclaimed));
            assert_eq!(registry.context_state(ctx), Some(ContextState::Active));
            assert!(module.upgrade().is_some() && ty.upgrade().is_some());
            assert_eq!(registry.unload(ctx), UnloadOutcome::Marked);
        }
        heap.collect_full();
        assert_eq!(loader.context_registry.lock().context_state(ctx), Some(ContextState::Reclaimed));
        assert!(module.upgrade().is_none() && ty.upgrade().is_none());
    }
}

#[test]
fn full_gc_releases_same_named_modules_after_last_assembly_handle() {
    use crate::gc::{GcConfig, GcMode, Heap};

    for mode in [GcMode::GenerationalMarkSweep, GcMode::StwMarkSweep] {
        let heap = Heap::new(GcConfig { mode, ..Default::default() });
        let loader = crate::loader::LoaderState::new(
            Arc::new(crate::pal::fs::MemoryFs::new()),
        );
        heap.set_context_reclaimer(loader.context_reclaimer(Arc::new(|_, _| {})));
        let pending = loader.context_registry.lock().unloading_flag();
        let assembly_type = dummy_type_desc("Std.Reflection.Assembly");
        let mut roots = heap.pinned_roots();
        let mut probes = Vec::new();
        for i in 0..16 {
            let (ctx, aid) = {
                let mut registry = loader.context_registry.lock();
                let ctx = registry.create_collectible("plugin");
                let aid = registry.load_into(ctx, "dep", mk_module(&["Demo.A"])).unwrap();
                // Weak probes must not keep the arena or its descriptors alive.
                let module = Arc::downgrade(&registry.assembly_module(aid).unwrap());
                let ty = Arc::downgrade(&registry.assembly_types(aid)[0]);
                probes.push((ctx, aid, module, ty));
                (ctx, aid)
            };
            let handle = heap.alloc_object(assembly_type.clone(), vec![], NativeData::AssemblyHandle(aid));
            if i % 2 == 0 {
                roots.pin(handle);
            }
            assert_eq!(loader.context_registry.lock().unload(ctx), UnloadOutcome::Marked);
        }
        assert_eq!(pending.load(Ordering::Relaxed), probes.len());

        heap.collect_full();
        assert_eq!(pending.load(Ordering::Relaxed), probes.len() / 2);
        {
            let registry = loader.context_registry.lock();
            for (i, (ctx, aid, module, ty)) in probes.iter().enumerate() {
                if i % 2 == 0 {
                    assert_eq!(registry.context_state(*ctx), Some(ContextState::Unloading));
                    assert!(Arc::ptr_eq(&module.upgrade().unwrap(), &registry.assembly_module(*aid).unwrap()));
                    assert!(Arc::ptr_eq(&ty.upgrade().unwrap(), &registry.assembly_types(*aid)[0]));
                } else {
                    assert_eq!(registry.context_state(*ctx), Some(ContextState::Reclaimed));
                    assert!(module.upgrade().is_none() && ty.upgrade().is_none());
                }
            }
        }

        drop(roots);
        heap.collect_full();
        assert_eq!(pending.load(Ordering::Relaxed), 0);
        let registry = loader.context_registry.lock();
        assert!(registry.liveness_snapshot().is_empty());
        for (ctx, aid, module, ty) in probes {
            assert_eq!(registry.context_state(ctx), Some(ContextState::Reclaimed));
            assert!(registry.assembly_module(aid).is_none());
            assert!(module.upgrade().is_none() && ty.upgrade().is_none());
        }
    }
}

#[test]
fn reflection_handles_are_retention_edges() {
    let mut r = ContextRegistry::new();
    let c = r.create_collectible("x");
    let aid = r.load_into(c, "dep", mk_module(&["Demo.A"])).unwrap();
    r.unload(c);
    let snap = r.liveness_snapshot();

    // AssemblyHandle → its context
    assert_eq!(snap.retained_context(0, &NativeData::AssemblyHandle(aid)), Some(c));
    // LoadContextHandle → the context itself
    assert_eq!(snap.retained_context(0, &NativeData::LoadContextHandle(c)), Some(c));
    // root assembly / root context handles → None (not collectible)
    assert_eq!(
        snap.retained_context(0, &NativeData::LoadContextHandle(ContextId::ROOT)),
        None
    );
}

fn stub_function(name: &str) -> crate::metadata::Function {
    use crate::metadata::Function;
    use crate::zpkg::ir::{BasicBlock, Terminator};
    use crate::zpkg::ir::ExecMode;
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: 0,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: Vec::new(),
            terminator: Terminator::Ret { reg: None },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

#[test]
fn assembly_function_names_lists_free_functions_only() {
    let mut m = mk_module(&["Ns.C"]);
    for n in [
        "Ns.zeta",                       // free
        "Ns.alpha",                      // free
        "top",                           // free, global namespace
        "Ns.C.Method",                   // static method of a type → not free
        "Ns.alpha$impl",                 // synthesized body
        "Ns.__attr$fn$alpha$0",          // attribute factory
        "Ns.alpha__lambda_0",            // lifted lambda
        "Ns.alpha__mg_thunk_1",          // method-group thunk
        "Ns.overload$1$int",             // signature-overload key → a real free function
        "Ns.generic:int",                // generic specialization
        "Ns.C.__static_init__",          // static initializer
    ] {
        let index = m.functions.len();
        m.func_index.insert(n.to_string(), index);
        m.functions.push(stub_function(n));
    }
    let mut r = ContextRegistry::new();
    let c = r.create_collectible("x");
    let aid = r.load_into(c, "dep", m).unwrap();
    assert_eq!(r.assembly_function_names(aid), vec!["Ns.alpha", "Ns.overload$1$int", "Ns.zeta", "top"]);
    assert_eq!(r.assembly_function_index(aid, "Ns.alpha"), Some(1));
    assert_eq!(r.assembly_function_index(aid, "Ns.C.Method"), Some(3));
    assert_eq!(r.assembly_function_index(AssemblyId::ROOT, "Ns.alpha"), None);
}

#[test]
fn reflected_member_retains_its_assembly_context() {
    let mut registry = ContextRegistry::new();
    let context = registry.create_collectible("plugin");
    let assembly = registry.load_into(context, "dep", mk_module(&[])).unwrap();
    let member = NativeData::MemberAssembly(assembly);
    registry.unload(context);
    let snapshot = registry.liveness_snapshot();
    assert_eq!(snapshot.retained_context(0, &member), Some(context));
}

#[test]
fn reflection_scope_never_rebinds_a_private_declaration_to_the_entry_module() {
    use crate::loader::{LoaderState, RuntimeLoader};
    use crate::loader::runtime::NoopLoadObserver;
    use crate::metadata::{builtin_catalog::BuiltinCatalog, MetadataState, ThreadMetadataState};

    static CATALOG: BuiltinCatalog = BuiltinCatalog::new(&[]);
    let module = |names: &[&str]| {
        let mut module = mk_module(names);
        module.func_index.insert("Demo.A.get_Name".into(), 0);
        module.functions.push(stub_function("Demo.A.get_Name"));
        module
    };
    let state = LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
    let metadata = MetadataState::new(Some(Arc::new(module(&["Demo.A", "Demo.RootOnly"]))), &CATALOG);
    let cache = ThreadMetadataState::new();
    let scope = |assembly| RuntimeLoader::new(&state, &metadata, &cache, &NoopLoadObserver)
        .reflection_scope(assembly);
    let root = scope(AssemblyId::ROOT);
    let entry = root.resolve_type("Demo.A").unwrap();
    assert!(root.resolve_type("Demo.RootOnly").is_some());
    assert_eq!(root.resolve_function("Demo.A.get_Name").unwrap().assembly_row(), None);

    let (context, assembly) = {
        let mut registry = state.context_registry.lock();
        let context = registry.create_collectible("plugin");
        let assembly = registry.load_into(context, "dep", module(&["Demo.A"])).unwrap();
        (context, assembly)
    };
    let private = scope(assembly);
    let local = private.resolve_type("Demo.A").unwrap();
    assert!(!Arc::ptr_eq(&entry, &local));
    assert!(Arc::ptr_eq(&local, &private.resolve_type("Demo.A").unwrap()));
    assert!(private.resolve_type("Demo.RootOnly").is_none());
    assert_eq!(private.resolve_function("Demo.A.get_Name").unwrap().assembly_row(), Some(0));
    let probe = Arc::downgrade(&local);
    drop(local);
    {
        let mut registry = state.context_registry.lock();
        assert_eq!(registry.unload(context), UnloadOutcome::Marked);
        let snapshot = registry.liveness_snapshot();
        assert_eq!(registry.reclaim(snapshot, &HashMap::new()).0, 1);
    }
    // The in-flight walk keeps its snapshot. A new walk cannot switch namespaces.
    assert!(private.resolve_type("Demo.A").is_some());
    drop(private);
    assert!(probe.upgrade().is_none());
    assert!(scope(assembly).resolve_type("Demo.A").is_none());
    assert!(scope(assembly).resolve_function("Demo.A.get_Name").is_none());
    assert!(Arc::ptr_eq(&entry, &root.resolve_type("Demo.A").unwrap()));
}

#[test]
fn unload_releases_snapshot_capacity_with_a_pinned_sibling() {
    let mut registry = ContextRegistry::new();
    let pinned = registry.create_collectible("pinned");
    let assembly = registry.load_into(pinned, "dep", mk_module(&["Demo.A"])).unwrap();
    registry.unload(pinned);
    for _ in 0..2048 {
        let plugin = registry.create_collectible("temporary");
        registry.load_into(plugin, "dep", mk_module(&["Demo.A"])).unwrap();
        registry.unload(plugin);
    }
    let snapshot = registry.liveness_snapshot();
    assert_eq!(registry.reclaim(snapshot, &retained_context(pinned)).0, 2048);
    let next = registry.liveness_snapshot();
    assert_eq!(next.asm_to_ctx.get(&assembly.0), Some(&pinned));
    assert_eq!(next.unloading, HashSet::from([pinned]));
    assert_eq!(next.td_to_ctx.len(), 1);
    let sizes = [next.unloading.capacity(), next.asm_to_ctx.capacity(), next.td_to_ctx.capacity()];
    assert!(sizes.iter().all(|&n| n < 1024), "retained capacities: {sizes:?}");
    assert_eq!(registry.reclaim(next, &HashMap::new()).0, 1);
}

#[test]
fn collectible_instance_descriptor_pin_ends_after_the_last_borrower() {
    use crate::gc::Heap;
    for incremental in [false, true] {
        let heap = Heap::default();
        let loader = crate::loader::LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
        heap.set_context_reclaimer(loader.context_reclaimer(Arc::new(|_, _| {})));
        let (ctx, module, ty) = {
            let mut registry = loader.context_registry.lock();
            let ctx = registry.create_collectible("plugin");
            let aid = registry.load_into(ctx, "dep", mk_module(&["Demo.A"])).unwrap();
            let module = Arc::downgrade(&registry.assembly_module(aid).unwrap());
            let ty = Arc::downgrade(&registry.assembly_types(aid)[0]);
            (ctx, module, ty)
        };
        let collect = || {
            if incremental {
                for _ in 0..1024 {
                    if heap.run_major_slice_for_test(1) { return; }
                }
                panic!("major collection did not finish");
            }
            heap.collect_full();
        };
        let instance = heap.alloc_object(ty.upgrade().unwrap(), vec![], NativeData::None);
        let pin = heap.pin_root(instance);
        loader.context_registry.lock().unload(ctx);
        collect();
        assert!(module.upgrade().is_some() && ty.upgrade().is_some());
        heap.unpin_root(pin);
        collect();
        assert!(module.upgrade().is_none() && ty.upgrade().is_none());
    }
}

#[test]
fn instance_allocated_between_sweep_slices_protects_its_descriptor() {
    use crate::gc::{GcMode, Heap};
    let heap = Heap::default();
    heap.set_mode(GcMode::GenerationalMarkSweep);
    heap.set_nursery_bytes_for_test(1 << 40);
    let loader = crate::loader::LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
    heap.set_context_reclaimer(loader.context_reclaimer(Arc::new(|_, _| {})));
    let garbage = dummy_type_desc("Garbage");
    let _keep = heap.pin_root(heap.alloc_object(garbage.clone(), vec![], NativeData::None));
    for _ in 0..12_000 {
        heap.alloc_object(garbage.clone(), vec![], NativeData::None);
    }
    let (ctx, ty) = {
        let mut registry = loader.context_registry.lock();
        let ctx = registry.create_collectible("plugin");
        let aid = registry.load_into(ctx, "dep", mk_module(&["Demo.A"])).unwrap();
        registry.unload(ctx);
        (ctx, Arc::downgrade(&registry.assembly_types(aid)[0]))
    };
    for _ in 0..1024 {
        if heap.major_cycle_sweeping_for_test() { break; }
        assert!(!heap.run_major_slice_for_test(1));
    }
    assert!(heap.major_cycle_sweeping_for_test());
    let instance = heap.alloc_object(ty.upgrade().unwrap(), vec![], NativeData::None);
    let pin = heap.pin_root(instance);
    assert!(heap.finish_major_cycle_for_test());
    assert_eq!(loader.context_registry.lock().context_state(ctx), Some(ContextState::Unloading));
    assert!(ty.upgrade().is_some());
    heap.unpin_root(pin);
    heap.collect_full();
    assert_eq!(loader.context_registry.lock().context_state(ctx), Some(ContextState::Reclaimed));
    assert!(ty.upgrade().is_none());
}

#[test]
fn repeated_unload_drops_registry_entries_without_reusing_ids() {
    let mut r = ContextRegistry::new();
    for i in 1..=4096 {
        let cid = r.create_collectible("scan");
        let aid = r.load_into(cid, "plugin", mk_module(&["Plugin.Item"])).unwrap();
        assert_eq!((cid.0, aid.0), (i, i));
        assert_eq!(r.unload(cid), UnloadOutcome::Marked);
        assert_eq!(r.reclaim(r.liveness_snapshot(), &HashMap::new()).0, 1);
        assert_eq!(r.context_state(cid), Some(ContextState::Reclaimed));
        assert_eq!(r.unload(cid), UnloadOutcome::AlreadyUnloading);
        assert!(r.context_name(cid).is_none() && r.assembly_name(aid).is_none());
        assert_eq!((r.contexts.len(), r.assemblies.len()), (1, 1));
    }
    assert_eq!(r.context_state(ContextId(4097)), None);
}

#[test]
fn diagnostics_only_observe_retaining_edges_from_the_last_sweep() {
    let heap = crate::gc::Heap::default();
    let loader = crate::loader::LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
    heap.set_context_reclaimer(loader.context_reclaimer(Arc::new(|_, _| {})));
    let id = loader.context_registry.lock().create_collectible("observed");
    let report = || loader.context_registry.lock().diagnostics(id);
    assert_eq!(report(), "Active");
    let handle = heap.alloc_object(dummy_type_desc("Context"), vec![], NativeData::LoadContextHandle(id));
    let pin = heap.pin_root(handle);
    loader.context_registry.lock().unload(id);
    assert_eq!(report(), "Unloading");
    heap.collect_full();
    assert!(report().contains("Context=1"));
    heap.unpin_root(pin);
    heap.collect_full();
    assert_eq!(report(), "Reclaimed");
}

#[cfg(feature = "interp")]
#[test]
fn private_execution_plans_release_module_only_after_explicit_unload() {
    let ctx = crate::vm::VmContext::with_module(mk_module(&[]));
    ctx.loader().install_lazy_loader(None, 0);
    let mut module = mk_module(&[]);
    module.func_index.insert("Ping".into(), 0);
    module.functions.push(stub_function("Ping"));
    let assembly = ctx.loader().load_reflection_fixture(module);
    let context = ctx.loader().assembly_context(assembly).unwrap();
    let module = ctx.loader().assembly_module(assembly).unwrap();
    let weak = Arc::downgrade(&module);
    ctx.core().exec().engines.invoke_private(&ctx, assembly, &module, 0, &[]).unwrap();
    drop(module);
    ctx.heap().collect_full();
    assert!(weak.upgrade().is_some());
    assert_eq!(ctx.loader().context_diagnostics(context), "Active");
    ctx.loader().unload_context(context);
    ctx.heap().collect_full();
    assert!(weak.upgrade().is_none());
}

#[cfg(feature = "interp")]
#[test]
fn private_initializer_failure_is_local_and_released_with_the_assembly() {
    let name = "Demo.A.$cctor";
    let fixture = |include_body| {
        let mut module = with_private_static();
        Arc::make_mut(module.type_registry.get_mut("Demo.A").unwrap()).cold_mut().cctor_func = Some(name.into());
        if include_body {
            module.func_index.insert(name.into(), 0);
            module.functions.push(stub_function(name));
        }
        module
    };
    let ctx = crate::vm::VmContext::with_module(fixture(true));
    ctx.loader().install_lazy_loader(None, 0);
    let broken = ctx.loader().load_reflection_fixture(fixture(false));
    let working = ctx.loader().load_reflection_fixture(fixture(true));
    let failed = ctx.loader().assembly_module(broken).unwrap();
    let sibling = ctx.loader().assembly_module(working).unwrap();
    let weak = Arc::downgrade(&failed);
    let init = ctx.initialization();
    assert!(init.ensure_private_init(&failed, "Demo.A").is_err());
    assert!(init.ensure_private_init(&sibling, "Demo.A").is_ok());
    assert!(init.ensure_private_init(&failed, "Demo.A").is_err());
    assert!(!ctx.core().runtime().cctors.is_done("Demo.A"));
    let context = ctx.loader().assembly_context(broken).unwrap();
    drop(failed);
    ctx.heap().collect_full();
    assert!(weak.upgrade().is_some());
    ctx.loader().unload_context(context);
    ctx.heap().collect_full();
    assert!(weak.upgrade().is_none());
    assert!(init.ensure_private_init(&sibling, "Demo.A").is_ok());
}

fn with_private_static() -> Module {
    let mut module = mk_module(&["Demo.A"]);
    let ty = Arc::make_mut(module.type_registry.get_mut("Demo.A").unwrap());
    ty.cold_mut().static_fields = vec![crate::zpkg::ir::FieldDesc {
        name: "Saved".into(), type_tag: "object".into(), attributes: Box::new([]), visibility: 0,
    }].into_boxed_slice();
    module
}

#[test]
fn private_generic_statics_require_complete_concrete_arguments() {
    let mut module = mk_module(&[]);
    for (name, arity) in [
        ("Demo.Box", 1),
        ("Demo.Box<T>", 1),
        ("Demo.Box<Demo.List<T>>", 1),
        ("Demo.Pair<int>", 2),
        ("Demo.Box<Demo.List<int>>", 1),
    ] {
        let mut td = with_private_static().type_registry.remove("Demo.A").unwrap();
        let desc = Arc::make_mut(&mut td);
        desc.name = name.into();
        let cold = desc.cold_mut();
        cold.type_params = ["T".to_string(), "U".to_string()][..arity].into();
        cold.type_args = crate::object::TypeArgs::intern(&crate::object::type_args_from_name(name));
        cold.cctor_func = Some(format!("{name}.$cctor").into());
        module.type_registry.insert(name.into(), td);
    }
    module.prepare_private_statics(AssemblyId(1));
    let private = module.private.as_ref().unwrap();
    let (_, registry) = private.initializers.as_ref().unwrap();
    assert_eq!(registry.registered_count(), 1);
    for name in module.type_registry.keys() {
        assert_eq!(private.read(&format!("{name}.Saved")).is_some(), name == "Demo.Box<Demo.List<int>>");
    }
}

#[test]
fn private_static_cycle_needs_an_external_owner_in_both_major_collectors() {
    use crate::object::Value;
    for incremental in [false, true] {
        let heap = crate::gc::Heap::default();
        let loader = crate::loader::LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
        heap.set_context_reclaimer(loader.context_reclaimer(Arc::new(|_, _| {})));
        let make = |automatic| {
            let mut registry = loader.context_registry.lock();
            let id = registry.create_collectible("same");
            if automatic { registry.enable_automatic(id); }
            let aid = registry.load_into(id, "dep", with_private_static()).unwrap();
            let module = registry.assembly_module(aid).unwrap();
            let obj = heap.alloc_object(module.type_registry["Demo.A"].clone(), vec![], NativeData::None);
            (id, module, obj)
        };
        let (a, first, x) = make(false);
        let (b, second, y) = make(true);
        let wx = heap.make_weak(&x).unwrap();
        let wy = heap.make_weak(&y).unwrap();
        let fields = first.private.as_ref().unwrap();
        assert!(matches!(fields.read("Demo.A.Saved"), Some(Value::Null)));
        assert!(!fields.write("Demo.A.Saved", Value::I64(1)));
        assert!(fields.write("Demo.A.Saved", heap.alloc_array(vec![y])));
        assert!(second.private.as_ref().unwrap().write("Demo.A.Saved", x));
        let collect = || {
            if incremental {
                for _ in 0..1024 {
                    if heap.run_major_slice_for_test(1) { return; }
                }
                panic!("major collection did not finish");
            }
            heap.collect_full();
        };
        collect();
        assert!(loader.context_registry.lock().automatic(b));
        assert!(heap.upgrade_weak(&wx).is_some() && heap.upgrade_weak(&wy).is_some());
        let pin = heap.pin_root(x);
        loader.context_registry.lock().unload(a);
        collect();
        assert!(heap.upgrade_weak(&wy).is_some());
        assert!(matches!(fields.read("Demo.A.Saved"), Some(Value::Array(_))));
        heap.unpin_root(pin);
        collect();
        assert!(heap.upgrade_weak(&wx).is_none() && heap.upgrade_weak(&wy).is_none());
        assert!(matches!(fields.read("Demo.A.Saved"), Some(Value::Null)));
        let registry = loader.context_registry.lock();
        for id in [a, b] { assert_eq!(registry.context_state(id), Some(ContextState::Reclaimed)); }
        assert_eq!(registry.static_owners.load(Ordering::Acquire), 0);
    }
}

#[test]
fn private_static_minor_keeps_young_references_until_overwritten() {
    use crate::object::Value;
    let heap = crate::gc::Heap::default();
    heap.set_mode(crate::gc::GcMode::GenerationalMarkSweep);
    let loader = crate::loader::LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
    heap.set_context_reclaimer(loader.context_reclaimer(Arc::new(|_, _| {})));
    let (id, module) = {
        let mut registry = loader.context_registry.lock();
        let id = registry.create_collectible("young");
        let aid = registry.load_into(id, "dep", with_private_static()).unwrap();
        (id, registry.assembly_module(aid).unwrap())
    };
    let fields = module.private.as_ref().unwrap();
    let host = heap.alloc_object(dummy_type_desc("Host"), vec![], NativeData::None);
    let weak = heap.make_weak(&host).unwrap();
    assert!(fields.write("Demo.A.Saved", host));
    heap.collect_cycles();
    assert!(heap.upgrade_weak(&weak).is_some());
    assert!(fields.write("Demo.A.Saved", Value::Null));
    heap.collect_full();
    assert!(heap.upgrade_weak(&weak).is_none());
    assert_eq!(loader.context_registry.lock().context_state(id), Some(ContextState::Active));
    loader.context_registry.lock().unload(id);
    heap.collect_full();
    assert_eq!(loader.context_registry.lock().context_state(id), Some(ContextState::Reclaimed));
}

#[test]
fn private_static_changes_between_incremental_slices_are_observed_before_sweep() {
    let heap = crate::gc::Heap::default();
    let loader = crate::loader::LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
    heap.set_context_reclaimer(loader.context_reclaimer(Arc::new(|_, _| {})));
    let (id, module) = {
        let mut registry = loader.context_registry.lock();
        let id = registry.create_collectible("late");
        let aid = registry.load_into(id, "dep", with_private_static()).unwrap();
        (id, registry.assembly_module(aid).unwrap())
    };
    let ty = dummy_type_desc("Host");
    let child = heap.alloc_object(ty.clone(), vec![], NativeData::None);
    let weak = heap.make_weak(&child).unwrap();
    let array = heap.alloc_array(vec![child]);
    let pin = heap.pin_root(heap.alloc_object(ty.clone(), vec![], NativeData::None));
    for _ in 0..4096 { heap.alloc_object(ty.clone(), vec![], NativeData::None); }
    assert!(!heap.run_major_slice_for_test(1));
    assert!(heap.major_cycle_marking_for_test());
    let fields = module.private.as_ref().unwrap();
    assert!(fields.write("Demo.A.Saved", array));
    assert!(heap.finish_major_cycle_for_test());
    assert!(heap.upgrade_weak(&weak).is_some());

    loader.context_registry.lock().unload(id);
    for _ in 0..4096 { heap.alloc_object(ty.clone(), vec![], NativeData::None); }
    for _ in 0..1024 {
        if heap.major_cycle_sweeping_for_test() { break; }
        assert!(!heap.run_major_slice_for_test(1));
    }
    assert!(heap.major_cycle_sweeping_for_test());
    assert!(matches!(fields.read("Demo.A.Saved"), Some(crate::object::Value::Null)));
    assert!(heap.finish_major_cycle_for_test());
    assert!(heap.upgrade_weak(&weak).is_none());
    assert_eq!(loader.context_registry.lock().context_state(id), Some(ContextState::Reclaimed));
    heap.unpin_root(pin);
}

#[test]
fn private_static_already_marked_targets_skip_conditional_scan() {
    let heap = crate::gc::Heap::default();
    let loader = crate::loader::LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
    let service = loader.context_reclaimer(Arc::new(|_, _| {}));
    let (id, module) = {
        let mut registry = loader.context_registry.lock();
        let id = registry.create_collectible("fast");
        let aid = registry.load_into(id, "dep", with_private_static()).unwrap();
        registry.unload(id);
        (id, registry.assembly_module(aid).unwrap())
    };
    let target = heap.alloc_object(dummy_type_desc("Host"), vec![], NativeData::None);
    let pin = heap.pin_root(target);
    let fields = module.private.as_ref().unwrap();
    assert!(fields.write("Demo.A.Saved", target));
    assert!(service.snapshot(&|_| false).has_conditional_roots());
    assert!(!service.snapshot(&|_| true).has_conditional_roots());
    heap.set_context_reclaimer(service);
    heap.collect_full();
    assert_eq!(loader.context_registry.lock().context_state(id), Some(ContextState::Reclaimed));
    assert!(matches!(fields.read("Demo.A.Saved"), Some(crate::object::Value::Null)));
    heap.unpin_root(pin);
}

#[test]
fn private_type_owner_tracks_descriptor_until_reclaim() {
    let mut registry = ContextRegistry::new();
    let mut load = |label| {
        let context = registry.create_collectible(label);
        let module = mk_module(&["Demo.Entry"]);
        let assembly = registry.load_into(context, "dep", module).unwrap();
        (context, assembly, registry.assembly_types(assembly)[0].clone())
    };
    let (a, first, ta) = load("a");
    let (b, second, tb) = load("b");
    let module = Arc::downgrade(&registry.assembly_module(first).unwrap());
    assert!(registry.private_type_owner(&dummy_type_desc("Demo.Entry")).is_none());
    assert_eq!(registry.private_type_owner(&ta).unwrap().0, first);
    registry.unload(a);
    let snapshot = registry.liveness_snapshot();
    assert_eq!(registry.reclaim(snapshot.clone(), &retained_context(a)).0, 0);
    assert_eq!(registry.private_type_owner(&ta).unwrap().0, first);
    assert_eq!(registry.reclaim(snapshot, &HashMap::new()).0, 1);
    assert!(module.upgrade().is_none());
    assert!(registry.private_type_owner(&ta).is_none());
    assert_eq!(registry.private_type_owner(&tb).unwrap().0, second);
    registry.unload(b);
    assert_eq!(registry.reclaim(registry.liveness_snapshot(), &HashMap::new()).0, 1);
    assert!(registry.private_type_owner(&tb).is_none());
}

#[cfg(feature = "interp")]
#[test]
fn suspended_static_frame_alone_keeps_private_plans_until_return() {
    check_suspended_private_frame(false);
}

#[cfg(feature = "interp")]
#[test]
fn suspended_private_frame_resumes_after_cache_clear() {
    check_suspended_private_frame(true);
}

#[cfg(feature = "interp")]
fn check_suspended_private_frame(clear: bool) {
    use crate::object::Value;
    use crate::exec::outcome::ExecOutcome;
    use crate::tasks::async_cont::{ContinuationStep, resume_continuation_step};
    use crate::zpkg::ir::{Instruction, BuiltinInsn, Terminator};
    let mut host = mk_module(&[]);
    host.func_index.insert("Pause".into(), 0);
    host.functions.push(stub_function("Pause"));
    let ctx = crate::vm::VmContext::with_module(host);
    ctx.loader().install_lazy_loader(None, 0);
    let mut module = mk_module(&[]);
    let mut function = stub_function("Pause");
    function.ret_type = "int".into();
    function.blocks[0].instructions = vec![
        Instruction::ConstI64 { dst: 0, val: 42 },
        Instruction::Builtin(Box::new(BuiltinInsn { dst: 1, name: "__async_yield".into(), args: Box::new([]) })),
    ];
    function.blocks[0].terminator = Terminator::Ret { reg: Some(0) };
    function.prepare();
    module.func_index.insert("Pause".into(), 0);
    module.functions.push(function);
    let assembly = ctx.loader().load_reflection_fixture(module);
    let context = ctx.loader().assembly_context(assembly).unwrap();
    let module = ctx.loader().assembly_module(assembly).unwrap();
    let weak = Arc::downgrade(&module);
    let outcome = ctx.core().exec().engines.invoke_private(&ctx, assembly, &module, 0, &[]).unwrap();
    assert!(matches!(outcome, ExecOutcome::Suspended));
    drop(module);
    let (head, _) = ctx.exec().take_async_cont().unwrap();
    let root = ctx.heap().pin_root(Value::Object(head));
    if clear {
        let handle = ctx.heap().alloc_object(dummy_type_desc("Context"), vec![], NativeData::LoadContextHandle(context));
        crate::corelib::core::assemblyloadcontext::typed::drop_plans(&ctx, &handle).unwrap();
        assert_eq!(ctx.core().exec().engines.private_plan_count(), 0);
    }
    ctx.loader().unload_context(context);
    ctx.heap().collect_full();
    assert!(weak.upgrade().is_some());
    assert!(ctx.loader().context_diagnostics(context).contains("Continuation=1"));
    let result = resume_continuation_step(&ctx, ctx.module().unwrap(), head).unwrap();
    assert!(matches!(result, ContinuationStep::Completed(ExecOutcome::Returned(Some(Value::I64(42))))));
    assert_eq!(ctx.core().exec().engines.private_plan_count(), 1);
    ctx.heap().unpin_root(root);
    ctx.heap().collect_full();
    assert_eq!(ctx.core().exec().engines.private_plan_count(), 0);
    assert!(weak.upgrade().is_none());
}
