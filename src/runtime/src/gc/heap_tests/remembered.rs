//! Per-thread probe for synchronous collections. Retain counts only, never block handles.
use super::*;
use crate::gc::{GcMode, PROMOTION_THRESHOLD};
use crate::pal::time::monotonic_ns;
use std::cell::RefCell;

#[derive(Default)]
struct Report {
    hash_only: bool,
    empty_drains: usize,
    // dead notices, remembered owners, removed owners, hash slots, elapsed ns
    batches: Vec<(usize, usize, usize, usize, u64)>,
}

thread_local! {
    static REPORT: RefCell<Option<Report>> = const { RefCell::new(None) };
}

fn measure(hash_only: bool, run: impl FnOnce()) -> Report {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { REPORT.set(None); }
    }
    assert!(REPORT.with_borrow(Option::is_none));
    let _reset = Reset;
    REPORT.set(Some(Report { hash_only, batches: Vec::with_capacity(512), ..Default::default() }));
    run();
    REPORT.take().unwrap()
}

pub(in crate::gc::heap) fn empty_drain() {
    REPORT.with_borrow_mut(|slot| {
        if let Some(report) = slot { report.empty_drains += 1; }
    });
}

pub(in crate::gc::heap) struct Sample {
    pub(in crate::gc::heap) hash_only: bool,
    dead: usize,
    owners: usize,
    start: u64,
}

pub(in crate::gc::heap) fn begin(dead: usize, owners: usize) -> Option<Sample> {
    REPORT.with_borrow_mut(|slot| {
        let report = slot.as_mut()?;
        if owners == 0 {
            report.batches.push((dead, 0, 0, 0, 0));
            return None;
        }
        Some(Sample { hash_only: report.hash_only, dead, owners, start: monotonic_ns() })
    })
}

impl Sample {
    pub(in crate::gc::heap) fn finish(self, kept: usize, capacity: usize) {
        let ns = monotonic_ns().saturating_sub(self.start);
        REPORT.with_borrow_mut(|slot| {
            slot.as_mut().unwrap().batches.push((self.dead, self.owners, self.owners - kept, capacity, ns));
        });
    }
}

fn profile(heap: &Heap, run: impl FnOnce()) {
    let hash_only = match std::env::var("GC2_FILTER").as_deref() {
        Ok("hash") => true,
        Ok("current") | Err(_) => false,
        _ => panic!("GC2_FILTER must be hash or current"),
    };
    let before = heap.stats();
    let report = measure(hash_only, run);
    let after = heap.stats();
    let mut empty_sets = 0usize;
    let mut seen = 0usize;
    let mut hits = 0usize;
    let mut peak_slots = 0usize;
    let mut elapsed = 0u64;
    for (dead, owners, removed, slots, ns) in report.batches {
        println!("gc2_batch dead={dead} owners={owners} removed={removed} hash_slots={slots} ns={ns}");
        if owners == 0 { empty_sets += 1; }
        seen += owners;
        hits += removed;
        peak_slots = peak_slots.max(slots);
        elapsed += ns;
    }
    let pauses = after.pause_histogram.count - before.pause_histogram.count;
    let pause_us = after.pause_histogram.total_us - before.pause_histogram.total_us;
    println!("gc2 hash_only={hash_only} empty_drains={} empty_sets={empty_sets} hits={hits}/{seen} \
              peak_hash_slots={peak_slots} filter_ns={elapsed} pauses={pauses} pause_us={pause_us}",
             report.empty_drains);
    assert!(pauses > 0, "no collection covered");
}

fn link(heap: &Heap, owner: Value, child: Value) -> usize {
    let Value::Object(obj) = owner else { panic!("expected object") };
    obj.borrow().set_ref_raw_for_test(0, &child);
    heap.write_barrier_field(&owner, 0, &child);
    obj.var_ref().addr()
}

#[test]
fn remembered_filter_preserves_order_and_reused_slots() {
    for hash_only in [false, true] {
        for count in [1, 8, 9] {
            let heap = Heap::default();
            heap.set_mode(GcMode::GenerationalMarkSweep);
            let desc = dummy_type_desc("Session");
            let alloc = || heap.alloc_object(desc.clone(), vec![], NativeData::None);
            let owners: Vec<_> = (0..2 * count).map(|_| alloc()).collect();
            let pins: Vec<_> = owners.iter().map(|&v| heap.pin_root(v)).collect();
            for _ in 0..PROMOTION_THRESHOLD { heap.force_collect(); }
            let child = heap.alloc_array(vec![Value::Null]);
            let mut kept = Vec::new();
            let mut dead = Vec::new();
            for (i, owner) in owners.into_iter().enumerate() {
                let addr = link(&heap, owner, child);
                if i % 2 == 0 { kept.push(addr); }
                else { dead.push(addr); heap.unpin_root(pins[i]); }
            }
            let report = measure(hash_only, || { heap.collect_full(); });
            let addresses = || heap.remembered.lock().iter().map(|b| b.addr()).collect::<Vec<_>>();
            assert_eq!(addresses(), kept);
            assert_eq!(report.batches.len(), 1);
            let (notices, seen, removed, slots, _) = report.batches[0];
            assert_eq!((notices, seen, removed), (count, 2 * count, count));
            assert_eq!(slots > 0, hash_only || count > 8);
            let replacement = alloc();
            let Value::Object(obj) = replacement else { unreachable!() };
            assert!(dead.contains(&obj.var_ref().addr()));
            assert!(!heap.is_remembered_for_test(&replacement));
            obj.var_ref().raise_gen_age_to(PROMOTION_THRESHOLD);
            let addr = link(&heap, replacement, heap.alloc_array(vec![Value::Null]));
            kept.push(addr);
            assert_eq!(addresses(), kept);
            heap.collect_full();
            assert!(!addresses().contains(&addr));
        }
    }
}

