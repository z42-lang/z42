use super::TypeQueries;

#[test]
fn generic_verdict_uses_all_ids_and_invalidates_negative_answers() {
    let state = TypeQueries::new();
    for i in 0..1024 {
        assert_eq!(state.cached_inst_isa(3, i, 7, || Some(i % 3 == 0)), i % 3 == 0);
    }
    for i in 0..1024 {
        assert_eq!(state.cached_inst_isa(3, i, 7, || panic!("lost memo")), i % 3 == 0);
    }
    assert!(state.cached_inst_isa(4, 1, 7, || Some(true)));
    assert!(state.cached_inst_isa(3, 1, 8, || Some(true)));
    state.invalidate_all();
    assert!(state.cached_inst_isa(3, 1, 7, || Some(true)));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_generic_isa() {
    for mask in [0, 15, 1023] {
        let state = TypeQueries::new();
        let start = std::time::Instant::now();
        for i in 0..2_000_000 {
            let args = std::hint::black_box(i & mask);
            std::hint::black_box(state.cached_inst_isa(3, args, 7, || Some(args % 3 == 0)));
        }
        println!("generic {} {:?} entries={}", mask + 1, start.elapsed(), state.inst_isa_memo_len());
    }
}

#[test]
fn generic_front_separates_contexts_and_reentrant_reload() {
    let a = TypeQueries::new();
    let b = TypeQueries::new();
    assert!(a.cached_inst_isa(1, 2, 3, || Some(true)));
    assert!(!b.cached_inst_isa(1, 2, 3, || Some(false)));
    assert!(a.cached_inst_isa(1, 2, 3, || panic!()));
    a.cached_inst_isa(4, 5, 6, || {
        a.invalidate_all();
        Some(true)
    });
    assert!(!a.cached_inst_isa(4, 5, 6, || Some(false)));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_generic_stride() {
    for stride in [32, 64, 128] {
        let state = TypeQueries::new();
        let start = std::time::Instant::now();
        for i in 0..2_000_000 {
            let args = std::hint::black_box((i & 15) * stride);
            std::hint::black_box(state.cached_inst_isa(3, args, 7, || Some(args % 3 == 0)));
        }
        println!("generic stride {stride} {:?}", start.elapsed());
    }
}

#[test]
fn cache_usage_samples_independently_and_releases_capacity_on_reload() {
    let state = super::ThreadMetadataState::new();
    let queries = state.queries();
    for id in 0..4096 {
        queries.cached_inst_isa(1, id, 7, || Some(false));
    }
    queries.cached_type_param_elem(3, 4, None, 5, || (None, None));
    let guard = state.type_lookup_cache.lock();
    let usage = state.query_cache_usage();
    assert_eq!(usage.type_lookup, None);
    assert_eq!(usage.fn_lookup, Some((0, 0)));
    assert_eq!(usage.type_param_elem.unwrap().0, 1);
    let (entries, capacity) = usage.inst_isa.unwrap();
    assert_eq!(entries, 4096);
    assert!(capacity >= entries);
    drop(guard);
    let guard = queries.elem_mode_memo.lock();
    let busy = state.query_cache_usage();
    assert_eq!(busy.elem_mode, None);
    assert_eq!(busy.inst_isa, usage.inst_isa);
    drop(guard);
    state.invalidate_all();
    let cleared = state.query_cache_usage();
    assert_eq!(cleared.type_lookup, Some((0, 0)));
    assert_eq!(cleared.inst_isa, Some((0, 0)));
    assert_eq!(cleared.type_param_elem, Some((0, 0)));
}

#[test]
fn namespace_reload_during_resolution_cannot_republish_old_answers() {
    let state = TypeQueries::new();
    state.cached_subclass(1, 7, || {
        state.invalidate_all();
        Some(false)
    });
    assert_eq!(state.isa_get(1, 7), None);
    assert!(state.subclass_memo_is_empty());
    state.cached_array_elem(1, 2, 3, || {
        state.invalidate_all();
        crate::object::ElemType::intern("int")
    });
    assert_eq!(state.array_elem_memo_len(), 0);
    state.cached_type_param_elem(1, 2, None, 3, || {
        state.invalidate_all();
        (None, None)
    });
    assert_eq!(state.type_param_elem_memo_len(), 0);
}

/// Each worker has its own receiver range and shares the same VM query tables.
/// Count actual computations, including the misses that return a negative answer.
fn query_wave(state: &super::ThreadMetadataState, start: u32, count: u32, workers: u32) -> [usize; 4] {
    let q = state.queries();
    let elem = crate::object::ElemType::intern("int");
    std::thread::scope(|scope| {
        let jobs = (0..workers).map(|worker| scope.spawn(move || {
            let mut misses = [0; 4];
            for id in (start + worker..start + count).step_by(workers as usize) {
                let verdict = id % 3 == 0;
                let class = q.isa_get(id, 7).or_else(|| q.cached_subclass(id, 7, || {
                    misses[0] += 1;
                    Some(verdict)
                }));
                assert_eq!(class, Some(verdict));
                assert_eq!(q.cached_inst_isa(3, id, 7, || {
                    misses[1] += 1;
                    Some(verdict)
                }), verdict);
                assert_eq!(q.cached_array_elem(1, 3, id, || {
                    misses[2] += 1;
                    elem
                }), elem);
                let (_, bound) = q.cached_type_param_elem(3, id, Some("Lib.Vector"), 0, || {
                    misses[3] += 1;
                    (None, verdict.then_some(elem))
                });
                assert_eq!(bound, verdict.then_some(elem));
            }
            misses
        })).collect::<Vec<_>>();
        let mut total = [0; 4];
        for job in jobs {
            for (sum, n) in total.iter_mut().zip(job.join().unwrap()) { *sum += n; }
        }
        total
    })
}

fn query_sizes(state: &super::ThreadMetadataState) -> [(usize, usize); 4] {
    let u = state.query_cache_usage();
    [u.subclass, u.inst_isa, u.array_elem, u.type_param_elem].map(Option::unwrap)
}

#[test]
#[ignore = "high-cardinality VM query retention probe; run with --ignored --nocapture"]
fn query_residency_across_bursts_and_reload() {
    let state = super::ThreadMetadataState::new();
    for epoch in 0..3 {
        for wave in 0..4 {
            let start = 1 + wave * 65_536;
            let cold = query_wave(&state, start, 65_536, 4);
            assert_eq!(cold, [65_536; 4]);
            // The highest ids are not necessarily the last published: one
            // worker can finish well before its peers. Measure the cost of
            // revisiting them separately from a steady working set.
            let revisit = query_wave(&state, start + 64_512, 1024, 4);
            let warm = query_wave(&state, start + 64_512, 1024, 4);
            assert_eq!(query_wave(&state, start + 64_512, 1024, 4), [0; 4]);
            let rss = std::fs::read_to_string("/proc/self/status").ok()
                .and_then(|s| s.lines().find(|line| line.starts_with("VmRSS:")).map(str::to_owned));
            println!("epoch={epoch} wave={wave} sizes={:?} revisit={revisit:?} warm={warm:?} rss={rss:?}", query_sizes(&state));
        }
        state.invalidate_all();
        assert_eq!(query_sizes(&state), [(0, 0); 4]);
    }
}

#[test]
fn query_bursts_keep_recent_answers_without_retaining_every_receiver() {
    let state = super::ThreadMetadataState::new();
    query_wave(&state, 1, 32_769, 1);
    for (entries, _) in query_sizes(&state) {
        assert!(entries <= 16_384, "retained {entries} results");
    }
    // The recent window straddles the last rotation. No resolution is needed.
    assert_eq!(query_wave(&state, 31_746, 1024, 1), [0; 4]);
    // A discarded answer can be recomputed. The fixed subclass front is independent.
    assert_eq!(query_wave(&state, 1, 1024, 1)[1..], [1024; 3]);
    state.invalidate_all();
    assert_eq!(query_sizes(&state), [(0, 0); 4]);
    assert_eq!(query_wave(&state, 31_746, 1024, 1), [1024; 4]);
}

#[test]
fn concurrent_last_slot_publications_keep_both_query_windows() {
    let state = super::ThreadMetadataState::new();
    assert_eq!(query_wave(&state, 1, 16_383, 1), [16_383; 4]);
    let q = state.queries();
    let elem = crate::object::ElemType::intern("int");
    let barrier = std::sync::Barrier::new(4);
    // All four threads miss before any can publish the last entry. The other
    // three answers must not evict the first window or count as new entries.
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let id = 16_384;
                assert_eq!(q.cached_subclass(id, 7, || {
                    barrier.wait();
                    Some(false)
                }), Some(false));
                assert!(!q.cached_inst_isa(3, id, 7, || {
                    barrier.wait();
                    Some(false)
                }));
                assert_eq!(q.cached_array_elem(1, 3, id, || {
                    barrier.wait();
                    elem
                }), elem);
                assert_eq!(q.cached_type_param_elem(3, id, Some("Lib.Vector"), 0, || {
                    barrier.wait();
                    (None, None)
                }), (None, None));
            });
        }
    });
    assert_eq!(query_sizes(&state).map(|(len, _)| len), [16_384; 4]);
    assert_eq!(query_wave(&state, 1, 16_384, 4), [0; 4]);
}

