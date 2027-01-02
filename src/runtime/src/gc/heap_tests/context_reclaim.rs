use super::*;
use crate::gc::to_vm::{ContextReclaim, ContextReclaimSnapshot};
use std::sync::{Mutex as StdMutex, Weak};

struct Reclaimer {
    heap: Weak<Heap>,
    dead: crate::gc::WeakRef,
    events: Arc<StdMutex<Vec<&'static str>>>,
}
struct Snapshot {
    heap: Weak<Heap>,
    dead: crate::gc::WeakRef,
    events: Arc<StdMutex<Vec<&'static str>>>,
}
impl ContextReclaim for Reclaimer {
    fn is_unloading(&self) -> bool {
        true
    }
    fn snapshot(&self, _marked: &dyn Fn(&crate::object::Value) -> bool) -> Box<dyn ContextReclaimSnapshot> {
        self.events.lock().unwrap().push("snapshot");
        Box::new(Snapshot {
            heap: self.heap.clone(),
            dead: self.dead.clone(),
            events: self.events.clone(),
        })
    }
}
impl ContextReclaimSnapshot for Snapshot {
    fn is_empty(&self) -> bool {
        false
    }
    fn observe_live_object(&mut self, object: &crate::object::ScriptObject) {
        assert_eq!(
            &*object.type_desc.name, "Live",
            "unmarked garbage must not be observed"
        );
        self.events.lock().unwrap().push("observe");
    }
    fn reclaim(self: Box<Self>) {
        let heap = self.heap.upgrade().unwrap();
        assert!(
            heap.upgrade_weak(&self.dead).is_none(),
            "sweep must finish before reclamation"
        );
        self.events.lock().unwrap().push("reclaim");
    }
}

fn run(incremental: bool) {
    let heap = Arc::new(Heap::default());
    let td = dummy_type_desc("Live");
    let live: Vec<_> = (0..100)
        .map(|_| heap.alloc_object(td.clone(), vec![], NativeData::None))
        .collect();
    let _pin = heap.pin_root(heap.alloc_array(live));
    let dead = heap.alloc_object(dummy_type_desc("Dead"), vec![], NativeData::None);
    let events = Arc::new(StdMutex::new(Vec::new()));
    heap.set_context_reclaimer(Box::new(Reclaimer {
        heap: Arc::downgrade(&heap),
        dead: heap.make_weak(&dead).unwrap(),
        events: events.clone(),
    }));
    if incremental {
        let mut slices = 0;
        loop {
            slices += 1;
            let done = heap.run_major_slice_for_test(1);
            if done {
                break;
            }
            assert!(!events.lock().unwrap().contains(&"reclaim"));
            assert!(slices < 1024, "cycle must finish");
        }
        assert!(slices > 1, "exercise a snapshot retained across slices");
    } else {
        heap.collect_full();
    }
    let events = events.lock().unwrap();
    assert_eq!(events.first(), Some(&"snapshot"));
    assert_eq!(events.last(), Some(&"reclaim"));
    assert_eq!(events.iter().filter(|&&e| e == "observe").count(), 100);
    assert_eq!(events.iter().filter(|&&e| e == "snapshot").count(), 1);
    assert_eq!(events.iter().filter(|&&e| e == "reclaim").count(), 1);
}

#[test]
fn full_collection_observes_only_survivors_before_reclaim() {
    run(false);
}

#[test]
fn incremental_collection_keeps_its_associations_until_sweep_finishes() {
    run(true);
}

struct DescriptorScan {
    candidates: Arc<[usize]>,
    seen: usize,
    expected: usize,
}

impl ContextReclaimSnapshot for DescriptorScan {
    fn is_empty(&self) -> bool { false }
    fn visit_descriptors(&self, visit: &mut dyn FnMut(usize)) {
        for &ptr in self.candidates.iter() {
            visit(ptr);
        }
    }
    fn observe_live_object(&mut self, object: &crate::object::ScriptObject) {
        std::hint::black_box(object);
        self.seen += 1;
    }
    fn reclaim(self: Box<Self>) {
        assert_eq!(self.seen, self.expected);
    }
}

#[test]
fn scan_releases_only_unused_candidates_and_observes_every_instance() {
    let heap = Heap::default();
    let live = dummy_type_desc("Repeated");
    let dead = dummy_type_desc("Expired");
    let other = dummy_type_desc("Other");
    let ptr = |td: &Arc<TypeDesc>| Arc::as_ptr(td) as usize;
    let objects = (0..32).map(|_| heap.alloc_object(live.clone(), vec![], NativeData::None)).collect();
    let _root = heap.pin_root(heap.alloc_array(objects));
    heap.alloc_object(dead.clone(), vec![], NativeData::None);
    heap.alloc_object(other.clone(), vec![], NativeData::None);
    heap.collect_full();
    for candidates in [vec![ptr(&live), ptr(&dead)], vec![ptr(&live)], vec![]] {
        heap.reclaim_contexts(Box::new(DescriptorScan { candidates: candidates.into(), seen: 0, expected: 32 }));
        let pins = heap.retained_type_descs.read();
        assert!(pins.contains_key(&ptr(&live)));
        assert!(pins.contains_key(&ptr(&other)));
        assert!(!pins.contains_key(&ptr(&dead)));
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_descriptor_scan() {
    const COUNT: usize = 8192;
    for (types, eligible, stale) in [(1, 0, false), (1, 1, false), (1, 1, true), (64, 32, true), (64, 64, false)] {
        let heap = Heap::default();
        heap.pause();
        let descriptors: Vec<_> = (0..types).map(|_| dummy_type_desc("Live")).collect();
        let objects = (0..COUNT).map(|i| {
            heap.alloc_object(descriptors[i % types].clone(), vec![], NativeData::None)
        }).collect();
        let _root = heap.pin_root(heap.alloc_array(objects));
        heap.resume();
        let dead = dummy_type_desc("Expired");
        let address = Arc::as_ptr(&dead) as usize;
        let candidates: Arc<[usize]> = descriptors[..eligible].iter()
            .map(|td| Arc::as_ptr(td) as usize)
            .chain(stale.then_some(address))
            .collect();
        let mut elapsed = std::time::Duration::ZERO;
        for _ in 0..128 {
            if stale {
                heap.retained_type_descs.write().insert(address, dead.clone());
            }
            let scan = Box::new(DescriptorScan { candidates: candidates.clone(), seen: 0, expected: COUNT });
            let start = std::time::Instant::now();
            heap.reclaim_contexts(scan);
            elapsed += start.elapsed();
            assert!(!heap.retained_type_descs.read().contains_key(&address));
        }
        println!("scan_{types}_{eligible}_{stale} {} ns", elapsed.as_nanos() / 128);
    }
}
