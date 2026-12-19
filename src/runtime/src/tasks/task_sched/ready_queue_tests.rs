use super::ReadyQueue;
use crate::vm::VmContext;

#[test]
fn local_work_precedes_shared_work_and_both_are_fifo() {
    let ctx = VmContext::new();
    let local = ctx.exec();
    let ready = ReadyQueue::default();
    ready.publish(Some(3));
    local.push_local_ready(1);
    ready.publish(Some(4));
    local.push_local_ready(2);
    ready.wait_if_idle(|| panic!("queued work must bypass the shard lookup"));
    for id in 1..=4 {
        assert_eq!(ready.next(local), Some(id));
    }
    assert_eq!(ready.next(local), None);
}

#[test]
fn completion_only_wakes_do_not_enqueue_and_queues_are_isolated() {
    let first = ReadyQueue::default();
    let second = ReadyQueue::default();
    std::thread::scope(|s| {
        s.spawn(|| first.publish(Some(17)));
        s.spawn(|| second.publish(None));
    });
    second.wait_if_idle(|| {
        assert!(second.shared.try_lock().is_none(), "idle check must exclude publication");
        true
    });
    assert!(second.drain().is_empty());
    assert_eq!(first.drain(), [17]);
    assert!(first.drain().is_empty());
}

#[test]
fn a_continuously_yielding_task_cannot_starve_external_completion() {
    let ctx = VmContext::new();
    let ready = ReadyQueue::default();
    ready.publish(Some(2));
    ctx.exec().push_local_ready(1);
    for _ in 0..31 {
        assert_eq!(ready.next(ctx.exec()), Some(1));
        ctx.exec().push_local_ready(1);
    }
    assert_eq!(ready.next(ctx.exec()), Some(2));
    assert_eq!(ready.next(ctx.exec()), Some(1));
}

#[test]
fn work_stealing_transfers_excess_tasks_between_workers_and_flushes_runnext() {
    let ctx = VmContext::new();
    let ready = ReadyQueue::default();
    ready.init_worker_deques(2);
    ctx.exec().set_scheduler_worker_id(Some(0));
    ctx.exec().enter_scheduler_driver();

    // During a quantum, spawned tasks stage locally with zero shared-queue lock contention.
    assert!(!ready.enqueue_local(ctx.exec(), 10, true));
    assert!(!ready.enqueue_local(ctx.exec(), 20, true));
    assert!(!ready.enqueue_local(ctx.exec(), 30, true));
    assert!(!ready.enqueue_local(ctx.exec(), 40, true));

    // At the quantum boundary, publish_local_batch filters out already-canceled tasks (20),
    // keeps newest live task (40) in runnext, and exposes the rest [10, 30] in worker 0's deque.
    assert!(ready.publish_local_batch(ctx.exec(), |id| id != 20));

    // Peer worker 1 steals FIFO from worker 0's deque.
    let mut rng = 1u64;
    assert_eq!(ready.steal_from_peers(Some(1), &mut rng), Some(10));
    // Flushing worker 0 moves its remaining runnext (40) to global so nothing is orphaned.
    assert!(ready.flush_local(ctx.exec()));
    let mut remaining = ready.drain();
    remaining.sort_unstable();
    assert_eq!(remaining, vec![30, 40]);
    ctx.exec().exit_scheduler_driver();
}

#[test]
fn continuous_runnext_handoffs_leave_a_turn_for_older_local_work() {
    let ctx = VmContext::new();
    let local = ctx.exec();
    let ready = ReadyQueue::default();
    local.push_local_ready(2);
    for _ in 0..15 {
        assert_eq!(local.swap_local_runnext(1), None);
        assert_eq!(ready.next(local), Some(1));
    }
    assert_eq!(local.swap_local_runnext(1), None);
    assert_eq!(ready.next(local), Some(2));
    assert_eq!(ready.next(local), Some(1));
}

#[test]
fn batch_keeps_newest_survivor_and_counts_only_published_work() {
    let ctx = VmContext::new();
    let local = ctx.exec();
    let ready = ReadyQueue::default();
    local.enter_scheduler_driver();
    for n in [2, 16, 17, 512] {
        for id in 1..=n {
            assert!(!ready.enqueue_local(local, id, true));
        }
        assert_eq!(ready.publish_local_batch(local, |id| id < n), n > 2);
        assert_eq!(local.take_local_runnext(), Some(n - 1));
        for id in 1..n - 1 {
            assert_eq!(ready.pop_global(None), Some(id));
        }
        assert!(!ready.has_runnable_work());
        assert!(!local.has_local_work());
    }
    ready.enqueue_local(local, 1, true);
    ready.enqueue_local(local, 2, true);
    assert!(!ready.publish_local_batch(local, |_| false));
    assert!(!ready.flush_local(local));
    assert!(!ready.has_runnable_work());
    local.exit_scheduler_driver();
}