#[test]
fn late_publications_cannot_overwrite_a_reloaded_working_set() {
    let state = super::ThreadMetadataState::new();
    let q = state.queries();
    let ready = std::sync::Barrier::new(5);
    let resume = std::sync::Barrier::new(5);
    let pause = || {
        ready.wait();
        resume.wait();
    };
    let old = crate::object::ElemType::intern("string");
    let new = crate::object::ElemType::intern("int");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            q.cached_subclass(3, 7, || { pause(); Some(false) });
            assert_eq!(q.isa_get(3, 7), Some(true));
        });
        scope.spawn(|| {
            q.cached_inst_isa(3, 3, 7, || { pause(); Some(false) });
            assert!(q.cached_inst_isa(3, 3, 7, || panic!("lost new generation")));
        });
        scope.spawn(|| {
            q.cached_array_elem(1, 3, 3, || { pause(); old });
            assert_eq!(q.cached_array_elem(1, 3, 3, || panic!("lost new element")), new);
        });
        scope.spawn(|| {
            q.cached_type_param_elem(3, 3, Some("Lib.Vector"), 0, || { pause(); (None, Some(old)) });
            let (_, elem) = q.cached_type_param_elem(3, 3, Some("Lib.Vector"), 0, || panic!("lost new owner"));
            assert_eq!(elem, Some(new));
        });
        ready.wait();
        state.invalidate_all();
        let misses = query_wave(&state, 3, 1, 1);
        resume.wait();
        assert_eq!(misses, [1; 4]);
    });
    assert_eq!(query_sizes(&state).map(|(len, _)| len), [1; 4]);
}

