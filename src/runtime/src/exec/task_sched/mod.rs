//! Structured concurrency task scheduler (`TaskRuntime`): task records, scopes,
//! hierarchical cancellation trees, single-winner `WaitSlot` arbitration, and timers.

mod cancel;
mod driver;
mod scope;
mod task_object;
mod wait;
mod timer;
pub(crate) mod types;

use crate::exec::async_cont::{push_park_sentinel, StepInput};
use crate::exec::builtin_abi::BuiltinError;
use crate::exec::outcome::ExecOutcome;
use crate::metadata::Module;
use crate::object::{ArrayObj, MonitorWaker, NativeData, ObjRef, Value};
use crate::vm::VmContext;
use anyhow::Result;
use parking_lot::{Condvar, Mutex};
use smallvec::SmallVec;
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering},
    Arc, Weak,
};

pub(crate) use cancel::CancellationRegistry;
pub(crate) use driver::{
    is_operation_canceled_exception, make_canceled_exception, make_timeout_exception,
    stitch_awaiter_stack_trace,
};
pub(crate) use task_object::read_task_field;
use task_object::write_task_field;
pub(crate) use timer::monotonic_ns;
use timer::{TimerAction, TimerDriver, TimerTarget};
use types::{
    is_terminal_status, ScopeRecord, ShardedTable, TaskEntry, TaskRecord, WaitKind, WaitSlot,
    PARK_PARKED, PARK_WOKEN_BEFORE_PARK, TASK_CANCELED, TASK_COMPLETED, TASK_FAULTED,
    TASK_RUNNING, WAIT_CANCELED, WAIT_READY, WAIT_TIMEOUT,
};

pub(crate) struct TaskRuntime {
    next_id: AtomicU64,
    next_completion: AtomicU64,
    next_local_key: AtomicI64,
    tasks: ShardedTable<TaskRecord>,
    scopes: ShardedTable<ScopeRecord>,
    cancellation: CancellationRegistry,
    wait_slots: ShardedTable<WaitSlot>,
    global_ready: Mutex<VecDeque<u64>>,
    active_detached: AtomicUsize,
    timers: Arc<TimerDriver>,
    driver_lock: Mutex<()>,
    driver_cv: Condvar,
    fired_callbacks: Mutex<VecDeque<i64>>,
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
        }
    }
}

impl Drop for TaskRuntime {
    fn drop(&mut self) {
        self.timers.shutdown();
    }
}

#[inline]
fn min_nonzero_deadline(a: i64, b: i64) -> i64 {
    match (a > 0, b > 0) {
        (true, true) => a.min(b),
        (true, false) => a,
        (false, true) => b,
        (false, false) => 0,
    }
}

