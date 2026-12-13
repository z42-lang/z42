use super::{ExecOwner, Monitor, MonitorWaker};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Debug)]
struct Counter(Arc<AtomicUsize>);

impl MonitorWaker for Counter {
    fn wake(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn retries_on_a_quiet_monitor_reuse_space_without_evicting_live_waiters() {
    let monitor = Monitor::new();
    let count = Arc::new(AtomicUsize::new(0));
    let subscribe = || {
        let waker: Arc<dyn MonitorWaker> = Arc::new(Counter(count.clone()));
        let weak = Arc::downgrade(&waker);
        assert!(monitor.subscribe_signal_if_epoch(0, &weak));
        assert!(monitor.subscribe_signal_if_epoch(0, &weak));
        waker
    };
    let first = subscribe();
    assert_eq!(monitor.state.lock().async_signal_wakers.len(), 1);
    let temporary = subscribe();
    let mut previous = subscribe();
    drop(temporary);
    let capacity = monitor.state.lock().async_signal_wakers.capacity();
    for _ in 0..128 {
        // The last entry is still live while its predecessor has retired.
        let next = subscribe();
        drop(previous);
        previous = next;
    }
    assert_eq!(monitor.state.lock().async_signal_wakers.capacity(), capacity);
    let owner = ExecOwner::Task(1);
    assert!(monitor.try_enter_owner(owner));
    assert!(monitor.release(owner));
    assert_eq!(count.load(Ordering::Relaxed), 2);
    drop((first, previous));
}
