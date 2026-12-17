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
