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
    let state = super::ThreadRuntimeState::new();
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
