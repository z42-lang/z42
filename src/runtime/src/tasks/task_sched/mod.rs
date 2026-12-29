//! Structured concurrency task scheduler (`TaskRuntime`): task records, scopes,
//! hierarchical cancellation trees, single-winner `WaitSlot` arbitration, and timers.

mod ambient;
mod blocking_pool;
mod cancel;
mod driver;
mod ready_queue;
mod scope;
mod task;
mod task_object;
mod wait;
mod timer;
mod worker_pool;
mod types;

use crate::tasks::async_cont::{push_park_sentinel, StepInput};
use crate::exec::builtin_abi::BuiltinError;
use crate::exec::outcome::ExecOutcome;
use crate::metadata::Module;
use crate::object::{ArrayObject, MonitorWaker, NativeData, ObjRef, Value};
use crate::vm::VmContext;
use anyhow::Result;
use parking_lot::Mutex;
use smallvec::SmallVec;
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering},
    Arc, Weak,
};

pub(crate) use blocking_pool::{BlockingJob, SpawnedEnvRoot};
pub(crate) use cancel::CancellationRegistry;
pub(crate) use driver::{make_canceled_exception, make_timeout_exception};
pub(crate) use task_object::read_task_field;
use task_object::write_task_field;
pub(crate) use timer::monotonic_ns;
pub(crate) use types::WaitMode;
use timer::{TimerAction, TimerDriver, TimerTarget};
use types::{
    is_terminal_status, presettled_status, ShardedTable, TaskEntry, TaskRecord, WaitKind, WaitSlot,
    PARK_PARKED, PARK_WOKEN_BEFORE_PARK, TASK_CANCELED, TASK_COMPLETED, TASK_FAULTED,
    TASK_QUEUED, TASK_SUSPENDED, WAIT_CANCELED, WAIT_READY, WAIT_TIMEOUT,
};

static NEXT_RUNTIME_UID: AtomicU64 = AtomicU64::new(1);

pub(crate) struct TaskRuntime {
    runtime_uid: u64,
    next_id: AtomicU64,
    next_local_key: AtomicI64,
    tasks: task::TaskRegistry,
    scopes: scope::ScopeRegistry,
    cancellation: CancellationRegistry,
    wait_slots: wait::WaitRegistry,
    ready: ready_queue::ReadyQueue,
    worker_pool: worker_pool::WorkerPool,
    blocking_pool: Arc<blocking_pool::BlockingPool>,
    active_spawned: AtomicUsize,
    active_detached: AtomicUsize,
    timers: Arc<TimerDriver>,
    fired_callbacks: Mutex<VecDeque<i64>>,
    has_fired_callbacks: std::sync::atomic::AtomicBool,
    self_weak: std::sync::OnceLock<Weak<TaskRuntime>>,
}

impl Default for TaskRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl TimerTarget for TaskRuntime {
    fn timers(&self) -> &Arc<TimerDriver> {
        &self.timers
    }

    fn fire_timer_action(&self, action: TimerAction) {
        match action {
            TimerAction::WinSlot {
                slot_id,
                winner,
                hint,
            } => {
                self.win_wait_slot(slot_id, winner, hint);
            }
            TimerAction::CancelNode { node_id } => {
                self.cancel_node_cascade(node_id);
            }
            TimerAction::CompleteDelayTask { task_id } => {
                self.settle_delay_task(task_id, TASK_COMPLETED);
            }
        }
    }
}

impl Drop for TaskRuntime {
    fn drop(&mut self) {
        self.worker_pool.shutdown();
        self.ready.shutdown();
        self.blocking_pool.shutdown();
        self.timers.shutdown();
    }
}

impl TaskRuntime {
    pub(crate) fn new() -> Self {
        let timers = Arc::new(TimerDriver::new());
        Self {
            runtime_uid: NEXT_RUNTIME_UID.fetch_add(1, Ordering::Relaxed),
            next_id: AtomicU64::new(1),
            next_local_key: AtomicI64::new(1),
            tasks: task::TaskRegistry::new(),
            scopes: Default::default(),
            cancellation: CancellationRegistry::with_timers(Arc::clone(&timers)),
            wait_slots: Default::default(),
            ready: Default::default(),
            worker_pool: worker_pool::WorkerPool::default(),
            blocking_pool: Arc::new(blocking_pool::BlockingPool::new()),
            active_spawned: AtomicUsize::new(0),
            active_detached: AtomicUsize::new(0),
            timers,
            fired_callbacks: Mutex::new(VecDeque::new()),
            has_fired_callbacks: std::sync::atomic::AtomicBool::new(false),
            self_weak: std::sync::OnceLock::new(),
        }
    }