#[test]
fn retired_element_layout_is_released_without_displacing_the_new_binding() {
    use super::CachedElemMode::Struct;
    use crate::object::{ElemType, StructTypeLayout};
    use std::sync::Arc;

    let layout = |size| Arc::new(StructTypeLayout {
        size,
        fields: Box::new([]),
        ref_offsets: Box::new([]),
        ref_kinds: Box::new([]),
        union_layout: None,
        embedded_unions: Box::new([]),
        float_field_ranges: Default::default(),
    });
    let state = super::ThreadMetadataState::new();
    let q = state.queries();
    let raw = ElemType::intern("Test.ElemModeCache.Struct").as_raw() as usize;
    let old = layout(8);
    let retired_layout = Arc::downgrade(&old);
    drop(q.cached_elem_mode(raw, || Some(Struct(old))));
    assert_eq!(q.elem_kind_get(raw), None);

    // The loader detaches old queries under its namespace lock, then releases
    // them after unlocking. The new generation can already use the same key.
    let retired = state.invalidate_all();
    assert_eq!(state.query_cache_usage().elem_mode, Some((0, 0)));
    let new = layout(16);
    drop(q.cached_elem_mode(raw, || Some(Struct(Arc::clone(&new)))));
    assert!(retired_layout.upgrade().is_some());
    drop(retired);
    assert!(retired_layout.upgrade().is_none());

    let hit = q.cached_elem_mode(raw, || panic!("lost new layout"));
    assert!(matches!(hit, Some(Struct(current)) if Arc::ptr_eq(&current, &new)));
    assert_eq!(q.elem_kind_get(raw), None);
    assert_eq!(state.query_cache_usage().elem_mode.unwrap().0, 1);
}

#[test]
fn late_element_mode_cannot_replace_the_reloaded_front_or_memo() {
    use super::CachedElemMode::Kind;
    use crate::object::{ElemKind, ElemType};

    let state = super::ThreadMetadataState::new();
    let q = state.queries();
    let raw = ElemType::intern("Test.ElemModeCache.Reload").as_raw() as usize;
    let old = q.cached_elem_mode(raw, || {
        // Finish the other thread's reload and publication before this lookup returns.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                state.invalidate_all();
                q.cached_elem_mode(raw, || Some(Kind(ElemKind::Mixed)));
            });
        });
        Some(Kind(ElemKind::Ref))
    });
    assert!(matches!(old, Some(Kind(ElemKind::Ref))));
    assert_eq!(q.elem_kind_get(raw), Some(ElemKind::Mixed));
    let hit = q.cached_elem_mode(raw, || panic!("lost reloaded element mode"));
    assert!(matches!(hit, Some(Kind(ElemKind::Mixed))));
    let (entries, capacity) = state.query_cache_usage().elem_mode.unwrap();
    assert_eq!(entries, 1);
    assert!(capacity >= entries);
    state.invalidate_all();
    assert_eq!(state.query_cache_usage().elem_mode, Some((0, 0)));
    assert_eq!(q.elem_kind_get(raw), None);
}

