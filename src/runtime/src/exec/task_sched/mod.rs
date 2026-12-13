//! Structured concurrency task scheduler (`TaskRuntime`): task records, scopes,
//! hierarchical cancellation trees, single-winner `WaitSlot` arbitration, and timers.

mod ambient;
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
    is_terminal_status, ShardedTable, TaskEntry, TaskRecord, WaitKind, WaitSlot,
    PARK_PARKED, PARK_WOKEN_BEFORE_PARK, TASK_CANCELED, TASK_COMPLETED, TASK_FAULTED,
    TASK_RUNNING, WAIT_CANCELED, WAIT_READY, WAIT_TIMEOUT,
};

pub(crate) struct TaskRuntime {
    next_id: AtomicU64,
    next_completion: AtomicU64,
    next_local_key: AtomicI64,
    tasks: ShardedTable<TaskRecord>,
    scopes: scope::ScopeRegistry,
    cancellation: CancellationRegistry,
    wait_slots: wait::WaitRegistry,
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

impl TaskRuntime {
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            next_completion: AtomicU64::new(1),
            next_local_key: AtomicI64::new(1),
            tasks: ShardedTable::new(),
            scopes: Default::default(),
            cancellation: Default::default(),
            wait_slots: Default::default(),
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
            self.scopes.cancel_node(scope_id)
                .unwrap_or_else(|| self.current_cancel_node(ctx.exec()))
        } else if detached {
            0
        } else {
            self.current_cancel_node(ctx.exec())
        };
        let cancel_node_id = self.new_cancel_node(parent_cancel);
        let cancel_requested = self.cancellation.is_canceled(cancel_node_id);
        let deadline_ns = if detached {
            0
        } else {
            self.current_deadline_ns(ctx.exec())
        };

        if scope_id != 0 {
            if !self.scopes.attach_child(scope_id, task_id) {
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