#[test]
fn overflow_then_flush_preserves_fifo_and_the_last_handoff() {
    let ctx = VmContext::new();
    let local = ctx.exec();
    let ready = ReadyQueue::default();
    local.enter_scheduler_driver();
    for id in 1..=513 {
        assert_eq!(ready.enqueue_local(local, id, true), id == 513);
    }
    assert!(ready.flush_local(local));
    assert!(!ready.flush_local(local));
    for id in 1..=513 {
        assert_eq!(ready.pop_global(None), Some(id));
    }
    assert!(!ready.has_runnable_work());
    local.exit_scheduler_driver();
}

#[test]
fn flush_preserves_wrapped_fifo_without_runnext() {
    let ctx = VmContext::new();
    let local = ctx.exec();
    let ready = ReadyQueue::default();
    for id in 1..=16 {
        local.push_local_ready(id);
    }
    for id in 1..=12 {
        assert_eq!(local.pop_local_ready(), Some(id));
    }
    for id in 17..=28 {
        local.push_local_ready(id);
    }
    assert!(ready.flush_local(local));
    assert_eq!(ready.drain(), (13..=28).collect::<Vec<_>>());
    assert!(!local.has_local_work());
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_ready_batch() {
    let ctx = VmContext::new();
    let local = ctx.exec();
    let ready = ReadyQueue::default();
    local.enter_scheduler_driver();
    for n in [1, 2, 8, 16, 17, 64, 513] {
        let rounds = 1_048_576 / n;
        let start = std::time::Instant::now();
        for _ in 0..rounds {
            for id in 1..=n {
                ready.enqueue_local(local, id, true);
            }
            if n == 1 {
                ready.flush_local(local);
            } else {
                ready.publish_local_batch(local, |_| true);
                std::hint::black_box(local.take_local_runnext().unwrap());
            }
            let mut q = ready.shared.lock();
            let count = q.len();
            std::hint::black_box(q.as_slices());
            q.clear();
            ready.sub_hint(count);
        }
        println!("batch {n} {} ns", start.elapsed().as_nanos() / u128::from(rounds));
    }
    local.exit_scheduler_driver();
}

#[test]
fn lock_free_worker_ring_wraparound_overflow_and_concurrent_steals() {
    use parking_lot::Mutex;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    let ready = Arc::new(ReadyQueue::default());
    ready.init_worker_deques(4);
    let collected = Arc::new(Mutex::new(Vec::with_capacity(2048)));
    let done = Arc::new(AtomicBool::new(false));

    std::thread::scope(|s| {
        for slot in 1..4usize {
            let r = Arc::clone(&ready);
            let out = Arc::clone(&collected);
            let d = Arc::clone(&done);
            s.spawn(move || {
                let ctx = VmContext::new();
                ctx.exec().set_scheduler_worker_id(Some(slot));
                let mut rng = (slot as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                let mut local_taken = Vec::new();
                while !d.load(Ordering::Acquire) || r.has_runnable_work() {
                    if let Some(id) = r.next_with_rng(ctx.exec(), &mut rng) {
                        local_taken.push(id);
                    } else {
                        std::thread::yield_now();
                    }
                }
                while let Some(id) = r.next_with_rng(ctx.exec(), &mut rng) {
                    local_taken.push(id);
                }
                out.lock().extend(local_taken);
            });
        }

        let owner_ctx = VmContext::new();
        owner_ctx.exec().set_scheduler_worker_id(Some(0));
        owner_ctx.exec().enter_scheduler_driver();
        let mut owner_taken = Vec::new();
        let mut rng = 0xD1B5_4A32_D192_ED03u64;

        for round in 0..4u64 {
            let base = round * 512;
            // Enqueue 400 tasks at once (> 256 ring capacity) to test wraparound + overflow spill.
            for offset in 1..=400u64 {
                ready.enqueue_local(owner_ctx.exec(), base + offset, true);
            }
            ready.publish_local_batch(owner_ctx.exec(), |_| true);
            for _ in 0..32 {
                if let Some(id) = ready.next_with_rng(owner_ctx.exec(), &mut rng) {
                    owner_taken.push(id);
                }
            }
        }
        ready.flush_local(owner_ctx.exec());
        while let Some(id) = ready.next_with_rng(owner_ctx.exec(), &mut rng) {
            owner_taken.push(id);
        }
        done.store(true, Ordering::Release);
        owner_ctx.exec().exit_scheduler_driver();
        collected.lock().extend(owner_taken);
    });

    let mut all = collected.lock().clone();
    all.sort_unstable();
    let mut expected = Vec::with_capacity(1600);
    for round in 0..4u64 {
        for offset in 1..=400u64 {
            expected.push(round * 512 + offset);
        }
    }
    assert_eq!(all, expected);
    assert!(!ready.has_runnable_work());
}
