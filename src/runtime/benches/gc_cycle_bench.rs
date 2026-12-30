//! GC cycle-collection benchmarks — add-mark-sweep-collector P4 (2026-05-21).
//!
//! Three workloads exercise distinct shapes of the cycle collector:
//!
//! 1. **cycle_heavy_100** — 100 disjoint 2-node cycles, no roots. Stresses
//!    "many small cycles to reclaim" — the case where trial-deletion's
//!    O(N²) tentative-count bookkeeping was the worst against mark-sweep.
//!
//! 2. **shallow_tree_1k** — single pinned root → 1111-node tree (10-wide,
//!    3-deep object graph), nothing to reclaim. Stresses pure mark-phase
//!    BFS throughput.
//!
//! 3. **large_array_10k** — 1 pinned array with 10k object elements, all
//!    survivors. Stresses single-large-payload mark + Vec iteration.
//!
//! `iter_batched_ref` keeps the heap and its roots alive across collection
//! and excludes both setup and teardown from the measured interval.
//!
//! Run via: `cargo bench --bench gc_cycle_bench`.

use std::hint::black_box;
use std::sync::Arc;

use criterion::{criterion_group, criterion_main, BatchSize, Criterion};

use z42::gc::{GcKind, GcMode, Heap};
use z42::{
    object::{NativeData, TypeDesc, Value},
    object::tokens::TypeId,
};

fn make_type_desc(name: &str) -> Arc<TypeDesc> {
    Arc::new(TypeDesc {
        name: name.to_string(),
        base_name: None,
        class_flags: 0,
        visibility: 0,
        fields: Vec::new(),
        field_index: z42_zpkg::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: z42_zpkg::NameIndex::new(),
        cold: None,
        id: TypeId::UNRESOLVED,
    })
}

fn link_type() -> Arc<TypeDesc> {
    use z42::object::{FieldAccess, ObjectLayout, TypeDescCold, TAG_OBJECT};
    let layout = Arc::new(ObjectLayout {
        size: 8,
        field_offsets: Box::new([0]),
        field_sizes:   Box::new([8]),
        field_kinds:   Box::new([2]), // StructLeafKind::GcRef
        ref_cells:     Box::new([0]),
        union_refs: Box::new([]),
        tparam_cells:  Box::new([]),
        field_access:  Box::new([FieldAccess::ref_word(0, TAG_OBJECT)]),
    });
    Arc::new(TypeDesc {
        name: "Cycle".to_string(),
        base_name: None,
        class_flags: 0,
        visibility: 0,
        fields: Vec::new(),
        field_index: z42_zpkg::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: z42_zpkg::NameIndex::new(),
        cold: Some({
            let mut cold = Box::new(TypeDescCold::default());
            cold.composed_object_layout = Some(layout);
            cold
        }),
        id: TypeId::UNRESOLVED,
    })
}

fn build_cycle_heavy(heap: &Heap, num_cycles: usize) {
    let td = link_type();
    for _ in 0..num_cycles {
        let a = heap.alloc_object(td.clone(), vec![Value::Null], NativeData::None);
        let b = heap.alloc_object(td.clone(), vec![Value::Null], NativeData::None);
        {
            let Value::Object(a_gc) = &a else { unreachable!() };
            let Value::Object(b_gc) = &b else { unreachable!() };
            a_gc.borrow().set_field_value(0, &b);
            b_gc.borrow().set_field_value(0, &a);
        }
        // a / b drop at scope end → cycle becomes unrooted.
    }
}

fn build_shallow_tree(heap: &Heap) -> Value {
    // 1 root → 10 children → each 10 grandchildren → each 10 great-grandchildren
    // Total = 1 + 10 + 100 + 1000 = 1111 nodes.
    // Arrays trace each child without requiring a synthetic object field layout.
    let mut level = build_leaves(heap, 1000);
    while level.len() > 1 {
        level = level.chunks_exact(10).map(|children| heap.alloc_array(children.to_vec())).collect();
    }
    level[0]
}

fn build_leaves(heap: &Heap, n: usize) -> Vec<Value> {
    let td = make_type_desc("Elem");
    (0..n).map(|_| heap.alloc_object(td.clone(), vec![], NativeData::None)).collect()
}

fn build_large_array(heap: &Heap, n: usize) -> Value {
    heap.alloc_array(build_leaves(heap, n))
}

fn bench_stw_root_mix(c: &mut Criterion) {
    const SLOTS: usize = 4096;
    let mut group = c.benchmark_group("gc_cycle/stw_root_mix");
    for refs in [0, SLOTS / 16, SLOTS] {
        let heap = Heap::new(z42::gc::GcConfig {
            mode: GcMode::StwMarkSweep,
            ..Default::default()
        });
        heap.pause();
        let leaves = build_leaves(&heap, SLOTS);
        // Anchor the same graph in all cases. Only the extra pins change kind.
        heap.pin_root(heap.alloc_array(leaves.clone()));
        for (i, leaf) in leaves.into_iter().enumerate() {
            let is_ref = refs != 0 && i % (SLOTS / refs) == 0;
            heap.pin_root(if is_ref { leaf } else { Value::I64(i as i64) });
        }
        heap.resume();
        assert_eq!(heap.force_collect().freed_bytes, 0);
        group.bench_function(format!("refs_{refs}_of_{SLOTS}"), |b| {
            b.iter(|| black_box(heap.force_collect()));
        });
        assert_eq!(heap.force_collect().freed_bytes, 0);
    }
    group.finish();
}

