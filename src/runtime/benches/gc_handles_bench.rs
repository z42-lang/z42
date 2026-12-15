//! Strong-root enumeration and collection with a high-water handle table.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use z42::{gc::{GcHandleKind, Heap}, object::Value};

const SLOTS: usize = 65_536;

fn heap_with_handles(strong_every: usize) -> Heap {
    let heap = Heap::default();
    let target = heap.alloc_array(vec![Value::I64(42)]);
    let mut released = Vec::new();
    for index in 0..SLOTS {
        let kind = if index % strong_every == 0 {
            GcHandleKind::Strong
        } else {
            GcHandleKind::Weak
        };
        let slot = heap.handle_alloc(&target, kind);
        assert_ne!(slot, 0);
        if matches!(kind, GcHandleKind::Weak) && index % 2 == 1 {
            released.push(slot);
        }
    }
    for slot in released {
        heap.handle_free(slot);
    }
    heap
}

fn bench_handles(c: &mut Criterion) {
    for (case, strong_every, roots) in [("sparse_64_of_64k", 1024, 64), ("dense_64k", 1, SLOTS)] {
        let heap = heap_with_handles(strong_every);
        let mut root_count = 0;
        heap.for_each_root(&mut |_| root_count += 1);
        assert_eq!(root_count, roots);
        c.bench_function(&format!("gc_handles/walk_{case}"), |b| {
            b.iter(|| heap.for_each_root(&mut |root| { black_box(root); }));
        });
        c.bench_function(&format!("gc_handles/collect_{case}"), |b| {
            b.iter(|| heap.force_collect());
        });
    }

    // The dense case above aliases one target. Keep distinct live arrays as
    // a control for any extra work on the collector's snapshot path.
    let distinct = Heap::default();
    for _ in 0..SLOTS {
        let array = distinct.alloc_array(Vec::new());
        assert_ne!(distinct.handle_alloc(&array, GcHandleKind::Strong), 0);
    }
    c.bench_function("gc_handles/collect_distinct_64k", |b| {
        b.iter(|| distinct.force_collect());
    });
    drop(distinct);

    let drained = heap_with_handles(1);
    for slot in 1..SLOTS { drained.handle_free(slot as u64); }
    let mut remaining = 0;
    drained.for_each_root(&mut |_| remaining += 1);
    assert_eq!(remaining, 1);
    c.bench_function("gc_handles/walk_last_slot_64k", |b| {
        b.iter(|| drained.for_each_root(&mut |root| { black_box(root); }));
    });
    let value = Value::I64(42);
    c.bench_function("gc_handles/reuse_high_word", |b| {
        b.iter(|| {
            let slot = drained.handle_alloc(black_box(&value), GcHandleKind::Strong);
            drained.handle_free(black_box(slot));
        });
    });

    let heap = Heap::default();
    let target = heap.alloc_array(vec![Value::I64(42)]);
    for (case, kind) in [("weak", GcHandleKind::Weak), ("strong", GcHandleKind::Strong)] {
        c.bench_function(&format!("gc_handles/alloc_free_{case}"), |b| {
            b.iter(|| {
                let slot = heap.handle_alloc(black_box(&target), kind);
                heap.handle_free(black_box(slot));
            });
        });
    }
}

criterion_group!(benches, bench_handles);
criterion_main!(benches);
