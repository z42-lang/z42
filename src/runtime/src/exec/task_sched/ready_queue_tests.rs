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
