//! Check mutator-side submission with a deliberately stalled queue consumer.

use super::{EnqueueError, QueueState, SharedQueue, Tier2Job, Tier2Worker, MAX_QUEUE_LEN};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use z42_rs::engine::ir::IrFunction;
use z42_rs::engine::native::frame::FnCodeSlot;
use z42_rs::engine::services::AbiLoweredIr;

unsafe extern "C" fn count_release(handle: *mut core::ffi::c_void) {
    // SAFETY: the test counter outlives every job and the worker's shutdown.
    unsafe { &*handle.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn unused_mask(_: z42_abi::types::FuncHandle, _: u64, _: u64) {}

#[test]
fn busy_queue_defers_without_waiting_and_releases_each_snapshot_once() {
    let releases = AtomicUsize::new(0);
    let worker = Tier2Worker {
        queue: Arc::new(SharedQueue {
            state: Mutex::new(QueueState {
                jobs: VecDeque::new(),
                closed: false,
            }),
            cv: Condvar::new(),
            drop_lowered_ir: count_release,
            set_jit_gc_root_mask: unused_mask,
            tier0_pool: Arc::new(crate::baseline::Tier0CodePool::new()),
            completed: AtomicUsize::new(0),
        }),
        handle: Mutex::new(None),
    };
    let job = || Tier2Job {
        code_slot: FnCodeSlot::new(core::ptr::null(), 1),
        func: core::ptr::null(),
        slot_state: core::ptr::null(),
        lowered: AbiLoweredIr {
            handle: core::ptr::from_ref(&releases).cast_mut().cast(),
            ir: IrFunction::EMPTY,
        },
    };
    std::thread::scope(|scope| {
        let (ready, acquired) = mpsc::channel();
        let (release, done) = mpsc::channel();
        let queue = &worker.queue;
        let holder = scope.spawn(move || {
            let _guard = queue.state.lock().unwrap();
            ready.send(()).unwrap();
            done.recv_timeout(Duration::from_secs(2))
        });
        acquired.recv().unwrap();
        let start = Instant::now();
        let result = worker.try_enqueue(job());
        eprintln!("busy enqueue took {:?}", start.elapsed());
        let _ = release.send(());
        holder
            .join()
            .unwrap()
            .expect("submission waited for the queue lock");
        assert_eq!(result, Err(EnqueueError::Busy));
    });
    assert_eq!(releases.load(Ordering::Relaxed), 1);
    worker.try_enqueue(job()).unwrap();
    assert_eq!(releases.load(Ordering::Relaxed), 1);
    for _ in 1..MAX_QUEUE_LEN {
        worker.try_enqueue(job()).unwrap();
    }
    assert_eq!(worker.try_enqueue(job()), Err(EnqueueError::FullOrClosed));
    assert_eq!(releases.load(Ordering::Relaxed), 2);
    worker.shutdown();
    assert_eq!(releases.load(Ordering::Relaxed), MAX_QUEUE_LEN + 2);
    assert_eq!(worker.try_enqueue(job()), Err(EnqueueError::FullOrClosed));
    assert_eq!(releases.load(Ordering::Relaxed), MAX_QUEUE_LEN + 3);
}

#[test]
fn only_transient_contention_keeps_the_slot_hot_for_retry() {
    use super::{JitSlot, TIER2_IDLE, TIER2_QUEUED};

    let slot = JitSlot::default();
    for (reason, expected) in [(EnqueueError::Busy, 48), (EnqueueError::FullOrClosed, 0)] {
        slot.tier2_state.store(TIER2_QUEUED, Ordering::Relaxed);
        slot.tier2_hotness.store(48, Ordering::Relaxed);
        slot.defer_tier2(reason);
        assert_eq!(slot.tier2_state.load(Ordering::Acquire), TIER2_IDLE);
        assert_eq!(slot.tier2_hotness.load(Ordering::Relaxed), expected);
    }
}