#[test]
fn empty_drains_and_empty_sets_are_distinct() {
    let heap = Heap::default();
    let report = measure(false, || {
        heap.collect_full();
        let v = heap.alloc_array(vec![Value::Null]);
        heap.register_finalizer(&v, Arc::new(|| {}));
        heap.collect_full();
    });
    assert!(report.empty_drains > 0);
    assert_eq!(report.batches, [(1, 0, 0, 0, 0)]);
}

// GC2_FILTER=hash|current cargo test -p z42 --lib gc2_sessions -- --ignored --nocapture
#[test]
#[ignore = "real collections with rotating long-lived sessions"]
fn gc2_sessions() {
    let heap = Heap::default();
    heap.set_mode(GcMode::GenerationalMarkSweep);
    let desc = dummy_type_desc("Session");
    let open = || {
        let v = heap.alloc_object(desc.clone(), vec![], NativeData::None);
        (v, heap.pin_root(v))
    };
    let mut sessions: Vec<_> = (0..1024).map(|_| open()).collect();
    for _ in 0..PROMOTION_THRESHOLD { heap.force_collect(); }
    profile(&heap, || {
        let mut cursor = 0;
        for round in 0..128 {
            for &(owner, _) in &sessions {
                link(&heap, owner, heap.alloc_array(vec![Value::Null; 4]));
            }
            let expired = [0, 1, 4, 8, 9, 32][round % 6];
            for i in 0..expired {
                let slot = (cursor + i) % sessions.len();
                heap.unpin_root(sessions[slot].1);
                sessions[slot] = open();
            }
            cursor = (cursor + expired) % sessions.len();
            heap.collect_full();
        }
    });
}

// GC2_SCENARIO=12|13 GC2_FILE=/path/case.zbc GC2_LIBS=/path/libs GC2_FILTER=hash|current
// cargo test -p z42 --lib gc2_scenario -- --ignored --nocapture
#[test]
#[ignore = "requires a compiled GC scenario and SDK libraries"]
fn gc2_scenario() {
    use crate::vm::program::{LoadOptions, LoadedProgram};
    let (name, args, expected) = match std::env::var("GC2_SCENARIO").unwrap().as_str() {
        "12" => ("Bench.GcChurn.Drive", [3_000_000, 48_000, 8_000], 144_151_352),
        "13" => ("Bench.GcLargeHeap.Drive", [50_000, 8, 400_000], 25_919_994_799_997),
        _ => panic!("GC2_SCENARIO must be 12 or 13"),
    };
    let path = std::env::var("GC2_FILE").unwrap();
    let libs = std::path::PathBuf::from(std::env::var_os("GC2_LIBS").unwrap());
    let options = LoadOptions { mode: crate::host::ExecMode::Interp, ..Default::default() };
    let search = crate::vm::resolve_package_search(
        &path, Some(&libs), &*options.vfs, crate::config::runtime_config(),
    );
    let program = LoadedProgram::load_file_with_package_search(&path, search, None, options).unwrap();
    let entry = program.module().functions.iter().find(|f| {
        f.name.split('$').next() == Some(name) && f.param_count == args.len()
    }).expect("missing scenario Drive function");
    let heap = program.context().heap();
    assert_eq!(heap.mode(), GcMode::GenerationalMarkSweep);
    profile(heap, || {
        let result = program.invoke(&entry.name, &args.map(Value::I64)).unwrap();
        assert_eq!(result, Some(Value::I64(expected)));
    });
}

