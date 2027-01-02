//! Per-thread cooperative scheduler, cancellation, and ambient task-local state.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use parking_lot::Mutex;

use crate::object::Value;
use crate::exec::engine::AssemblyPlans;
use crate::object::identity::AssemblyId;
use super::{NoSuspendGuard, OwnerCell, ThreadExecState};

thread_local! {
    /// Active scheduler driver `ThreadExecState` on this OS thread (non-null only while
    /// `scheduler_driver_depth > 0`), enabling `MonitorWaker::wake` to hand woken tasks directly
    /// to lock-free `local_runnext` without plumbing `ThreadExecState` down into the `object` layer.
    static CURRENT_SCHED_EXEC: Cell<*const ThreadExecState> = const { Cell::new(std::ptr::null()) };
}

#[inline]
pub(crate) fn with_current_sched_exec<R>(f: impl FnOnce(Option<&ThreadExecState>) -> R) -> R {
    CURRENT_SCHED_EXEC.with(|cell| {
        let ptr = cell.get();
        if ptr.is_null() {
            f(None)
        } else {
            // SAFETY: set only while `scheduler_driver_depth > 0` on this exact OS thread, and
            // cleared on `exit_scheduler_driver` (depth -> 0) and `ThreadExecState::drop`.
            f(Some(unsafe { &*ptr }))
        }
    })
}

#[inline]
pub(super) fn clear_current_sched_exec_if_matches(exec: &ThreadExecState) {
    let target = exec as *const ThreadExecState;
    let _ = CURRENT_SCHED_EXEC.try_with(|cell| {
        if cell.get() == target {
            cell.set(std::ptr::null());
        }
    });
}

/// Per-thread cooperative scheduler, cancellation, and ambient task-local state.
pub(super) struct TaskSchedState {
    /// True while executing inside an uninterruptible cancellation shield (`using` async Dispose).
    cancel_shield: AtomicBool,
    /// Strictly non-nested `TaskId` (`0` outside scheduler task quantum).
    current_task: AtomicU64,
    /// Dedicated logical owner ID for nested `drive_root_continuation` frames (`0` at top-level).
    root_owner_id: AtomicU64,
    /// Pool worker index (`usize::MAX` for non-pool threads such as main or user threads).
    scheduler_worker_id: AtomicUsize,
    /// True for any attached scheduler pool worker (base or elastic compensation).
    is_pool_worker: AtomicBool,
    /// True while this thread holds an active `+1` in `WorkerPool.blocked_workers`.
    worker_blocking_counted: AtomicBool,
    /// Active scheduler driver nesting depth (`> 0` while driving `TaskRuntime`).
    scheduler_driver_depth: AtomicUsize,
    /// Nesting depth of synchronous callback boundaries that forbid task suspension.
    pub(super) no_suspend_depth: AtomicU32,
    pub(super) private_assembly: AtomicU32,
    // Keep the baseline paired with the installed JIT even after ClearCaches.
    active_plans: OwnerCell<Option<Arc<AssemblyPlans>>>,
    /// True while parked inside the scheduler's own idle wait (not user blocking native code).
    scheduler_idle_park: AtomicBool,
    /// Lock-free single-element LIFO handoff slot (`0` = empty) for zero-contention local scheduling.
    local_runnext: AtomicU64,
    /// Worker-local Queued Start deque (used in single-threaded / wasm mode or test fixtures).
    local_ready_queue: Mutex<VecDeque<u64>>,
    local_ready_count: AtomicUsize,
    ready_turn: AtomicUsize,
    cooperative_turn: AtomicUsize,
    /// GC-rooted `TaskLocalSnap` when `TaskLocal<T>` is used outside a scheduled `Task`.
    pub(super) ambient_task_locals: OwnerCell<Value>,
    /// Monotonic deadline (`ns`, `0` = none) when `Task.Timeout` is used outside a scheduled `Task`.
    ambient_deadline_ns: AtomicI64,
    /// Active `CancelNodeId` (`0` = none) when `Cancellation` is used outside a scheduled `Task`.
    ambient_cancel_node: AtomicU64,
    /// Owner-thread batched `TaskRuntime` ID cache (`[sched_id_next, sched_id_end)`).
    sched_id_rt_uid: AtomicU64,
    sched_id_next: AtomicU64,
    sched_id_end: AtomicU64,
    /// Synchronous cancellation callbacks triggered by this thread, drained locally before Cancel() returns.
    sync_fired_callbacks: Mutex<VecDeque<i64>>,
}