    /// Bind this scheduler to its owning `VmCore` and configure M:N and blocking pool limits.
    pub(crate) fn bind_vm(
        self: &Arc<Self>,
        core: Weak<crate::vm::VmCore>,
        target_concurrency: usize,
        blocking_max_threads: usize,
    ) {
        self.ready.bind_vm_core(core.clone());
        self.worker_pool
            .bind_vm(core, Arc::downgrade(self), target_concurrency);
        self.blocking_pool.set_max_workers(blocking_max_threads);
        #[cfg(not(target_arch = "wasm32"))]
        if target_concurrency >= 2 {
            self.ready.init_worker_deques(target_concurrency.min(256));
        }
    }

    pub(crate) fn blocking_pool(&self) -> &Arc<blocking_pool::BlockingPool> {
        &self.blocking_pool
    }

    #[inline]
    pub(super) fn total_attached_workers(&self) -> usize {
        self.worker_pool.attached_workers() + self.blocking_pool.attached_workers()
    }

    pub(crate) fn should_yield(&self, exec: &crate::exec::ThreadExecState) -> bool {
        exec.cooperative_turn_due() && (exec.has_local_work() || self.ready.has_runnable_work())
    }

    pub(crate) fn schedule_local(&self, exec: &crate::exec::ThreadExecState, task_id: u64) {
        let multi = self.worker_pool.is_multi_worker();
        if self.ready.enqueue_local(exec, task_id, multi) {
            self.worker_pool.ensure_worker();
        }
    }

    /// Batch-publish any excess live local tasks to stealable/shared queues at a quantum boundary.
    #[inline]
    pub(super) fn publish_local_excess(&self, exec: &crate::exec::ThreadExecState) {
        if !self.worker_pool.is_multi_worker() || exec.local_ready_count() == 0 {
            return;
        }
        if self.ready.publish_local_batch(exec, |id| {
            self.tasks
                .with(id, |r| !is_terminal_status(r.status))
                .unwrap_or(false)
        }) {
            self.worker_pool.ensure_worker();
        }
    }

    pub(crate) fn flush_thread_ready(&self, exec: &crate::exec::ThreadExecState) {
        let mut leaked_cbs = Vec::new();
        exec.drain_sync_fired_callbacks(&mut leaked_cbs);
        if !leaked_cbs.is_empty() {
            let mut q = self.fired_callbacks.lock();
            q.extend(leaked_cbs);
            self.has_fired_callbacks.store(true, Ordering::Release);
            drop(q);
            self.ready.publish(None);
        }
        if self.ready.flush_local(exec) {
            self.worker_pool.ensure_worker();
        }
    }

    pub(crate) fn on_mutator_park_enter(&self, exec: &crate::exec::ThreadExecState) {
        if self.ready.flush_local(exec) {
            self.worker_pool.ensure_worker();
        }
        if exec.is_pool_worker()
            && !exec.is_scheduler_idle_park()
            && exec.try_enter_worker_blocking()
        {
            self.worker_pool.on_worker_blocking_enter();
        }
    }

    pub(crate) fn on_mutator_park_exit(&self, exec: &crate::exec::ThreadExecState) {
        if exec.try_exit_worker_blocking() {
            self.worker_pool.on_worker_blocking_exit();
        }
    }