#[test]
fn elem_mode_cache_hits_skips_missing_and_invalidates_on_reload() {
    use super::CachedElemMode;
    use crate::object::{ElemKind, ElemType};

    let state = TypeQueries::new();
    let cls = ElemType::intern("Test.ElemModeCache.Class");
    let enm = ElemType::intern("Test.ElemModeCache.Enum");
    let missing = ElemType::intern("Test.ElemModeCache.Unloaded");
    let raw_cls = cls.as_raw() as usize;
    let raw_enm = enm.as_raw() as usize;
    let raw_missing = missing.as_raw() as usize;

    assert_eq!(state.elem_kind_get(raw_cls), None);
    assert!(state.cached_elem_mode(raw_missing, || None).is_none());
    assert_eq!(state.elem_kind_get(raw_missing), None);
    assert_eq!(state.elem_mode_memo_len(), 0);

    let got_cls = state.cached_elem_mode(raw_cls, || Some(CachedElemMode::Kind(ElemKind::Ref)));
    assert!(matches!(got_cls, Some(CachedElemMode::Kind(ElemKind::Ref))));
    assert_eq!(state.elem_kind_get(raw_cls), Some(ElemKind::Ref));

    let got_enm = state.cached_elem_mode(raw_enm, || Some(CachedElemMode::Kind(ElemKind::Mixed)));
    assert!(matches!(got_enm, Some(CachedElemMode::Kind(ElemKind::Mixed))));
    assert_eq!(state.elem_kind_get(raw_enm), Some(ElemKind::Mixed));
    assert_eq!(state.elem_mode_memo_len(), 2);

    // Second lookup must hit memo without recomputing.
    let hit = state.cached_elem_mode(raw_cls, || panic!("expected elem_mode memo hit"));
    assert!(matches!(hit, Some(CachedElemMode::Kind(ElemKind::Ref))));

    // Reentrant reload during compute must not publish stale result.
    state.invalidate_all();
    assert_eq!(state.elem_kind_get(raw_cls), None);
    assert_eq!(state.elem_kind_get(raw_enm), None);
    assert_eq!(state.elem_mode_memo_len(), 0);

    let _ = state.cached_elem_mode(raw_cls, || {
        state.invalidate_all();
        Some(CachedElemMode::Kind(ElemKind::Ref))
    });
    assert_eq!(state.elem_kind_get(raw_cls), None);
    assert_eq!(state.elem_mode_memo_len(), 0);
}

#[test]
fn alloc_ir_id_is_dense_per_vm_metadata_state() {
    static EMPTY: super::super::builtin_catalog::BuiltinCatalog =
        super::super::builtin_catalog::BuiltinCatalog::new(&[]);
    let vm_a = super::MetadataState::new(None, &EMPTY);
    let vm_b = super::MetadataState::new(None, &EMPTY);
    assert_eq!(vm_a.alloc_ir_id(), 1);
    assert_eq!(vm_a.alloc_ir_id(), 2);
    // A fresh VM starts its dense ir_id sequence independently from 1.
    assert_eq!(vm_b.alloc_ir_id(), 1);
    assert_eq!(vm_b.alloc_ir_id(), 2);
}

#[test]
fn target_key_memo_caches_by_registry_and_upgrades_provisional_on_epoch_bump() {
    let state = TypeQueries::new();
    // Registered entry stays valid even when reg_epoch advances.
    let k1 = state.cached_target_key(0x1000, "Demo.Box<int>", 1, || (42, true));
    assert_eq!(k1, 42);
    let k1_hit = state.cached_target_key(0x1000, "Demo.Box<int>", 2, || {
        panic!("expected registered target_key memo hit across epoch bump")
    });
    assert_eq!(k1_hit, 42);

    // Provisional name_key hits at the same reg_epoch, then upgrades once reg_epoch advances.
    assert_eq!(state.cached_target_key(0x1000, "Late.Other", 2, || (86, false)), 86);
    assert_eq!(
        state.cached_target_key(0x1000, "Late.Other", 2, || panic!("expected provisional hit")),
        86
    );
    assert_eq!(state.cached_target_key(0x1000, "Late.Other", 3, || (87, true)), 87);

    // Different registry pointer or target name resolves independently.
    assert_eq!(state.cached_target_key(0x2000, "Demo.Box<int>", 3, || (77, true)), 77);
    assert_eq!(state.cached_target_key(0x1000, "Demo.Box<string>", 3, || (88, true)), 88);

    state.invalidate_all();
    assert_eq!(state.cached_target_key(0x1000, "Demo.Box<int>", 3, || (99, true)), 99);
}

