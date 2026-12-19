use super::{ExecOwner, Monitor, MonitorWaker, FOREIGN_OS_OWNERS};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[derive(Debug)]
struct Counter(Arc<AtomicUsize>);

impl MonitorWaker for Counter {
    fn wake(&self) -> bool {
        self.0.fetch_add(1, Ordering::Relaxed);
        true
    }
}

#[derive(Debug)]
struct CancelableWaker {
    active: AtomicBool,
    woken: Arc<AtomicUsize>,
}

impl MonitorWaker for CancelableWaker {
    fn wake(&self) -> bool {
        if self.active.load(Ordering::Acquire) {
            self.woken.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        }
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

#[test]
fn async_entry_waiters_wake_fifo_and_skip_canceled_entries() {
    let monitor = Monitor::new();
    let t1 = ExecOwner::Task(1);
    let t2 = ExecOwner::Task(2);
    let t3 = ExecOwner::Task(3);
    assert!(monitor.try_enter_owner(t1));

    let c_dead = Arc::new(AtomicUsize::new(0));
    let c2 = Arc::new(AtomicUsize::new(0));
    let c3 = Arc::new(AtomicUsize::new(0));

    let w_dead: Arc<dyn MonitorWaker> = Arc::new(Counter(c_dead.clone()));
    let w2: Arc<dyn MonitorWaker> = Arc::new(Counter(c2.clone()));
    let w3: Arc<dyn MonitorWaker> = Arc::new(Counter(c3.clone()));

    assert_eq!(
        monitor.try_enter_or_subscribe_entry(t2, &Arc::downgrade(&w_dead)),
        super::Acquired::HeldByAnother
    );
    assert_eq!(
        monitor.try_enter_or_subscribe_entry(t2, &Arc::downgrade(&w2)),
        super::Acquired::HeldByAnother
    );
    assert_eq!(
        monitor.try_enter_or_subscribe_entry(t3, &Arc::downgrade(&w3)),
        super::Acquired::HeldByAnother
    );
    // Cancel/drop the first waiter before release.
    drop(w_dead);

    // Releasing t1 must skip the dropped waker and wake ONLY w2 (FIFO).
    assert!(monitor.release_unchanged(t1));
    assert_eq!(c_dead.load(Ordering::Relaxed), 0);
    assert_eq!(c2.load(Ordering::Relaxed), 1);
    assert_eq!(c3.load(Ordering::Relaxed), 0);

    // t2 acquires and releases -> now w3 wakes.
    assert!(monitor.try_enter_owner(t2));
    assert!(monitor.release_unchanged(t2));
    assert_eq!(c3.load(Ordering::Relaxed), 1);
    drop((w2, w3));
}

#[test]
fn pulse_and_release_one_wake_single_waiter_without_starving_selector_observers() {
    let monitor = Monitor::new();
    let t1 = ExecOwner::Task(10);
    let t2 = ExecOwner::Task(20);
    let t3 = ExecOwner::Task(30);

    let c1 = Arc::new(AtomicUsize::new(0));
    let c2 = Arc::new(AtomicUsize::new(0));
    let c_sel = Arc::new(AtomicUsize::new(0));
    let w1: Arc<dyn MonitorWaker> = Arc::new(Counter(c1.clone()));
    let w2: Arc<dyn MonitorWaker> = Arc::new(Counter(c2.clone()));
    let w_sel: Arc<dyn MonitorWaker> = Arc::new(Counter(c_sel.clone()));

    let ep0 = monitor.signal_epoch();
    assert!(monitor.subscribe_signal_if_epoch(ep0, &Arc::downgrade(&w_sel)));

    // t1 and t2 enter then release_and_subscribe_wait.
    assert!(monitor.try_enter_owner(t1));
    assert!(monitor.release_and_subscribe_wait(t1, Some(&Arc::downgrade(&w1)), false).is_ok());
    assert!(monitor.try_enter_owner(t2));
    assert!(monitor.release_and_subscribe_wait(t2, Some(&Arc::downgrade(&w2)), false).is_ok());

    // t3 holds monitor and calls pulse(): wakes ONLY w1 (not w2) AND wakes Selector w_sel!
    assert!(monitor.try_enter_owner(t3));
    assert!(monitor.pulse(t3));
    assert_eq!(c1.load(Ordering::Relaxed), 1);
    assert_eq!(c2.load(Ordering::Relaxed), 0);
    assert_eq!(c_sel.load(Ordering::Relaxed), 1);

    // release_one() wakes the remaining waiter w2.
    assert!(monitor.release_one(t3));
    assert_eq!(c2.load(Ordering::Relaxed), 1);
    assert!(monitor.signal_epoch() > ep0);
    drop((w1, w2, w_sel));
}


#[test]
fn thin_lock_contention_and_async_signal_no_lost_wakeups() {
    let monitor = Arc::new(Monitor::new());
    let shared_counter = Arc::new(AtomicUsize::new(0));
    let threads = 4;
    let iters = 500;
    std::thread::scope(|s| {
        for _ in 0..threads {
            let m = Arc::clone(&monitor);
            let c = Arc::clone(&shared_counter);
            s.spawn(move || {
                let me = ExecOwner::OsThread(std::thread::current().id());
                for _ in 0..iters {
                    if m.acquire(me) != super::Acquired::Taken {
                        m.park_until_held(me);
                    }
                    assert_eq!(m.acquire(me), super::Acquired::HeldByCaller);
                    c.fetch_add(1, Ordering::Relaxed);
                    assert!(m.release_unchanged(me));
                }
            });
        }
    });
    assert_eq!(shared_counter.load(Ordering::Relaxed), threads * iters);
    assert_eq!(monitor.signal_epoch(), 0);

    // Signal release must bump signal_epoch and wake subscribed waker without lost wakeups.
    let woken = Arc::new(AtomicUsize::new(0));
    let waker: Arc<dyn MonitorWaker> = Arc::new(Counter(woken.clone()));
    let weak = Arc::downgrade(&waker);
    let epoch = monitor.signal_epoch();
    assert!(monitor.subscribe_signal_if_epoch(epoch, &weak));
    let task = ExecOwner::Task(7);
    assert!(monitor.try_enter_owner(task));
    assert!(monitor.release(task));
    assert_eq!(monitor.signal_epoch(), epoch + 1);
    assert_eq!(woken.load(Ordering::Relaxed), 1);
    assert!(!monitor.subscribe_signal_if_epoch(epoch, &weak));
}

#[test]
fn channel_capacity_signal_skips_older_reader_and_close_drains_both_queues() {
    let monitor = Monitor::new();
    let reads = Arc::new(AtomicUsize::new(0));
    let writes = Arc::new(AtomicUsize::new(0));
    let reader: Arc<dyn MonitorWaker> = Arc::new(Counter(reads.clone()));
    let writer: Arc<dyn MonitorWaker> = Arc::new(Counter(writes.clone()));
    let owner = ExecOwner::Task(1);
    for (waker, sender) in [(&reader, false), (&reader, false), (&writer, true), (&writer, true)] {
        assert!(monitor.try_enter_owner(owner));
        monitor.release_and_subscribe_wait(owner, Some(&Arc::downgrade(waker)), sender).unwrap();
    }
    assert!(monitor.try_enter_owner(owner));
    assert!(monitor.release_one(owner));
    assert!(monitor.try_enter_owner(owner));
    assert!(monitor.release_sender(owner));
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    assert_eq!(writes.load(Ordering::Relaxed), 1);
    assert!(monitor.try_enter_owner(owner));
    assert!(monitor.release(owner));
    assert_eq!(reads.load(Ordering::Relaxed), 2);
    assert_eq!(writes.load(Ordering::Relaxed), 2);
}

#[test]
fn selector_wakes_only_arms_that_can_now_claim() {
    let monitor = Monitor::new();
    let owner = ExecOwner::Task(1);
    let reads = Arc::new(AtomicUsize::new(0));
    let writes = Arc::new(AtomicUsize::new(0));
    let reader: Arc<dyn MonitorWaker> = Arc::new(Counter(reads.clone()));
    let writer: Arc<dyn MonitorWaker> = Arc::new(Counter(writes.clone()));
    let epoch = monitor.signal_epoch();
    let send = epoch | (1 << 63);
    assert!(monitor.subscribe_signal_if_epoch(epoch, &Arc::downgrade(&reader)));
    assert!(monitor.subscribe_signal_if_epoch(send, &Arc::downgrade(&writer)));
    assert!(monitor.try_enter_owner(owner));
    assert!(monitor.release_one(owner));
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    assert_eq!(writes.load(Ordering::Relaxed), 0);
    assert!(!monitor.subscribe_signal_if_epoch(send, &Arc::downgrade(&writer)));
    assert!(monitor.try_enter_owner(owner));
    assert!(monitor.release_sender(owner));
    assert_eq!(writes.load(Ordering::Relaxed), 1);
}

#[test]
fn exited_os_threads_remove_their_owner_tags_from_foreign_map() {
    let monitor = Arc::new(Monitor::new());
    let mut exited_tids = Vec::with_capacity(16);
    for _ in 0..16 {
        let m = Arc::clone(&monitor);
        let h = std::thread::spawn(move || {
            let tid = std::thread::current().id();
            assert!(m.try_enter());
            assert!(m.release_unchanged(ExecOwner::OsThread(tid)));
            tid
        });
        exited_tids.push(h.join().unwrap());
    }
    let map = FOREIGN_OS_OWNERS.get().unwrap().lock();
    for tid in exited_tids {
        assert!(!map.contains_key(&tid), "exited thread {tid:?} leaked in FOREIGN_OS_OWNERS");
    }
}

#[test]
fn release_skips_unretired_canceled_waker_and_wakes_next_contender_once() {
    let monitor = Monitor::new();
    let holder = ExecOwner::Task(1);
    let waiter_canceled = ExecOwner::Task(2);
    let waiter_live = ExecOwner::Task(3);
    let waiter_third = ExecOwner::Task(4);

    assert!(monitor.try_enter_owner(holder));

    let c_canceled = Arc::new(AtomicUsize::new(0));
    let c_live = Arc::new(AtomicUsize::new(0));
    let c_third = Arc::new(AtomicUsize::new(0));

    // Strong Arc is still alive (simulating a canceled WaitSlot not yet retired by its task quantum),
    // so Weak::upgrade() succeeds, but wake() returns false!
    let w_canceled: Arc<dyn MonitorWaker> = Arc::new(CancelableWaker {
        active: AtomicBool::new(false),
        woken: c_canceled.clone(),
    });
    let w_live: Arc<dyn MonitorWaker> = Arc::new(Counter(c_live.clone()));
    let w_third: Arc<dyn MonitorWaker> = Arc::new(Counter(c_third.clone()));

    assert_eq!(
        monitor.try_enter_or_subscribe_entry(waiter_canceled, &Arc::downgrade(&w_canceled)),
        super::Acquired::HeldByAnother
    );
    assert_eq!(
        monitor.try_enter_or_subscribe_entry(waiter_live, &Arc::downgrade(&w_live)),
        super::Acquired::HeldByAnother
    );
    assert_eq!(
        monitor.try_enter_or_subscribe_entry(waiter_third, &Arc::downgrade(&w_third)),
        super::Acquired::HeldByAnother
    );

    // Release skips w_canceled (whose wake() returned false) and wakes ONLY w_live (not w_third).
    assert!(monitor.release_unchanged(holder));
    assert_eq!(c_canceled.load(Ordering::Relaxed), 0);
    assert_eq!(c_live.load(Ordering::Relaxed), 1);
    assert_eq!(c_third.load(Ordering::Relaxed), 0);

    drop((w_canceled, w_live, w_third));
}