    /// Wake warm-parked async and blocking workers when a non-worker VmContext detaches so the
    /// last user context drop releases VmCore immediately without waiting for grace timers.
    pub(crate) fn on_user_context_detached(&self, core: &crate::vm::VmCore) {
        let attached = self.total_attached_workers();
        if attached > 0 && core.threads().registered_context_count() <= attached {
            self.ready.notify_all_workers();
            self.blocking_pool.notify_all_workers();
        }
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn timer_driver(&self) -> &Arc<TimerDriver> { &self.timers }

    pub(crate) fn diagnostic_counts(&self) -> [Option<usize>; 4] {
        [self.tasks.diagnostic_len(), self.scopes.diagnostic_len(),
         self.cancellation.diagnostic_len(), self.wait_slots.diagnostic_len()]
    }

    /// Format a non-blocking human-readable task scheduler dump for `Z42_TASK_DUMP`.
    pub(crate) fn format_task_dump(&self) -> String {
        use std::fmt::Write;
        let [records, scopes, nodes, slots] = self.diagnostic_counts();
        let detached = self.active_detached.load(Ordering::Acquire);
        let opt = |v: Option<usize>| match v {
            Some(n) => n.to_string(),
            None => "busy".to_string(),
        };
        let mut out = String::new();
        let _ = writeln!(out, "--- z42 task runtime dump ---");
        let _ = writeln!(out, "task_records:    {}", opt(records));
        let _ = writeln!(out, "active_detached: {detached}");
        let _ = writeln!(out, "task_scopes:     {}", opt(scopes));
        let _ = writeln!(out, "cancel_nodes:    {}", opt(nodes));
        let _ = writeln!(out, "wait_slots:      {}", opt(slots));
        let _ = write!(out, "---");
        out
    }

    pub(crate) fn cancellation(&self) -> &CancellationRegistry {
        &self.cancellation
    }

    #[cfg(test)]
    pub(crate) fn new_cancel_node(&self, parent_id: u64) -> u64 {
        let id = self.alloc_id();
        // Publish the node before its incoming edge: a concurrent parent may follow it.
        self.cancellation.insert(id, parent_id);
        self.link_cancel_child(parent_id, id);
        id
    }

    pub(crate) fn new_cancel_node_for(
        &self,
        exec: &crate::exec::ThreadExecState,
        parent_id: u64,
    ) -> u64 {
        let id = self.alloc_id_for(exec);
        self.cancellation.insert(id, parent_id);
        self.link_cancel_child(parent_id, id);
        id
    }

    fn link_cancel_child(&self, parent_id: u64, child_id: u64) {
        if self.cancellation.link_child(parent_id, child_id) {
            self.cancel_node_cascade(child_id);
        }
    }

    pub(crate) fn cancel_node_cascade(&self, root_node_id: u64) -> Vec<i64> {
        let work = self.cancellation.cascade(root_node_id);
        self.deliver_cancellation_with(None, work)
    }

    /// Synchronous cancellation initiated by a mutator thread that will immediately call
    /// `Cancellation.DrainFiredCallbacks()` before returning. Routing callbacks to the
    /// caller's thread-local queue prevents worker threads from stealing them mid-cancel.
    pub(crate) fn cancel_node_cascade_sync(
        &self,
        exec: &crate::exec::ThreadExecState,
        root_node_id: u64,
    ) -> Vec<i64> {
        let work = self.cancellation.cascade(root_node_id);
        self.deliver_cancellation_with(Some(exec), work)
    }

    #[cfg(test)]
    fn deliver_cancellation(&self, work: cancel::Cascade) -> Vec<i64> {
        self.deliver_cancellation_with(None, work)
    }

    fn deliver_cancellation_with(
        &self,
        sync_caller: Option<&crate::exec::ThreadExecState>,
        work: cancel::Cascade,
    ) -> Vec<i64> {
        // Publish callbacks before waking tasks. Release the queue lock before re-entry.
        let has_cbs = !work.callbacks.is_empty();
        if has_cbs {
            if let Some(exec) = sync_caller {
                exec.push_sync_fired_callbacks(&work.callbacks);
            } else {
                let mut q = self.fired_callbacks.lock();
                q.extend(work.callbacks.iter().copied());
                self.has_fired_callbacks.store(true, Ordering::Release);
            }
        }
        for timer_id in work.timers {
            self.timers.cancel(timer_id);
        }
        for slot_id in work.slots {
            self.win_wait_slot_from(sync_caller, slot_id, WAIT_CANCELED, 0);
        }
        if has_cbs && sync_caller.is_none() {
            self.ready.publish(None);
        }
        self.cancellation.reclaim_retired(work.retired);
        work.callbacks
    }

    /// Pop one queued managed cancellation callback ID (`0` when empty).
    pub(crate) fn pop_fired_callback(&self) -> i64 {
        let mut q = self.fired_callbacks.lock();
        let next = q.pop_front().unwrap_or(0);
        if q.is_empty() {
            self.has_fired_callbacks.store(false, Ordering::Release);
        }
        next
    }

    /// Pop caller-local synchronous callbacks first, then shared asynchronous callbacks.
    pub(crate) fn pop_fired_callback_for(&self, exec: &crate::exec::ThreadExecState) -> i64 {
        if let Some(id) = exec.pop_sync_fired_callback() {
            return id;
        }
        self.pop_fired_callback()
    }

    #[inline]
    pub(super) fn has_pending_callbacks(&self) -> bool {
        self.has_fired_callbacks.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn alloc_id_for(&self, exec: &crate::exec::ThreadExecState) -> u64 {
        exec.take_batched_sched_id(self.runtime_uid, |batch| {
            self.next_id.fetch_add(batch, Ordering::Relaxed)
        })
    }

    #[inline]
    pub(crate) fn alloc_local_key(&self) -> i64 {
        self.next_local_key.fetch_add(1, Ordering::Relaxed)
    }

    // ── Ambient / Current Task Context ───────────────────────────────────────

    /// A shield masks cancellation and deadline, never the identity of the waiter.
    fn wait_context(&self, exec: &crate::exec::ThreadExecState) -> (u64, u64, i64) {
        let id = exec.current_task_id();
        if exec.is_cancel_shielded() {
            return (id, 0, 0);
        }
        if id == 0 {
            return (id, exec.ambient_cancel_node(), exec.ambient_deadline_ns());
        }
        self.tasks.with(id, |task| (id, task.active_cancel_node_id, task.deadline_ns))
            .unwrap_or((id, 0, 0))
    }

    // ── Task Spawn / Promise / Cancel / Status ───────────────────────────────

    pub(crate) fn spawn_task(
        self: &Arc<Self>,
        heap: &crate::gc::Heap,
        exec: &crate::exec::ThreadExecState,
        task_val: &Value,
        scope_id: u64,
        callable: &Value,
        detached: bool,
    ) -> Result<i64, BuiltinError> {
        let _ = self.self_weak.set(Arc::downgrade(self));
        let Value::Object(task_obj) = task_val else {
            return Err(BuiltinError::Argument(
                "__task_spawn: expected Task object".to_string(),
            ));
        };
        let (fn_id, args_root) = match callable {
            Value::FuncRef(fid) => (fid.0, None),
            Value::Closure(c) => {
                let data = crate::object::closure_data_of(c);
                let env = data.env;
                let frozen = if env.borrow().is_frozen() {
                    Value::Array(env)
                } else {
                    let len = env.borrow().len();
                    // Keep snapshot semantics. Only read frozen captures during initialization.
                    ArrayObject::alloc_frozen_from(heap, len, |i| env.borrow().get_boxed(i))
                };
                (data.fn_id.0, Some(heap.pin_persistent_root(frozen)))
            }
            other => {
                return Err(BuiltinError::Argument(format!(
                    "__task_spawn: expected async callable, got {other:?}"
                )))
            }
        };

        let task_id = self.alloc_id_for(exec);
        write_task_field(heap, task_obj, "_id", &Value::I64(task_id as i64));

        let parent_cancel = if scope_id != 0 {
            self.scopes.cancel_node(scope_id)
                .unwrap_or_else(|| self.ensure_current_cancel_node(exec))
        } else if detached {
            0
        } else {
            self.ensure_current_cancel_node(exec)
        };
        let cancel_node_id = if parent_cancel != 0 {
            self.new_cancel_node_for(exec, parent_cancel)
        } else {
            0
        };
        let cancel_requested = cancel_node_id != 0 && self.cancellation.is_canceled(cancel_node_id);
        let deadline_ns = if detached {
            0
        } else {
            self.current_deadline_ns(exec)
        };

        if scope_id != 0 {
            if !self.scopes.attach_child(scope_id) {
                if cancel_node_id != 0 {
                    self.cancellation.release_owner(cancel_node_id);
                }
                if let Some(h) = args_root {
                    heap.unpin_root(h);
                }
                return Err(BuiltinError::Exception {
                    class: "Std.ObjectDisposedException",
                    message: "Cannot spawn onto a disposed or closing TaskScope.".to_string(),
                });
            }
        }

        self.active_spawned.fetch_add(1, Ordering::AcqRel);
        if detached {
            self.active_detached.fetch_add(1, Ordering::AcqRel);
        }

        let task_obj_root = Some(heap.pin_persistent_root(Value::Object(ObjRef::clone(task_obj))));
        self.tasks.insert(
            task_id,
            TaskRecord {
                scope_id,
                cancel_node_id,
                active_cancel_node_id: cancel_node_id,
                deadline_ns,
                status: TASK_QUEUED,
                completion_order: 0,
                detached,
                exception_observed: false,
                // Spawned tasks retire immediately on success (inlining PRESETTLED_SUCCEEDED_ID
                // onto Task._id) or register a finalizer lazily only on unscoped fault/cancel.
                handle_collected: true,
                cancel_requested,
                completing: false,
                task_obj_root,
                entry: TaskEntry::InitialCallable { fn_id, args_root },
                waiters: SmallVec::new(),
                streams: Vec::new(),
            },
        );

        self.schedule_local(exec, task_id);
        Ok(task_id as i64)
    }

    /// Native timer-backed `Task.Delay(millis)` without allocating a closure, continuation,
    /// or worker quantum. Returns `false` when an ambient cancellation/deadline requires
    /// full task-context inheritance.
    pub(crate) fn delay_task(
        self: &Arc<Self>,
        heap: &crate::gc::Heap,
        exec: &crate::exec::ThreadExecState,
        task_val: &Value,
        millis: i64,
    ) -> Result<bool, BuiltinError> {
        if self.current_cancel_node(exec) != 0 || self.current_deadline_ns(exec) != 0 {
            return Ok(false);
        }
        let Value::Object(task_obj) = task_val else {
            return Err(BuiltinError::Argument(
                "__task_delay_task: expected Task object".to_string(),
            ));
        };
        let task_id = self.alloc_id_for(exec);
        write_task_field(heap, task_obj, "_id", &Value::I64(task_id as i64));

        self.tasks.insert(
            task_id,
            TaskRecord {
                scope_id: 0,
                cancel_node_id: 0,
                active_cancel_node_id: 0,
                deadline_ns: 0,
                status: TASK_SUSPENDED,
                completion_order: 0,
                detached: false,
                exception_observed: false,
                handle_collected: true,
                cancel_requested: false,
                completing: false,
                task_obj_root: None,
                entry: TaskEntry::DelayTimer { timer_id: 0 },
                waiters: SmallVec::new(),
                streams: Vec::new(),
            },
        );
        let deadline_ns = monotonic_ns().saturating_add(millis.saturating_mul(1_000_000));
        let timer_id = self.schedule_timer(deadline_ns, TimerAction::CompleteDelayTask { task_id });
        if timer_id == 0 {
            self.settle_delay_task(task_id, TASK_COMPLETED);
            write_task_field(heap, task_obj, "_id", &Value::I64(types::PRESETTLED_SUCCEEDED_ID as i64));
            return Ok(true);
        }
        if !self.tasks.attach_delay_timer(task_id, timer_id) {
            self.timers.cancel(timer_id);
        }
        Ok(true)
    }

    pub(crate) fn promise_new(
        self: &Arc<Self>,
        heap: &crate::gc::Heap,
        task_val: &Value,
        worker_owned: bool,
    ) -> Result<i64, BuiltinError> {
        let _ = self.self_weak.set(Arc::downgrade(self));
        let Value::Object(task_obj) = task_val else {
            return Err(BuiltinError::Argument(
                "__task_promise_new: expected Task object".to_string(),
            ));
        };
        let task_id = self.alloc_id();
        write_task_field(heap, task_obj, "_id", &Value::I64(task_id as i64));
        let task_obj_root = worker_owned.then(|| heap.pin_persistent_root(*task_val));
        self.tasks.insert(
            task_id,
            TaskRecord {
                scope_id: 0,
                cancel_node_id: 0,
                active_cancel_node_id: 0,
                deadline_ns: 0,
                status: TASK_SUSPENDED,
                completion_order: 0,
                detached: false,
                exception_observed: false,
                handle_collected: false,
                cancel_requested: false,
                completing: false,
                task_obj_root,
                entry: TaskEntry::Promise,
                waiters: SmallVec::new(),
                streams: Vec::new(),
            },
        );
        self.track_task_handle(heap, task_val, task_id);
        Ok(task_id as i64)
    }

    /// Create a worker-owned promise backing `Task.Blocking` that inherits the caller's
    /// cancellation subtree, deadline, and `TaskLocal` snapshot.
    pub(crate) fn promise_new_blocking(
        self: &Arc<Self>,
        heap: &crate::gc::Heap,
        exec: &crate::exec::ThreadExecState,
        task_val: &Value,
    ) -> Result<u64, BuiltinError> {
        let _ = self.self_weak.set(Arc::downgrade(self));
        let Value::Object(task_obj) = task_val else {
            return Err(BuiltinError::Argument(
                "__task_run_blocking: expected Task object".to_string(),
            ));
        };
        let task_id = self.alloc_id_for(exec);
        write_task_field(heap, task_obj, "_id", &Value::I64(task_id as i64));

        let locals = self.get_current_locals(exec, heap);
        if !matches!(locals, Value::Null) {
            write_task_field(heap, task_obj, "_locals", &locals);
        }

        let parent_cancel = self.ensure_current_cancel_node(exec);
        let cancel_node_id = if parent_cancel != 0 {
            self.new_cancel_node_for(exec, parent_cancel)
        } else {
            0
        };
        let cancel_requested = cancel_node_id != 0 && self.cancellation.is_canceled(cancel_node_id);
        let deadline_ns = self.current_deadline_ns(exec);

        let task_obj_root = Some(heap.pin_persistent_root(*task_val));
        self.tasks.insert(
            task_id,
            TaskRecord {
                scope_id: 0,
                cancel_node_id,
                active_cancel_node_id: cancel_node_id,
                deadline_ns,
                status: TASK_QUEUED,
                completion_order: 0,
                detached: false,
                exception_observed: false,
                handle_collected: true,
                cancel_requested,
                completing: false,
                task_obj_root,
                entry: TaskEntry::Promise,
                waiters: SmallVec::new(),
                streams: Vec::new(),
            },
        );
        Ok(task_id)
    }

    pub(crate) fn abandon_worker_promise(&self, heap: &crate::gc::Heap, task_id: u64) {
        if let Some((root, cancel_node_id)) = self.tasks.abandon_worker(task_id) {
            if cancel_node_id != 0 {
                self.cancellation.release_owner(cancel_node_id);
            }
            if let Some(root) = root {
                heap.unpin_root(root);
            }
        }
    }

    fn track_task_handle(self: &Arc<Self>, heap: &crate::gc::Heap, task: &Value, id: u64) {
        let runtime = Arc::downgrade(self);
        heap.register_finalizer(task, Arc::new(move || {
            if let Some(runtime) = runtime.upgrade() {
                runtime.tasks.handle_collected(id);
            }
        }));
    }

    pub(crate) fn promise_complete(
        &self,
        ctx: &VmContext,
        module: &Module,
        task_id: u64,
        managed_target: Option<&ObjRef>,
        mode: i64,
        payload: &Value,
    ) -> Result<bool, BuiltinError> {
        if mode == 1 && matches!(payload, Value::Null) {
            return Err(BuiltinError::Exception {
                class: "Std.ArgumentNullException",
                message: "TrySetException requires a non-null Exception.".to_string(),
            });
        }
        let mut pins = ctx.exec().scoped_roots();
        pins.pin(*payload);
        let (target_status, val_to_write) = match mode {
            0 => (TASK_COMPLETED, *payload),
            1 => (TASK_FAULTED, *payload),
            2 => {
                let exc = make_canceled_exception(ctx, module);
                pins.pin(exc);
                (TASK_CANCELED, exc)
            }
            _ => return Ok(false),
        };
        // Claim -> write field -> publish terminal status. Publishing first let another thread
        // observe `Succeeded` while `_result` was still unwritten (`RunBlocking` completes from
        // a worker thread and lost its value this way).
        let Some(claim) = self.tasks.claim(task_id, true) else {
            return Ok(false);
        };
        let target = managed_target.copied().or_else(|| {
            match claim.root.and_then(|root| ctx.heap().read_root(root)) {
                Some(Value::Object(task)) => Some(task),
                _ => None,
            }
        });
        let Some(target) = target else {
            return Err(BuiltinError::Internal("promise completion has no live task handle".into()));
        };
        Ok(self.publish_completion(ctx.heap(), Some(ctx.exec()), claim, Some(target), target_status, val_to_write))
    }

    /// Direct timer-driven settlement for `TaskEntry::DelayTimer` (no Heap access or worker quantum).
    fn settle_delay_task(&self, task_id: u64, status: u8) {
        let Some(claim) = self.tasks.claim(task_id, false) else {
            return;
        };
        let Some(task::Published { waiters, streams, .. }) = claim.publish(status) else {
            return;
        };
        for slot_id in streams {
            self.win_wait_slot_from(None, slot_id, WAIT_READY, 0);
        }
        for (slot_id, hint) in waiters {
            self.notify_task_waiter_from(None, slot_id, hint, status);
        }
    }

    /// The single winner writes the managed payload before publishing terminal status.
    /// No task shard remains locked during heap access or delivery to waiters.
    fn publish_completion(
        &self,
        heap: &crate::gc::Heap,
        caller: Option<&crate::exec::ThreadExecState>,
        claim: task::Claim<'_>,
        target: Option<ObjRef>,
        status: u8,
        payload: Value,
    ) -> bool {
        let task_id = claim.id;
        let retiring_on_success = status == TASK_COMPLETED
            && self.tasks.with(task_id, |r| r.handle_collected).unwrap_or(false);
        if let Some(ref target) = target {
            let field = if status == TASK_COMPLETED { "_result" } else { "_exception" };
            write_task_field(heap, target, field, &payload);
            if retiring_on_success {
                write_task_field(heap, target, "_id", &Value::I64(types::PRESETTLED_SUCCEEDED_ID as i64));
            }
        }
        // Cold path: fault/cancel on a finalizer-free task attaches a GC finalizer lazily so
        // exact status and first-observer tracking stay intact until handle collection.
        if status != TASK_COMPLETED && self.tasks.mark_needs_finalizer(task_id) {
            if let (Some(target_ref), Some(rt_arc)) =
                (target.as_ref(), self.self_weak.get().and_then(Weak::upgrade))
            {
                rt_arc.track_task_handle(heap, &Value::Object(ObjRef::clone(target_ref)), task_id);
            }
        }
        let Some(task::Published { root, waiters, streams, scope_id, detached, is_promise, cancel_node_id }) = claim.publish(status) else {
            return false;
        };
        if cancel_node_id != 0 {
            self.cancellation.release_owner(cancel_node_id);
        }
        if !is_promise {
            self.active_spawned.fetch_sub(1, Ordering::AcqRel);
        }
        if detached {
            self.active_detached.fetch_sub(1, Ordering::AcqRel);
        }
        for slot_id in streams {
            self.win_wait_slot_from(caller, slot_id, WAIT_READY, 0);
        }
        for (slot_id, hint) in waiters {
            self.notify_task_waiter_from(caller, slot_id, hint, status);
        }
        if scope_id != 0 {
            let fault = if status == TASK_COMPLETED { Value::Null } else { payload };
            self.on_scope_child_settled(heap, scope_id, task_id, status, fault);
        }
        if let Some(root) = root {
            heap.unpin_root(root);
        }
        true
    }

    pub(crate) fn cancel_single_task(&self, task_id: u64) {
        let (nid, parked_slot, delay_timer) = self.tasks.request_cancel(task_id);
        if delay_timer != 0 {
            self.timers.cancel(delay_timer);
            self.settle_delay_task(task_id, TASK_CANCELED);
            return;
        }
        if nid != 0 {
            self.cancel_node_cascade(nid);
        } else if parked_slot != 0 {
            self.win_wait_slot(parked_slot, WAIT_CANCELED, 0);
        }
    }

    pub(crate) fn cancel_task_obj(
        &self,
        heap: &crate::gc::Heap,
        exec: &crate::exec::ThreadExecState,
        task_val: &Value,
    ) {
        let Ok((target, task_id)) = Self::extract_task(task_val) else {
            return;
        };
        if task_id == 0 || presettled_status(task_id).is_some() {
            return;
        }
        let (nid, parked_slot, delay_timer) = self.tasks.request_cancel(task_id);
        if delay_timer != 0 {
            self.timers.cancel(delay_timer);
            write_task_field(heap, &target, "_id", &Value::I64(types::PRESETTLED_CANCELED_ID as i64));
            self.settle_delay_task(task_id, TASK_CANCELED);
            return;
        }
        if nid != 0 {
            self.cancel_node_cascade_sync(exec, nid);
        } else if parked_slot != 0 {
            self.win_wait_slot_from(Some(exec), parked_slot, WAIT_CANCELED, 0);
        }
    }

    pub(crate) fn cancel_single_task_sync(
        &self,
        exec: &crate::exec::ThreadExecState,
        task_id: u64,
    ) {
        let (nid, parked_slot, delay_timer) = self.tasks.request_cancel(task_id);
        if delay_timer != 0 {
            self.timers.cancel(delay_timer);
            self.settle_delay_task(task_id, TASK_CANCELED);
            return;
        }
        if nid != 0 {
            self.cancel_node_cascade_sync(exec, nid);
        } else if parked_slot != 0 {
            self.win_wait_slot_from(Some(exec), parked_slot, WAIT_CANCELED, 0);
        }
    }

    pub(crate) fn task_status(&self, task_id: u64) -> i32 {
        self.tasks.status_of(task_id) as i32
    }

    pub(crate) fn mark_task_executing(&self, task_id: u64) {
        self.tasks.mark_executing(task_id);
    }

    pub(crate) fn mark_task_observed(&self, task_id: u64) {
        self.tasks.observe(task_id);
    }

    pub(crate) fn schedule_cancel_after(self: &Arc<Self>, node_id: u64, millis: i64) {
        if node_id == 0 {
            return;
        }
        if millis <= 0 {
            self.cancel_node_cascade(node_id);
            return;
        }
        let dl = monotonic_ns().saturating_add(millis.saturating_mul(1_000_000));
        let timer_id = self.schedule_timer(dl, TimerAction::CancelNode { node_id });
        if timer_id != 0 && !self.cancellation.attach_timer(node_id, timer_id) {
            self.timers.cancel(timer_id);
        }
    }

    pub(crate) fn link_cancel_parent(
        &self,
        exec: &crate::exec::ThreadExecState,
        parent_id: u64,
        child_id: u64,
    ) {
        if self.cancellation.link_linked_parent(parent_id, child_id) {
            self.cancel_node_cascade_sync(exec, child_id);
        }
    }

    pub(crate) fn dispose_cancel_source(&self, node_id: u64) {
        self.cancellation.detach_linked_parents_and_timers(node_id);
    }
}

/// The caller still owns this wait slot: it never reached the scheduler's park step.
#[cold]
pub(crate) fn abandon_wait_slot(ctx: &VmContext, slot: u64) {
    if slot != 0 {
        drop(ctx.core().exec().task_runtime.retire_wait(ctx.heap(), slot));
    }
}

/// The caller still owns this chain: it never reached the scheduler's park step.
#[cold]
pub(crate) fn abandon_wait(ctx: &VmContext, head: ObjRef) {
    if let Ok((slot, _)) = crate::tasks::async_cont::peel_park_sentinel(head) {
        abandon_wait_slot(ctx, slot);
    }
}

/// Entry-point bridge delegated from `async_cont::block_on_continuation`.
pub(crate) fn drive_root_continuation(ctx: &VmContext, module: &Module) -> Result<ExecOutcome> {
    ctx.core()
        .exec()
        .task_runtime
        .drive_root_continuation(ctx, module)
}

#[cfg(test)]
#[path = "task_sched_tests.rs"]
mod task_sched_tests;
