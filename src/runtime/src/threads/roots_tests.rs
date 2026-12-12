//! Root-provider parity and managed-value liveness under the VM pause protocol.
use super::*;
use crate::vm::VmContext;

#[test]
fn categorized_and_collector_roots_preserve_pending_exceptions() {
    let ctx = VmContext::new();
    let first = ctx.heap().alloc_array(vec![Value::I64(11)]);
    let second = ctx.heap().alloc_array(vec![Value::I64(22)]);
    let first_weak = ctx.heap().make_weak(&first).unwrap();
    let second_weak = ctx.heap().make_weak(&second).unwrap();
    ctx.exec().set_exception(first);
    ctx.exec().set_pending_thrown(second);
    let pause = crate::threads::safepoint::request_gc_pause(&ctx).unwrap();
    let mut collector = Vec::new();
    unsafe { ctx.visit_roots(&mut |v| collector.push(*v)); }
    let mut classified = Vec::new();
    pause.inspect_heap().roots(&mut |v, kind| classified.push((*v, kind)));
    assert!(collector.contains(&first));
    assert!(collector.contains(&second));
    assert_eq!(collector, classified.iter().map(|(v, _)| *v).collect::<Vec<_>>());
    assert!(classified.contains(&(first, RootKind::StackFrame)));
    assert!(classified.contains(&(second, RootKind::StackFrame)));

    // Marking uses the unclassified provider. The categorized view must describe
    // the same objects that survive a real collection.
    ctx.heap().collect_full();
    assert!(ctx.heap().upgrade_weak(&first_weak).is_some());
    assert!(ctx.heap().upgrade_weak(&second_weak).is_some());
    assert_eq!(ctx.exec().peek_exception(), Some(first));
    drop(collector);
    drop(classified);
    assert_eq!(ctx.exec().take_pending_thrown(), Some(second));
    assert_eq!(ctx.exec().take_exception(), Some(first));
    ctx.heap().collect_full();
    assert!(ctx.heap().upgrade_weak(&first_weak).is_none());
    assert!(ctx.heap().upgrade_weak(&second_weak).is_none());
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn paused_heap_inspection_reads_a_parked_workers_register_roots() {
    // Fixed frame width and live heap, varying reference slots and distinct targets.
    for (references, distinct) in [(0, 0), (1, 1), (64, 1), (64, 64)] {
        check_parked_roots(references, distinct);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn check_parked_roots(references: usize, distinct: usize) {
    use crate::exec::frames::VmFrame;
    use crate::threads::safepoint::{request_gc_pause, NativeParkGuard};
    use std::sync::mpsc;

    const SLOTS: usize = 64;
    let ctx = VmContext::new();
    let heap = ctx.heap();
    let targets: Vec<_> = (0..SLOTS).map(|i| heap.alloc_array(vec![Value::I64(i as i64)])).collect();
    let weak: Vec<_> = targets.iter().map(|v| heap.make_weak(v).unwrap()).collect();
    let anchor = heap.pin_all([heap.alloc_array(targets.clone())]);
    let mut regs = vec![Value::I64(0); SLOTS];
    for (slot, target) in regs[..references].iter_mut().zip(targets[..distinct].iter().cycle()) {
        *slot = *target;
    }

    std::thread::scope(|scope| {
        let (parked_tx, parked_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel::<()>();
        let core = ctx.core_arc();
        scope.spawn(move || {
            let worker = VmContext::new_with_core(core);
            crate::exec::push_frame(&worker, VmFrame::new(std::ptr::null(), &regs));
            let parked = NativeParkGuard::enter(&worker);
            parked_tx.send(()).unwrap();
            let _ = resume_rx.recv();
            drop(parked);
            worker.exec().pop_frame();
        });

        parked_rx.recv().unwrap();
        let pause = request_gc_pause(&ctx).unwrap();
        let mut slots = 0;
        let mut hits = [0usize; SLOTS];
        pause.inspect_heap().roots(&mut |value, kind| {
            if kind == RootKind::StackFrame {
                slots += 1;
                if let Some(i) = targets.iter().position(|v| v == value) {
                    hits[i] += 1;
                }
            }
        });
        assert_eq!(slots, SLOTS);
        assert_eq!(hits.iter().sum::<usize>(), references);
        assert_eq!(hits.iter().filter(|&&n| n != 0).count(), distinct);

        heap.collect_full();
        assert!(weak.iter().all(|w| heap.upgrade_weak(w).is_some()));
        // Remove the common owner. Only targets referenced by the parked frame survive.
        drop(anchor);
        heap.collect_full();
        for (i, w) in weak.iter().enumerate() {
            assert_eq!(heap.upgrade_weak(w).is_some(), i < distinct, "target {i}");
        }
        drop(pause);
        drop(resume_tx);
    });
    let _pause = request_gc_pause(&ctx).unwrap();
    heap.collect_full();
    assert!(weak.iter().all(|w| heap.upgrade_weak(w).is_none()));
}