impl TaskRuntime {
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            next_completion: AtomicU64::new(1),
            next_local_key: AtomicI64::new(1),
            tasks: ShardedTable::new(),
            scopes: ShardedTable::new(),
            cancellation: Default::default(),
            wait_slots: ShardedTable::new(),
            global_ready: Mutex::new(VecDeque::new()),
            active_detached: AtomicUsize::new(0),
            timers: Arc::new(TimerDriver::new()),
            driver_lock: Mutex::new(()),
            driver_cv: Condvar::new(),
            fired_callbacks: Mutex::new(VecDeque::new()),
        }
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn timer_driver(&self) -> &Arc<TimerDriver> { &self.timers }

    pub(crate) fn diagnostic_counts(&self) -> [Option<usize>; 4] {
        [self.tasks.diagnostic_len(), self.scopes.diagnostic_len(),
         self.cancellation.diagnostic_len(), self.wait_slots.diagnostic_len()]
    }

    pub(crate) fn cancellation(&self) -> &CancellationRegistry {
        &self.cancellation
    }

    pub(crate) fn new_cancel_node(&self, parent_id: u64) -> u64 {
        let id = self.alloc_id();
        // Publish the node before its incoming edge: a concurrent parent may follow it.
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
        self.deliver_cancellation(work)
    }

    fn deliver_cancellation(&self, work: cancel::Cascade) -> Vec<i64> {
        // Publish callbacks before waking tasks. Release the queue lock before re-entry.
        if !work.callbacks.is_empty() {
            self.fired_callbacks.lock().extend(work.callbacks.iter().copied());
        }
        for slot_id in work.slots {
            self.win_wait_slot(slot_id, WAIT_CANCELED, 0);
        }
        self.cancellation.reclaim_retired(work.retired);
        work.callbacks
    }

    /// Pop one queued managed cancellation callback ID (`0` when empty).
    pub(crate) fn pop_fired_callback(&self) -> i64 {
        self.fired_callbacks.lock().pop_front().unwrap_or(0)
    }

    #[inline]
    pub(crate) fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn alloc_local_key(&self) -> i64 {
        self.next_local_key.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn enqueue_global(&self, task_id: u64) {
        self.global_ready.lock().push_back(task_id);
        self.driver_cv.notify_one();
    }

    // ── Ambient / Current Task Context ───────────────────────────────────────

    pub(crate) fn current_cancel_node(&self, ctx: &VmContext) -> u64 {
        let tid = ctx.exec().current_task_id();
        if tid != 0 {
            return self.tasks.with(tid, |r| r.active_cancel_node_id).unwrap_or(0);
        }
        ctx.exec().ambient_cancel_node()
    }

    pub(crate) fn current_deadline_ns(&self, ctx: &VmContext) -> i64 {
        let tid = ctx.exec().current_task_id();
        if tid != 0 {
            return self.tasks.with(tid, |r| r.deadline_ns).unwrap_or(0);
        }
        ctx.exec().ambient_deadline_ns()
    }

    pub(crate) fn is_current_canceled(&self, ctx: &VmContext) -> bool {
        if ctx.exec().is_cancel_shielded() {
            return false;
        }
        let nid = self.current_cancel_node(ctx);
        if self.cancellation.is_canceled(nid) {
            return true;
        }
        let tid = ctx.exec().current_task_id();
        tid != 0
            && self
                .tasks
                .with(tid, |r| r.cancel_requested)
                .unwrap_or(false)
    }

    pub(crate) fn is_current_timed_out(&self, ctx: &VmContext) -> bool {
        if ctx.exec().is_cancel_shielded() {
            return false;
        }
        let dl = self.current_deadline_ns(ctx);
        dl > 0 && monotonic_ns() >= dl
    }

    pub(crate) fn get_current_locals(&self, ctx: &VmContext) -> Value {
        let tid = ctx.exec().current_task_id();
        if tid != 0 {
            let root_opt = self.tasks.with(tid, |r| r.task_obj_root).flatten();
            if let Some(Value::Object(obj)) = root_opt.and_then(|h| ctx.heap().read_root(h)) {
                return read_task_field(&obj, "_locals");
            }
        }
        ctx.exec().get_ambient_task_locals()
    }

    pub(crate) fn set_current_locals(&self, ctx: &VmContext, val: Value) {
        let tid = ctx.exec().current_task_id();
        if tid != 0 {
            let root_opt = self.tasks.with(tid, |r| r.task_obj_root).flatten();
            if let Some(Value::Object(obj)) = root_opt.and_then(|h| ctx.heap().read_root(h)) {
                write_task_field(ctx.heap(), &obj, "_locals", &val);
                return;
            }
        }
        ctx.exec().set_ambient_task_locals(val);
    }

    pub(crate) fn push_deadline(&self, ctx: &VmContext, millis: i64) -> i64 {
        let new_dl = if millis <= 0 {
            monotonic_ns()
        } else {
            monotonic_ns().saturating_add(millis.saturating_mul(1_000_000))
        };
        let tid = ctx.exec().current_task_id();
        if tid != 0 {
            if let Some(prev) = self.tasks.with_mut(tid, |r| {
                let prev = r.deadline_ns;
                r.deadline_ns = min_nonzero_deadline(prev, new_dl);
                prev
            }) {
                return prev;
            }
        }
        let prev = ctx.exec().ambient_deadline_ns();
        ctx.exec()
            .set_ambient_deadline_ns(min_nonzero_deadline(prev, new_dl));
        prev
    }

    pub(crate) fn restore_deadline(&self, ctx: &VmContext, prev_deadline_ns: i64) {
        let tid = ctx.exec().current_task_id();
        if tid != 0 {
            let updated = self.tasks.with_mut(tid, |r| {
                r.deadline_ns = prev_deadline_ns;
            });
            if updated.is_some() {
                return;
            }
        }
        ctx.exec().set_ambient_deadline_ns(prev_deadline_ns);
    }

    pub(crate) fn bind_cancel_enter(&self, ctx: &VmContext, source_node_id: u64) -> (u64, u64) {
        let prev_node = self.current_cancel_node(ctx);
        let bound_node = self.new_cancel_node(prev_node);
        if source_node_id != prev_node {
            self.link_cancel_child(source_node_id, bound_node);
        }
        let tid = ctx.exec().current_task_id();
        if tid != 0 {
            let updated = self.tasks.with_mut(tid, |r| {
                r.active_cancel_node_id = bound_node;
            });
            if updated.is_some() {
                return (prev_node, bound_node);
            }
        }
        ctx.exec().set_ambient_cancel_node(bound_node);
        (prev_node, bound_node)
    }

    pub(crate) fn bind_cancel_exit(
        &self,
        ctx: &VmContext,
        prev_node: u64,
        source_node_id: u64,
        bound_node: u64,
    ) {
        self.cancellation.detach_parent(bound_node);
        if source_node_id != prev_node {
            self.cancellation.unlink(source_node_id, bound_node);
        }
        let tid = ctx.exec().current_task_id();
        let restored = tid != 0
            && self
                .tasks
                .with_mut(tid, |r| r.active_cancel_node_id = prev_node)
                .is_some();
        if !restored {
            ctx.exec().set_ambient_cancel_node(prev_node);
        }
        self.cancellation.release_owner(bound_node);
    }

    // ── Task Spawn / Promise / Cancel / Status ───────────────────────────────

    pub(crate) fn spawn_task(
        self: &Arc<Self>,
        ctx: &VmContext,
        task_val: &Value,
        scope_id: u64,
        callable: &Value,
        detached: bool,
    ) -> Result<i64, BuiltinError> {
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
                let len = env.borrow().len();
                // Keep snapshot semantics. Only read frozen captures during initialization.
                let frozen = ArrayObj::alloc_frozen_from(ctx.heap(), len, |i| env.borrow().get_boxed(i));
                (data.fn_id.0, Some(ctx.heap().pin_persistent_root(frozen)))
            }
            other => {
                return Err(BuiltinError::Argument(format!(
                    "__task_spawn: expected async callable, got {other:?}"
                )))
            }
        };

        let task_id = self.alloc_id();
        write_task_field(ctx.heap(), task_obj, "_id", &Value::I64(task_id as i64));

        let parent_cancel = if scope_id != 0 {
            self.scope_cancel_node(scope_id)
                .unwrap_or_else(|| self.current_cancel_node(ctx))
        } else if detached {
            0
        } else {
            self.current_cancel_node(ctx)
        };
        let cancel_node_id = self.new_cancel_node(parent_cancel);
        let cancel_requested = self.cancellation.is_canceled(cancel_node_id);
        let deadline_ns = if detached {
            0
        } else {
            self.current_deadline_ns(ctx)
        };

        if scope_id != 0 {
            if !self.attach_child(scope_id, task_id) {
                self.cancellation.release_owner(cancel_node_id);
                if let Some(h) = args_root {
                    ctx.heap().unpin_root(h);
                }
                return Err(BuiltinError::Exception {
                    class: "Std.ObjectDisposedException",
                    message: "Cannot spawn onto a disposed or closing TaskScope.".to_string(),
                });
            }
        }

        if detached {
            self.active_detached.fetch_add(1, Ordering::AcqRel);
        }

        let task_obj_root = Some(ctx.heap().pin_persistent_root(Value::Object(ObjRef::clone(task_obj))));
        self.tasks.insert(
            task_id,
            TaskRecord {
                scope_id,
                cancel_node_id,
                active_cancel_node_id: cancel_node_id,
                deadline_ns,
                status: TASK_RUNNING,
                completion_order: 0,
                detached,
                exception_observed: false,
                handle_collected: false,
                cancel_requested,
                completing: false,
                task_obj_root,
                entry: TaskEntry::InitialCallable { fn_id, args_root },
                waiters: SmallVec::new(),
            },
        );
        self.track_task_handle(ctx, task_val, task_id);

        // Queued Start: push onto worker-local ready queue without preempting caller!
        ctx.exec().push_local_ready(task_id);
        Ok(task_id as i64)
    }

    pub(crate) fn promise_new(
        self: &Arc<Self>,
        ctx: &VmContext,
        task_val: &Value,
        worker_owned: bool,
    ) -> Result<i64, BuiltinError> {
        let Value::Object(task_obj) = task_val else {
            return Err(BuiltinError::Argument(
                "__task_promise_new: expected Task object".to_string(),
            ));
        };
        let task_id = self.alloc_id();
        write_task_field(ctx.heap(), task_obj, "_id", &Value::I64(task_id as i64));
        let task_obj_root = worker_owned.then(|| ctx.heap().pin_persistent_root(*task_val));
        self.tasks.insert(
            task_id,
            TaskRecord {
                scope_id: 0,
                cancel_node_id: 0,
                active_cancel_node_id: 0,
                deadline_ns: 0,
                status: TASK_RUNNING,
                completion_order: 0,
                detached: false,
                exception_observed: false,
                handle_collected: false,
                cancel_requested: false,
                completing: false,
                task_obj_root,
                entry: TaskEntry::Promise,
                waiters: SmallVec::new(),
            },
        );
        self.track_task_handle(ctx, task_val, task_id);
        Ok(task_id as i64)
    }

    pub(crate) fn abandon_worker_promise(&self, ctx: &VmContext, task_id: u64) {
        if let Some(root) = self.tasks.remove(task_id).and_then(|task| task.task_obj_root) {
            ctx.heap().unpin_root(root);
        }
    }

    fn track_task_handle(self: &Arc<Self>, ctx: &VmContext, task: &Value, id: u64) {
        let runtime = Arc::downgrade(self);
        ctx.heap().register_finalizer(task, Arc::new(move || {
            if let Some(runtime) = runtime.upgrade() {
                runtime.tasks.remove_if(id, |task| {
                    task.handle_collected = true;
                    // A scope can still need the observation flag for a collected faulted task.
                    task.scope_id == 0
                });
            }
        }));
    }

    pub(crate) fn promise_complete(
        &self,
        ctx: &VmContext,
        module: &Module,
        task_id: u64,
        managed_target: Option<&ObjRef>,
        mode: i32,
        payload: &Value,
    ) -> Result<bool, BuiltinError> {
        if mode == 1 && matches!(payload, Value::Null) {
            return Err(BuiltinError::Exception {
                class: "Std.ArgumentNullException",
                message: "TrySetException requires a non-null Exception.".to_string(),
            });
        }
        let mut pins = ctx.heap().pinned_roots();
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
        let claimed = self.tasks.with_mut(task_id, |rec| {
            if !matches!(rec.entry, TaskEntry::Promise) || is_terminal_status(rec.status) || rec.completing {
                return None;
            }
            rec.completing = true;
            Some(rec.task_obj_root)
        });
        let Some(Some(root_opt)) = claimed else {
            return Ok(false);
        };
        let target = managed_target.copied().or_else(|| {
            match root_opt.and_then(|root| ctx.heap().read_root(root)) {
                Some(Value::Object(task)) => Some(task),
                _ => None,
            }
        });
        let Some(target) = target else {
            self.tasks.with_mut(task_id, |task| task.completing = false);
            return Err(BuiltinError::Internal("promise completion has no live task handle".into()));
        };
        let field = if target_status == TASK_COMPLETED { "_result" } else { "_exception" };
        write_task_field(ctx.heap(), &target, field, &val_to_write);
        let Some((root, waiters)) = self.tasks.with_mut(task_id, |rec| {
            rec.completion_order = self.next_completion.fetch_add(1, Ordering::Relaxed);
            rec.status = target_status;
            if target_status == TASK_CANCELED {
                rec.cancel_requested = true;
            }
            (rec.task_obj_root.take(), std::mem::take(&mut rec.waiters))
        }) else {
            return Ok(false);
        };
        for (slot_id, hint) in waiters {
            self.win_wait_slot(slot_id, WAIT_READY, hint);
        }
        if let Some(root) = root {
            ctx.heap().unpin_root(root);
        }
        self.driver_cv.notify_all();
        Ok(true)
    }

    pub(crate) fn cancel_single_task(&self, task_id: u64) {
        let nid = self
            .tasks
            .with_mut(task_id, |rec| {
                if is_terminal_status(rec.status) {
                    return 0;
                }
                rec.cancel_requested = true;
                rec.cancel_node_id
            })
            .unwrap_or(0);
        if nid != 0 {
            self.cancel_node_cascade(nid);
        }
    }

    pub(crate) fn task_status(&self, task_id: u64) -> i32 {
        self.tasks
            .with(task_id, |r| r.status as i32)
            .unwrap_or(TASK_COMPLETED as i32)
    }

    pub(crate) fn mark_task_observed(&self, task_id: u64) {
        self.tasks.with_mut(task_id, |r| {
            r.exception_observed = true;
        });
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
        self.schedule_timer(dl, TimerAction::CancelNode { node_id });
    }
}

/// Entry-point bridge delegated from `async_cont::block_on_continuation`.
pub(crate) fn drive_root_continuation(ctx: &VmContext, module: &Module) -> Result<ExecOutcome> {
    ctx.core()
        .exec()
        .task_runtime
        .drive_root_continuation(ctx, module)
}

#[cfg(all(test, z42_test_facade))]
#[path = "task_sched_tests.rs"]
mod task_sched_tests;