#[test]
fn front_caches_hit_without_locking_backing_memos_and_isolate_contexts() {
    use super::CachedElemMode;
    use crate::object::{ElemKind, ElemType};

    let a = TypeQueries::new();
    let b = TypeQueries::new();
    let elem_int = ElemType::intern("int");
    let elem_str = ElemType::intern("string");
    let raw_cls = ElemType::intern("Test.FrontCache.Class").as_raw() as usize;

    // Warm `a`'s front caches.
    assert_eq!(a.cached_array_elem(raw_cls, 7, 11, || elem_int), elem_int);
    assert_eq!(
        a.cached_type_param_elem(7, 11, None, 0, || (None, Some(elem_int))),
        (None, Some(elem_int))
    );
    assert_eq!(a.cached_target_key(0x3000, "Demo.Pair<int>", 1, || (55, true)), 55);
    assert!(matches!(
        a.cached_elem_mode(raw_cls, || Some(CachedElemMode::Kind(ElemKind::Ref))),
        Some(CachedElemMode::Kind(ElemKind::Ref))
    ));

    // Hold every backing non-reentrant parking_lot::Mutex on the current thread:
    // any lock attempt would deadlock, proving warm hits are strictly lock-free.
    let _array_guard = a.array_elem_memo.lock();
    let _param_guard = a.type_param_elem_memo.lock();
    let _target_guard = a.target_key_memo.lock();
    let _mode_guard = a.elem_mode_memo.lock();
    assert_eq!(a.cached_array_elem(raw_cls, 7, 11, || panic!("missed array front")), elem_int);
    assert_eq!(
        a.cached_type_param_elem(7, 11, None, 0, || panic!("missed param front")),
        (None, Some(elem_int))
    );
    assert_eq!(
        a.cached_target_key(0x3000, "Demo.Pair<int>", 2, || panic!("missed target front")),
        55
    );
    assert!(matches!(
        a.cached_elem_mode(raw_cls, || panic!("missed elem_mode front")),
        Some(CachedElemMode::Kind(ElemKind::Ref))
    ));
    drop((_array_guard, _param_guard, _target_guard, _mode_guard));

    // Another TypeQueries instance on the same thread has a distinct generation and never collides.
    assert_eq!(b.cached_array_elem(raw_cls, 7, 11, || elem_str), elem_str);
    assert_eq!(
        b.cached_type_param_elem(7, 11, None, 0, || (None, Some(elem_str))),
        (None, Some(elem_str))
    );
    assert_eq!(b.cached_target_key(0x3000, "Demo.Pair<int>", 2, || (66, true)), 66);
}

#[test]
fn reload_does_not_carry_old_answers_into_new_thread_fronts() {
    use crate::object::ElemType;
    let q = TypeQueries::new();
    let old = ElemType::intern("int");
    let new = ElemType::intern("string");
    q.cached_array_elem(1, 7, 11, || old);
    q.cached_type_param_elem(7, 11, None, 0, || (None, Some(old)));
    q.cached_target_key(0x3000, "Demo.Pair<int>", 1, || (55, true));

    // Pause reload at the subclass table while this thread observes the new generation.
    std::thread::scope(|scope| {
        let pause = q.subclass_memo.lock();
        let before = q.instances.generation();
        scope.spawn(|| { q.invalidate_all(); });
        let start = std::time::Instant::now();
        while q.instances.generation() == before {
            assert!(start.elapsed().as_secs() < 5, "reload did not reach the generation switch");
            std::thread::yield_now();
        }
        q.cached_array_elem(1, 7, 11, || new);
        q.cached_type_param_elem(7, 11, None, 0, || (None, Some(new)));
        q.cached_target_key(0x3000, "Demo.Pair<int>", 1, || (66, true));
        drop(pause);
    });
    assert_eq!(q.cached_array_elem(1, 7, 11, || new), new);
    assert_eq!(q.cached_type_param_elem(7, 11, None, 0, || (None, Some(new))), (None, Some(new)));
    assert_eq!(q.cached_target_key(0x3000, "Demo.Pair<int>", 1, || (66, true)), 66);
}