impl TaskSchedState {
    pub(super) fn new() -> Self {
        Self {
            cancel_shield: AtomicBool::new(false),
            current_task: AtomicU64::new(0),
            root_owner_id: AtomicU64::new(0),
            scheduler_worker_id: AtomicUsize::new(usize::MAX),
            is_pool_worker: AtomicBool::new(false),
            worker_blocking_counted: AtomicBool::new(false),
            scheduler_driver_depth: AtomicUsize::new(0),
            no_suspend_depth: AtomicU32::new(0),
            private_assembly: AtomicU32::new(0),
            active_plans: OwnerCell::new(None),
            scheduler_idle_park: AtomicBool::new(false),
            local_runnext: AtomicU64::new(0),
            ready_turn: AtomicUsize::new(0),
            cooperative_turn: AtomicUsize::new(0),
            local_ready_queue: Mutex::new(VecDeque::new()),
            local_ready_count: AtomicUsize::new(0),
            ambient_task_locals: OwnerCell::new(Value::Null),
            ambient_deadline_ns: AtomicI64::new(0),
            ambient_cancel_node: AtomicU64::new(0),
            sched_id_rt_uid: AtomicU64::new(0),
            sched_id_next: AtomicU64::new(0),
            sched_id_end: AtomicU64::new(0),
            sync_fired_callbacks: Mutex::new(VecDeque::new()),
        }
    }
}

impl ThreadExecState {
    /// Pop one scheduler ID from this thread's 64-ID local batch for `rt_uid`.
    /// Owner-thread only; uses `Relaxed` loads/stores to keep `ThreadExecState: Sync`.
    #[inline]
    pub(crate) fn take_batched_sched_id(
        &self,
        rt_uid: u64,
        alloc_batch: impl FnOnce(u64) -> u64,
    ) -> u64 {
        const BATCH: u64 = 64;
        if self.sched.sched_id_rt_uid.load(Ordering::Relaxed) == rt_uid {
            let cur = self.sched.sched_id_next.load(Ordering::Relaxed);
            if cur < self.sched.sched_id_end.load(Ordering::Relaxed) {
                self.sched.sched_id_next.store(cur + 1, Ordering::Relaxed);
                return cur;
            }
        }
        let base = alloc_batch(BATCH);
        self.sched.sched_id_rt_uid.store(rt_uid, Ordering::Relaxed);
        self.sched.sched_id_next.store(base + 1, Ordering::Relaxed);
        self.sched.sched_id_end.store(base + BATCH, Ordering::Relaxed);
        base
    }

    #[inline]
    pub fn enter_cancel_shield(&self) -> bool {
        self.sched.cancel_shield.swap(true, Ordering::Relaxed)
    }