fn bench_stw_softref_targets(c: &mut Criterion) {
    // Many independent targets exercise the initial grey queue, whereas a
    // single revived root with many descendants stresses subsequent layers.
    let heap = Heap::new(z42::gc::GcConfig {
        mode: GcMode::StwMarkSweep,
        ..Default::default()
    });
    heap.pause();
    let handles: Vec<_> = (0..4096)
        .map(|_| heap.register_soft_ref(&heap.alloc_array(vec![Value::Null])))
        .collect();
    heap.resume();
    assert!(handles.iter().all(|&id| id != 0));
    c.bench_function("gc_cycle/stw_softref_targets_4096", |b| {
        b.iter(|| black_box(heap.force_collect()));
    });
    assert!(handles.iter().all(|&id| matches!(heap.soft_ref_get(id), Value::Array(_))));
}

fn bench_stw_softref_frontiers(c: &mut Criterion) {
    for (name, width, depth) in [("chain_4096", 1, 4096), ("wide_256x16", 256, 16)] {
        let heap = Heap::new(z42::gc::GcConfig {
            mode: GcMode::StwMarkSweep,
            ..Default::default()
        });
        heap.pause();
        let mut heads = vec![Value::Null; width];
        for _ in 0..depth {
            for head in &mut heads {
                *head = heap.alloc_array(vec![*head]);
            }
        }
        let root = heap.alloc_array(heads);
        let soft = heap.register_soft_ref(&root);
        heap.resume();
        assert_ne!(soft, 0);

        c.bench_function(&format!("gc_cycle/stw_softref_{name}"), |b| {
            b.iter(|| black_box(heap.force_collect()));
        });
        assert!(matches!(heap.soft_ref_get(soft), Value::Array(_)));
    }
}

fn bench_cycle_heavy_100(c: &mut Criterion) {
    c.bench_function("gc_cycle/cycle_heavy_100", |b| {
        b.iter_batched_ref(
            || {
                let heap = Heap::new(z42::config::runtime_config().gc_config());
                heap.pause(); // disable auto-collect during setup
                build_cycle_heavy(&heap, 100);
                heap.resume();
                heap
            },
            |heap| {
                let stats = heap.force_collect();
                black_box(stats);
            },
            BatchSize::PerIteration,
        );
    });
}

fn bench_shallow_tree_1k(c: &mut Criterion) {
    c.bench_function("gc_cycle/shallow_tree_1k", |b| {
        b.iter_batched_ref(
            || {
                let heap = Heap::new(z42::config::runtime_config().gc_config());
                heap.pause();
                let root = build_shallow_tree(&heap);
                heap.pin_root(root);
                heap.resume();
                heap
            },
            |heap| {
                let stats = heap.force_collect();
                assert_eq!(stats.freed_bytes, 0, "the entire graph must remain reachable");
                black_box(stats);
            },
            BatchSize::PerIteration,
        );
    });
}

fn bench_large_array_10k(c: &mut Criterion) {
    c.bench_function("gc_cycle/large_array_10k", |b| {
        b.iter_batched_ref(
            || {
                let heap = Heap::new(z42::config::runtime_config().gc_config());
                heap.pause();
                let arr = build_large_array(&heap, 10_000);
                heap.pin_root(arr);
                heap.resume();
                heap
            },
            |heap| {
                let stats = heap.force_collect();
                assert_eq!(stats.freed_bytes, 0, "the entire graph must remain reachable");
                black_box(stats);
            },
            BatchSize::PerIteration,
        );
    });
}

// ── add-custom-allocator P3 (2026-05-22): alloc + sweep throughput ──────────
//
// Measure the constant-factor improvements the region allocator delivers
// on the alloc hot path + sweep traversal. Pre-spec baseline is captured
// via `git worktree` at the commit before P0 (30509787 spec-only); same
// bench file is copied there and run for comparison.

fn bench_alloc_throughput_10k_objects(c: &mut Criterion) {
    c.bench_function("gc_alloc/object_throughput_10k", |b| {
        b.iter_batched_ref(
            || Heap::new(z42::config::runtime_config().gc_config()),
            |heap| {
                heap.pause();  // disable auto-collect during the loop
                for _ in 0..10_000 {
                    let _ = black_box(heap.alloc_object(
                        make_type_desc("AllocBench"),
                        vec![],
                        NativeData::None,
                    ));
                }
                heap.resume();
                black_box(heap);
            },
            BatchSize::PerIteration,
        );
    });
}