#[test]
fn large_array_card_table_tracks_clears_promotes_and_reclaims() {
    use crate::object::{ArrayObject, ElemKind, ElemType};
    let heap = Heap::default();
    heap.set_mode(GcMode::GenerationalMarkSweep);

    // Small array (<= 2 KiB): never allocates a card table entry.
    let small = ArrayObject::alloc_filled(&heap, ElemType::intern("object"), ElemKind::Ref, 64, Value::Null);
    let _pin_small = heap.pin_root(small);
    for _ in 0..PROMOTION_THRESHOLD {
        heap.run_cycle_collection_minor();
    }
    let Value::Array(small_g) = small else { unreachable!() };
    let ys = heap.alloc_object(dummy_type_desc("SmallY"), vec![], NativeData::None);
    crate::object::store_array_element(&heap, &small_g, 10, &ys);
    assert!(!small_g.var_ref().is_array_carded());
    assert_eq!(heap.array_cards_len_for_test(), 0);

    // Large array (16 384 Ref elems = 128 KiB > 2 KiB): tracks per-512B dirty cards.
    let large = ArrayObject::alloc_filled(&heap, ElemType::intern("object"), ElemKind::Ref, 16_384, Value::Null);
    let pin_large = heap.pin_root(large);
    for _ in 0..PROMOTION_THRESHOLD {
        heap.run_cycle_collection_minor();
    }
    let Value::Array(large_g) = large else { unreachable!() };
    assert!(!large_g.var_ref().is_array_carded());

    let y0 = heap.alloc_object(dummy_type_desc("Y0"), vec![], NativeData::None);
    let y1 = heap.alloc_object(dummy_type_desc("Y1"), vec![], NativeData::None);
    let w0 = heap.make_weak(&y0).unwrap();
    let w1 = heap.make_weak(&y1).unwrap();
    crate::object::store_array_element(&heap, &large_g, 5, &y0);
    crate::object::store_array_element(&heap, &large_g, 10_000, &y1);
    assert!(large_g.var_ref().is_array_carded());
    assert_eq!(heap.array_cards_len_for_test(), 1);
    assert_eq!(heap.dirty_cards_for_test(&large_g), 2);
    assert_eq!(heap.verify_card_invariant(), Ok(()));

    // Minor GC preserves both young children via their 2 dirty cards.
    heap.run_cycle_collection_minor();
    assert!(heap.upgrade_weak(&w0).is_some());
    assert!(heap.upgrade_weak(&w1).is_some());
    assert_eq!(heap.dirty_cards_for_test(&large_g), 2);

    // Clearing slot 5 cleans card 0 while keeping card 156 (10_000 / 64) dirty.
    crate::object::store_array_element(&heap, &large_g, 5, &Value::Null);
    heap.run_cycle_collection_minor();
    assert!(heap.upgrade_weak(&w0).is_none(), "cleared young ref must be collected");
    assert!(heap.upgrade_weak(&w1).is_some(), "other card's young ref must survive");
    assert_eq!(heap.dirty_cards_for_test(&large_g), 1);

    // Clearing slot 10_000 drops the card table entry and clears ARRAY_CARDED_BIT + REMEMBERED_BIT.
    crate::object::store_array_element(&heap, &large_g, 10_000, &Value::Null);
    heap.run_cycle_collection_minor();
    assert!(heap.upgrade_weak(&w1).is_none());
    assert!(!large_g.var_ref().is_array_carded());
    assert!(!large_g.var_ref().is_remembered());
    assert_eq!(heap.array_cards_len_for_test(), 0);

    // Dirty again, then unpin and collect major: forget_remembered cleans up array_cards.
    let y2 = heap.alloc_object(dummy_type_desc("Y2"), vec![], NativeData::None);
    crate::object::store_array_element(&heap, &large_g, 12_000, &y2);
    assert_eq!(heap.array_cards_len_for_test(), 1);
    heap.unpin_root(pin_large);
    heap.collect_full();
    assert_eq!(heap.array_cards_len_for_test(), 0);
}

#[test]
fn promoting_large_array_seeds_only_cards_holding_young_elements() {
    use crate::object::{ArrayObject, ElemKind, ElemType};
    let heap = Heap::default();
    heap.set_mode(GcMode::GenerationalMarkSweep);

    let large = ArrayObject::alloc_filled(&heap, ElemType::intern("object"), ElemKind::Ref, 8_192, Value::Null);
    let _pin = heap.pin_root(large);
    let Value::Array(g) = large else { unreachable!() };
    // Age the array to PROMOTION_THRESHOLD - 1 while empty.
    for _ in 0..PROMOTION_THRESHOLD - 1 {
        heap.run_cycle_collection_minor();
    }
    // Store a brand-new young object (age 0) while the array is still young (no write barrier record).
    let young = heap.alloc_object(dummy_type_desc("LateYoung"), vec![], NativeData::None);
    let weak = heap.make_weak(&young).unwrap();
    crate::object::store_array_element(&heap, &g, 4_096, &young);
    assert!(!g.var_ref().is_array_carded(), "still young before promotion");

    // This minor promotes `large` while `young` is still young (age 1 < PROMOTION_THRESHOLD).
    heap.run_cycle_collection_minor();
    assert!(g.var_ref().is_array_carded(), "promotion must seed card table");
    assert_eq!(heap.dirty_cards_for_test(&g), 1, "only the 1 card at index 4096 is dirty");
    assert_eq!(heap.verify_card_invariant(), Ok(()));

    // Next minor must keep `young` alive via that single seeded card.
    heap.run_cycle_collection_minor();
    assert!(heap.upgrade_weak(&weak).is_some());
}