    #[inline]
    pub fn exit_cancel_shield(&self, prev: bool) {
        self.sched.cancel_shield.store(prev, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_cancel_shielded(&self) -> bool {
        self.sched.cancel_shield.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn current_task_id(&self) -> u64 {
        self.sched.current_task.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn set_current_task_id(&self, task_id: u64) -> u64 {
        self.sched.current_task.swap(task_id, Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn current_root_owner_id(&self) -> u64 {
        self.sched.root_owner_id.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn set_current_root_owner_id(&self, owner_id: u64) -> u64 {
        self.sched.root_owner_id.swap(owner_id, Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn scheduler_worker_id(&self) -> Option<usize> {
        let id = self.sched.scheduler_worker_id.load(Ordering::Relaxed);
        (id != usize::MAX).then_some(id)
    }

    #[inline]
    pub(crate) fn set_scheduler_worker_id(&self, worker_id: Option<usize>) {
        self.sched.scheduler_worker_id
            .store(worker_id.unwrap_or(usize::MAX), Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn is_pool_worker(&self) -> bool {
        self.sched.is_pool_worker.load(Ordering::Relaxed)
            || self.scheduler_worker_id().is_some()
    }

    #[inline]
    pub(crate) fn set_pool_worker(&self, active: bool) {
        self.sched.is_pool_worker.store(active, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn try_enter_worker_blocking(&self) -> bool {
        !self.sched.worker_blocking_counted.swap(true, Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn try_exit_worker_blocking(&self) -> bool {
        self.sched.worker_blocking_counted.swap(false, Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn enter_scheduler_driver(&self) {
        if self.sched.scheduler_driver_depth.fetch_add(1, Ordering::Relaxed) == 0 {
            CURRENT_SCHED_EXEC.with(|cell| cell.set(self as *const ThreadExecState));
        }
    }

    #[inline]
    pub(crate) fn exit_scheduler_driver(&self) {
        if self.sched.scheduler_driver_depth.fetch_sub(1, Ordering::Relaxed) == 1 {
            clear_current_sched_exec_if_matches(self);
        }
    }

    #[inline]
    pub(crate) fn is_driving_scheduler(&self) -> bool {
        self.sched.scheduler_driver_depth.load(Ordering::Relaxed) > 0
    }

    #[inline]
    pub(crate) fn private_assembly(&self) -> AssemblyId {
        AssemblyId(self.sched.private_assembly.load(Ordering::Relaxed))
    }

    #[inline]
    pub(in crate::exec) fn active_private_plans(&self) -> Option<Arc<AssemblyPlans>> {
        self.sched.active_plans.with(Clone::clone)
    }

    #[inline]
    pub(in crate::exec) fn with_execution_context<R>(
        &self,
        private: Option<(AssemblyId, &Arc<AssemblyPlans>)>,
        tier: Option<&crate::exec::engine::ActiveTier>,
        call: impl FnOnce() -> R,
    ) -> R {
        struct Restore<'a> {
            state: &'a ThreadExecState,
            prev_assembly: u32,
            prev_plans: Option<Arc<AssemblyPlans>>,
            prev_engine: *mut core::ffi::c_void,
            prev_aot_engine: *mut core::ffi::c_void,
            prev_jit: *mut crate::exec::engine::ActiveTier,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.state.sched.private_assembly.store(self.prev_assembly, Ordering::Relaxed);
                self.state.jit_head.optimizing_engine.store(self.prev_engine, Ordering::Release);
                self.state.jit_head.aot_engine.store(self.prev_aot_engine, Ordering::Release);
                self.state.jit_head.jit.store(self.prev_jit, Ordering::Release);
                // Drop the displaced plans only after the owner-cell borrow ends.
                self.state.sched.active_plans.with_mut(|slot| std::mem::swap(slot, &mut self.prev_plans));
            }
        }
        let prev_assembly = self.sched.private_assembly.load(Ordering::Relaxed);
        let prev_engine = self.jit_head.optimizing_engine.load(Ordering::Relaxed);
        let prev_aot_engine = self.jit_head.aot_engine.load(Ordering::Relaxed);
        let prev_jit = self.jit_head.jit.load(Ordering::Relaxed);
        let (assembly, plans) = private.map_or((AssemblyId::ROOT, None), |(id, plans)| (id, Some(plans.clone())));
        let _restore = Restore {
            state: self,
            prev_assembly,
            prev_plans: self.sched.active_plans.with_mut(|slot| std::mem::replace(slot, plans)),
            prev_engine,
            prev_aot_engine,
            prev_jit,
        };
        let next_engine = tier.map_or(core::ptr::null_mut(), |t| t.raw_engine().cast_mut());
        let next_aot_engine = tier.map_or(core::ptr::null_mut(), |t| t.raw_aot_engine().cast_mut());
        let next_jit = tier.map_or(core::ptr::null_mut(), |t| std::ptr::from_ref(t).cast_mut());
        self.sched.private_assembly.store(assembly.0, Ordering::Relaxed);
        self.jit_head.optimizing_engine.store(next_engine, Ordering::Release);
        self.jit_head.aot_engine.store(next_aot_engine, Ordering::Release);
        self.jit_head.jit.store(next_jit, Ordering::Release);
        call()
    }

    #[inline]
    pub(crate) fn enter_no_suspend(&self) -> NoSuspendGuard<'_> {
        let cur = self.sched.no_suspend_depth.load(Ordering::Relaxed);
        self.sched.no_suspend_depth.store(cur.saturating_add(1), Ordering::Relaxed);
        NoSuspendGuard(self)
    }

    /// True iff any active frame on this thread carries the `$NoSuspend` attribute.
    pub(crate) fn has_no_suspend_frame(&self) -> bool {
        self.call_stack.with_frames(|frames| {
            frames.iter().any(|frame| {
                // SAFETY: `frame.func` is live for the active frame's lifetime on this owner thread.
                unsafe { frame.func.as_ref() }.is_some_and(|f| f.is_no_suspend())
            })
        })
    }

    /// True iff the calling frame is executing on an active scheduler driver (spawned task or
    /// root continuation) with no enclosing non-suspendable boundary (constructor, `[NoSuspend]`,
    /// `ToString`, or blocking pool).
    pub(crate) fn can_suspend_as_task(&self) -> bool {
        if !self.is_driving_scheduler()
            || self.sched.no_suspend_depth.load(Ordering::Relaxed) != 0
        {
            return false;
        }
        !self.call_stack.with_frames(|frames| {
            frames.iter().any(|frame| {
                // SAFETY: `frame.func` is live for the active frame's lifetime on this owner thread.
                unsafe { frame.func.as_ref() }.is_some_and(|f| f.blocks_async_suspend())
            })
        })
    }

    #[inline]
    pub(crate) fn set_scheduler_idle_park(&self, idle: bool) {
        self.sched.scheduler_idle_park.store(idle, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn is_scheduler_idle_park(&self) -> bool {
        self.sched.scheduler_idle_park.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn swap_local_runnext(&self, task_id: u64) -> Option<u64> {
        // Owner-thread only: plain load + store avoids x86 LOCK XCHG while keeping Sync.
        let prev = self.sched.local_runnext.load(Ordering::Relaxed);
        self.sched.local_runnext.store(task_id, Ordering::Relaxed);
        (prev != 0).then_some(prev)
    }

    #[inline]
    pub(crate) fn take_local_runnext(&self) -> Option<u64> {
        let cur = self.sched.local_runnext.load(Ordering::Relaxed);
        if cur == 0 {
            return None;
        }
        self.sched.local_runnext.store(0, Ordering::Relaxed);
        Some(cur)
    }

    #[inline]
    pub(crate) fn local_ready_count(&self) -> usize {
        self.sched.local_ready_count.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn push_local_ready(&self, task_id: u64) -> usize {
        let mut q = self.sched.local_ready_queue.lock();
        q.push_back(task_id);
        let len = q.len();
        self.sched.local_ready_count.store(len, Ordering::Relaxed);
        len
    }

    /// Only the owning carrier advances the checkpoint counter.
    #[inline]
    pub(crate) fn cooperative_turn_due(&self) -> bool {
        let turn = self.sched.cooperative_turn.load(Ordering::Relaxed).wrapping_add(1);
        self.sched.cooperative_turn.store(turn, Ordering::Relaxed);
        turn % 32 == 0
    }

    pub(crate) fn has_local_work(&self) -> bool {
        self.sched.local_runnext.load(Ordering::Relaxed) != 0 || self.local_ready_count() != 0
    }

    #[inline]
    pub(crate) fn next_ready_turn(&self) -> usize {
        // Only the owning driver advances this counter.
        let turn = self.sched.ready_turn.load(Ordering::Relaxed);
        self.sched.ready_turn.store(turn.wrapping_add(1), Ordering::Relaxed);
        turn
    }

    pub(crate) fn pop_local_ready(&self) -> Option<u64> {
        if self.sched.local_ready_count.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let mut q = self.sched.local_ready_queue.lock();
        let id = q.pop_front();
        self.sched.local_ready_count.store(q.len(), Ordering::Relaxed);
        id
    }

    /// Drain all thread-local runnable task IDs (`local_ready_queue` in FIFO order followed by
    /// the newest `runnext` slot) so no task is ever orphaned when a thread parks in native code,
    /// exits a driver, or drops.
    /// The owner releases the local queue lock before checking tasks or publishing work.
    #[inline]
    pub(crate) fn with_drained_local_ready<R>(&self, consume: impl FnOnce(&mut [u64]) -> R) -> R {
        let count = self.local_ready_count();
        let mut newest = self.take_local_runnext();
        if count == 0 {
            return consume(newest.as_mut_slice());
        }
        let len = count + usize::from(newest.is_some());
        let mut inline = [0; 16];
        let mut heap;
        let batch = if len <= inline.len() {
            &mut inline[..len]
        } else {
            heap = vec![0; len];
            &mut heap[..]
        };
        {
            let mut q = self.sched.local_ready_queue.lock();
            let (front, back) = q.as_slices();
            batch[..front.len()].copy_from_slice(front);
            batch[front.len()..count].copy_from_slice(back);
            q.clear();
            self.sched.local_ready_count.store(0, Ordering::Relaxed);
        }
        if let Some(id) = newest {
            batch[count] = id;
        }
        consume(batch)
    }

    #[inline]
    pub(crate) fn get_ambient_task_locals(&self) -> Value {
        self.sched.ambient_task_locals.with(|v| *v)
    }

    #[inline]
    pub(crate) fn set_ambient_task_locals(&self, val: Value) {
        self.sched.ambient_task_locals.with_mut(|slot| *slot = val);
    }

    #[inline]
    pub(crate) fn ambient_deadline_ns(&self) -> i64 {
        self.sched.ambient_deadline_ns.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn set_ambient_deadline_ns(&self, ns: i64) {
        self.sched.ambient_deadline_ns.store(ns, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn ambient_cancel_node(&self) -> u64 {
        self.sched.ambient_cancel_node.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn set_ambient_cancel_node(&self, node_id: u64) {
        self.sched.ambient_cancel_node.store(node_id, Ordering::Relaxed);
    }

    pub(crate) fn push_sync_fired_callbacks(&self, ids: &[i64]) {
        if !ids.is_empty() {
            self.sched.sync_fired_callbacks.lock().extend(ids.iter().copied());
        }
    }

    #[inline]
    pub(crate) fn pop_sync_fired_callback(&self) -> Option<i64> {
        self.sched.sync_fired_callbacks.lock().pop_front()
    }

    pub(crate) fn drain_sync_fired_callbacks(&self, out: &mut Vec<i64>) {
        let mut q = self.sched.sync_fired_callbacks.lock();
        if !q.is_empty() {
            out.extend(q.drain(..));
        }
    }

    #[inline]
    pub(crate) fn struct_arena_mark(&self) -> usize {
        self.arenas.structs.with(|a| a.base())
    }

    #[inline]
    pub(crate) fn truncate_struct_arena(&self, mark: usize) {
        if self.arenas.structs.with(|a| a.base()) > mark {
            self.arenas.structs.with_mut(|a| a.truncate(mark));
            self.call_stack
                .record_struct_arena_base(super::arenas::arena_base(mark));
        }
    }
}