fn bench_alloc_throughput_10k_arrays(c: &mut Criterion) {
    c.bench_function("gc_alloc/array_throughput_10k", |b| {
        b.iter_batched_ref(
            || Heap::new(z42::config::runtime_config().gc_config()),
            |heap| {
                heap.pause();
                for _ in 0..10_000 {
                    let _ = black_box(heap.alloc_array(vec![Value::I64(0); 4]));
                }
                heap.resume();
                black_box(heap);
            },
            BatchSize::PerIteration,
        );
    });
}

fn bench_sweep_10k_survivors(c: &mut Criterion) {
    // 10k pinned objects → sweep visits every entry, all survive → mostly
    // measures the per-entry "is_marked → clear_mark" loop cost.
    c.bench_function("gc_sweep/10k_survivors", |b| {
        b.iter_batched_ref(
            || {
                let heap = Heap::new(z42::config::runtime_config().gc_config());
                heap.pause();
                for _ in 0..10_000 {
                    let v = heap.alloc_object(
                        make_type_desc("Survivor"),
                        vec![],
                        NativeData::None,
                    );
                    heap.pin_root(v);
                }
                heap.resume();
                heap
            },
            |heap| {
                let stats = heap.force_collect();
                black_box(stats);
            },
            BatchSize::PerIteration,
        );
    });
}

fn bench_sweep_10k_garbage(c: &mut Criterion) {
    // 10k unpinned objects → sweep tombstones every entry → measures the
    // unmarked-tombstone path (finalize_now-style overhead × 10k).
    c.bench_function("gc_sweep/10k_garbage", |b| {
        b.iter_batched_ref(
            || {
                let heap = Heap::new(z42::config::runtime_config().gc_config());
                heap.pause();
                for _ in 0..10_000 {
                    let _ = heap.alloc_object(
                        make_type_desc("Garbage"),
                        vec![],
                        NativeData::None,
                    );
                }
                heap.resume();
                heap
            },
            |heap| {
                let stats = heap.force_collect();
                black_box(stats);
            },
            BatchSize::PerIteration,
        );
    });
}

// Use the same setup and explicit one-shot collection for both modes.
// A VM-driven request may escalate to a major, which would mix pause kinds.
fn prepare_churn(mode: GcMode, pinned: usize, linked: bool) -> Heap {
    let mut config = z42::config::runtime_config().gc_config();
    config.mode = mode;
    let age = config.promotion_age();
    let heap = Heap::new(config);
    heap.pause();
    let link = linked.then(link_type);
    let mut previous = Value::Null;
    for _ in 0..pinned {
        let v = if let Some(td) = &link {
            let owner = heap.alloc_object(td.clone(), vec![Value::Null], NativeData::None);
            let Value::Object(obj) = owner else { unreachable!() };
            obj.borrow().set_field_value(0, &previous);
            previous = owner;
            owner
        } else {
            heap.alloc_object(make_type_desc("OldPinned"), vec![], NativeData::None)
        };
        heap.pin_root(v);
    }
    heap.resume();
    if pinned > 0 {
        // Use the configured promotion line even when it differs from the default.
        for _ in 0..age {
            heap.force_collect();
        }
    }
    heap.pause();
    for _ in 0..1000 {
        let _ = heap.alloc_object(make_type_desc("Y"), vec![], NativeData::None);
    }
    heap.resume();
    heap
}

fn bench_minor_pauses(c: &mut Criterion) {
    for (name, mode, pinned, linked, expected) in [
        ("pure_young_churn_1k", GcMode::GenerationalMarkSweep, 0, false, GcKind::Minor),
        ("1k_young_with_10k_pinned_old", GcMode::GenerationalMarkSweep, 10_000, false, GcKind::Minor),
        ("1k_young_with_10k_pinned_links", GcMode::GenerationalMarkSweep, 10_000, true, GcKind::Minor),
        ("baseline_full_collect_10k_old_1k_young", GcMode::StwMarkSweep, 10_000, false, GcKind::Major),
    ] {
        c.bench_function(&format!("gc_minor/{name}"), |b| {
            b.iter_batched_ref(
                || prepare_churn(mode, pinned, linked),
                |heap| {
                    let stats = heap.force_collect();
                    assert_eq!(stats.kind, Some(expected));
                    assert!(stats.freed_bytes > 0, "young garbage must reach the measured pause");
                    black_box(stats);
                },
                BatchSize::PerIteration,
            );
        });
    }
}

criterion_group!(
    benches,
    bench_cycle_heavy_100,
    bench_stw_root_mix,
    bench_stw_softref_targets,
    bench_stw_softref_frontiers,
    bench_shallow_tree_1k,
    bench_large_array_10k,
    bench_alloc_throughput_10k_objects,
    bench_alloc_throughput_10k_arrays,
    bench_sweep_10k_survivors,
    bench_sweep_10k_garbage,
    bench_minor_pauses,
);
criterion_main!(benches);
