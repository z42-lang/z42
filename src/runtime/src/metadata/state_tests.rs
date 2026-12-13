use super::TypeQueries;

#[test]
fn generic_verdict_uses_all_ids_and_invalidates_negative_answers() {
    let state = TypeQueries::new();
    for i in 0..1024 {
        assert_eq!(state.cached_inst_isa(3, i, 7, || i % 3 == 0), i % 3 == 0);
    }
    for i in 0..1024 {
        assert_eq!(state.cached_inst_isa(3, i, 7, || panic!("lost memo")), i % 3 == 0);
    }
    assert!(state.cached_inst_isa(4, 1, 7, || true));
    assert!(state.cached_inst_isa(3, 1, 8, || true));
    state.invalidate_all();
    assert!(state.cached_inst_isa(3, 1, 7, || true));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_generic_isa() {
    for mask in [0, 15, 1023] {
        let state = TypeQueries::new();
        let start = std::time::Instant::now();
        for i in 0..2_000_000 {
            let args = std::hint::black_box(i & mask);
            std::hint::black_box(state.cached_inst_isa(3, args, 7, || args % 3 == 0));
        }
        println!("generic {} {:?} entries={}", mask + 1, start.elapsed(), state.inst_isa_memo_len());
    }
}

#[test]
fn generic_front_separates_contexts_and_reentrant_reload() {
    let a = TypeQueries::new();
    let b = TypeQueries::new();
    assert!(a.cached_inst_isa(1, 2, 3, || true));
    assert!(!b.cached_inst_isa(1, 2, 3, || false));
    assert!(a.cached_inst_isa(1, 2, 3, || panic!()));
    a.cached_inst_isa(4, 5, 6, || {
        a.invalidate_all();
        true
    });
    assert!(!a.cached_inst_isa(4, 5, 6, || false));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_generic_stride() {
    for stride in [32, 64, 128] {
        let state = TypeQueries::new();
        let start = std::time::Instant::now();
        for i in 0..2_000_000 {
            let args = std::hint::black_box((i & 15) * stride);
            std::hint::black_box(state.cached_inst_isa(3, args, 7, || args % 3 == 0));
        }
        println!("generic stride {stride} {:?}", start.elapsed());
    }
}
