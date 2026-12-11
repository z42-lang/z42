//! Structured concurrency task scheduler (`TaskRuntime`): task records, scopes,
//! hierarchical cancellation trees, single-winner `WaitSlot` arbitration, and timers.

mod cancel;
mod driver;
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

pub(crate) use driver::{
    is_operation_canceled_exception, make_canceled_exception, make_timeout_exception,
    read_task_field, stitch_awaiter_stack_trace, write_task_field,
};
pub(crate) use timer::monotonic_ns;
use timer::{TimerAction, TimerDriver};
use types::{
    is_terminal_status, ScopeRecord, ShardedTable, TaskEntry, TaskRecord, WaitKind, WaitSlot,
    PARK_PARKED, PARK_WOKEN_BEFORE_PARK, TASK_CANCELED, TASK_COMPLETED, TASK_FAULTED,
    TASK_RUNNING, WAIT_CANCELED, WAIT_READY, WAIT_TIMEOUT,
};

#[derive(Debug)]
struct SlotMonitorWaker {
    rt: Weak<TaskRuntime>,
    slot_id: u64,
}

impl MonitorWaker for SlotMonitorWaker {
    fn wake(&self) {
        if let Some(rt) = self.rt.upgrade() {
            rt.win_wait_slot(self.slot_id, WAIT_READY, 0);
        }
    }
}

pub(crate) struct TaskRuntime {
    next_id: AtomicU64,
    next_completion: AtomicU64,
    next_local_key: AtomicI64,
    pub(crate) tasks: ShardedTable<TaskRecord>,
    pub(crate) scopes: ShardedTable<ScopeRecord>,
    pub(crate) cancel_nodes: ShardedTable<types::CancelNode>,
    pub(crate) wait_slots: ShardedTable<WaitSlot>,
    pub(crate) global_ready: Mutex<VecDeque<u64>>,
    pub(crate) active_detached: AtomicUsize,
    pub(crate) timers: Arc<TimerDriver>,
    pub(crate) driver_lock: Mutex<()>,
    pub(crate) driver_cv: Condvar,
    pub(crate) fired_callbacks: Mutex<VecDeque<i64>>,
}

impl Default for TaskRuntime {
    fn default() -> Self {
        Self::new()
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
            cancel_nodes: ShardedTable::new(),
            wait_slots: ShardedTable::new(),
            global_ready: Mutex::new(VecDeque::new()),
            active_detached: AtomicUsize::new(0),
            timers: Arc::new(TimerDriver::new()),
            driver_lock: Mutex::new(()),
            driver_cv: Condvar::new(),
            fired_callbacks: Mutex::new(VecDeque::new()),
        }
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

    pub(crate) fn fire_timer_action(&self, action: TimerAction) {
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

    /// Win `slot_id` via single-winner CAS and wake its parked task or synchronous waiter.
    pub(crate) fn win_wait_slot(&self, slot_id: u64, winner: u8, hint: u32) -> bool {
        let won_info = self.wait_slots.with(slot_id, |slot| {
            if !slot.try_win(winner, hint) {
                return None;
            }
            let prev_park = slot
                .park_state
                .swap(PARK_WOKEN_BEFORE_PARK, Ordering::AcqRel);
            Some((slot.waiter_task_id, prev_park, slot.sync_waiter.clone()))
        });
        let Some(Some((waiter_tid, prev_park, sync_opt))) = won_info else {
            return false;
        };
        if let Some(sw) = sync_opt {
            sw.notify();
        }
        if waiter_tid != 0 && prev_park == PARK_PARKED {
            self.enqueue_global(waiter_tid);
        }
        self.driver_cv.notify_all();
        true
    }

    pub(crate) fn take_and_cleanup_wait_slot(&self, slot_id: u64) -> Option<WaitSlot> {
        let slot = self.wait_slots.remove(slot_id)?;
        if slot.cancel_node_id != 0 {
            self.unbind_wait_slot_from_cancel(slot.cancel_node_id, slot_id);
        }
        let targets: &[u64] = match &slot.kind {
            WaitKind::SingleTask { target_task_id, .. } => std::slice::from_ref(target_task_id),
            WaitKind::AnyTask(targets) => targets,
            _ => &[],
        };
        for &target in targets {
            self.tasks.with_mut(target, |task| {
                task.waiters.retain(|entry| entry.0 != slot_id);
            });
        }
        Some(slot)
    }

    fn park_task_wait(&self, ctx: &VmContext, slot_id: u64) -> Result<(), BuiltinError> {
        if let Err(err) = push_park_sentinel(ctx, slot_id) {
            if let Some(root) = self
                .take_and_cleanup_wait_slot(slot_id)
                .and_then(|slot| slot.target_root)
            {
                ctx.heap().unpin_root(root);
            }
            return Err(BuiltinError::Internal(err.to_string()));
        }
        Ok(())
    }

    // ── Ambient / Current Task Context ───────────────────────────────────────

    pub(crate) fn current_cancel_node(&self, ctx: &VmContext) -> u64 {
        let amb = ctx.exec().ambient_cancel_node();
        if amb != 0 {
            return amb;
        }
        let tid = ctx.exec().current_task_id();
        if tid != 0 {
            return self.tasks.with(tid, |r| r.active_cancel_node_id).unwrap_or(0);
        }
        0
    }

    pub(crate) fn current_deadline_ns(&self, ctx: &VmContext) -> i64 {
        let amb = ctx.exec().ambient_deadline_ns();
        let tid = ctx.exec().current_task_id();
        let tdl = if tid != 0 {
            self.tasks.with(tid, |r| r.deadline_ns).unwrap_or(0)
        } else {
            0
        };
        min_nonzero_deadline(amb, tdl)
    }

    pub(crate) fn is_current_canceled(&self, ctx: &VmContext) -> bool {
        if ctx.exec().is_cancel_shielded() {
            return false;
        }
        let nid = self.current_cancel_node(ctx);
        if self.is_cancel_node_canceled(nid) {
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
                write_task_field(ctx, &obj, "_locals", &val);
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
        if source_node_id != 0 {
            self.link_cancel_child(source_node_id, bound_node);
        }
        let tid = ctx.exec().current_task_id();
        if tid != 0 && ctx.exec().ambient_cancel_node() == 0 {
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
        self.unlink_cancel_node(prev_node, bound_node);
        if source_node_id != 0 {
            self.unlink_cancel_node(source_node_id, bound_node);
        }
        let tid = ctx.exec().current_task_id();
        if tid != 0 && ctx.exec().ambient_cancel_node() == 0 {
            let updated = self.tasks.with_mut(tid, |r| {
                r.active_cancel_node_id = prev_node;
            });
            if updated.is_some() {
                return;
            }
        }
        ctx.exec().set_ambient_cancel_node(prev_node);
    }

    // ── Scopes ───────────────────────────────────────────────────────────────

    pub(crate) fn scope_new(&self, ctx: &VmContext, supervise: bool) -> i64 {
        let scope_id = self.alloc_id();
        let parent_cancel = self.current_cancel_node(ctx);
        let cancel_node_id = self.new_cancel_node(parent_cancel);
        let already_canceled = self.is_cancel_node_canceled(cancel_node_id);
        self.scopes.insert(
            scope_id,
            ScopeRecord {
                supervise,
                cancel_node_id,
                canceled: already_canceled,
                closing: false,
                active_children: 0,
                children: Vec::new(),
                faulted_children: Vec::new(),
                cleanup_error_count: 0,
                join_wait_slot: None,
            },
        );
        scope_id as i64
    }

    pub(crate) fn scope_cancel(&self, scope_id: u64) {
        let nid = self
            .scopes
            .with_mut(scope_id, |s| {
                s.canceled = true;
                s.cancel_node_id
            })
            .unwrap_or(0);
        if nid != 0 {
            self.cancel_node_cascade(nid);
        }
    }

    pub(crate) fn scope_join(&self, ctx: &VmContext, scope_id: u64) -> Result<(), BuiltinError> {
        let wait_slot_opt = self.scopes.with_mut(scope_id, |scope| {
            scope.closing = true;
            if scope.active_children == 0 {
                None
            } else {
                let sid = self.alloc_id();
                scope.join_wait_slot = Some(sid);
                Some(sid)
            }
        });
        let Some(Some(slot_id)) = wait_slot_opt else {
            return Ok(());
        };
        let waiter_tid = ctx.exec().current_task_id();
        self.wait_slots.insert(
            slot_id,
            WaitSlot::new(waiter_tid, WaitKind::ScopeJoin, 0, None),
        );
        // Re-check in case the last child completed between reading `active_children` and inserting `WaitSlot`.
        let done_now = self
            .scopes
            .with(scope_id, |s| s.active_children == 0)
            .unwrap_or(true);
        if done_now {
            self.win_wait_slot(slot_id, WAIT_READY, 0);
        }
        push_park_sentinel(ctx, slot_id).map_err(|e| BuiltinError::Internal(e.to_string()))
    }

    pub(crate) fn scope_harvest_faults(&self, ctx: &VmContext, scope_id: u64) -> Value {
        let Some(scope) = self.scopes.remove(scope_id) else {
            return Value::Null;
        };
        let parent_cancel = self
            .cancel_nodes
            .with(scope.cancel_node_id, |n| n.parent_id)
            .unwrap_or(0);
        if parent_cancel != 0 {
            self.unlink_cancel_node(parent_cancel, scope.cancel_node_id);
        }

        let mut unobserved = Vec::new();
        for (child_id, eroot) in scope.faulted_children {
            let observed = self
                .tasks
                .with(child_id, |r| r.exception_observed)
                .unwrap_or(false);
            if let Some(exc_val) = ctx.heap().read_root(eroot) {
                if !observed {
                    unobserved.push(exc_val);
                }
            }
            ctx.heap().unpin_root(eroot);
        }
        for child_id in scope.children {
            self.tasks.remove_if(child_id, |task| {
                task.scope_id = 0;
                task.handle_collected
            });
        }

        if unobserved.is_empty() {
            return Value::Null;
        }
        let mut pins = ctx.heap().pinned_roots();
        for v in &unobserved {
            pins.pin(*v);
        }
        ArrayObj::alloc_typed(ctx.heap(), "Std.Exception", unobserved)
    }

    pub(crate) fn scope_cleanup_error_count(&self, scope_id: u64) -> i64 {
        self.scopes
            .with(scope_id, |s| s.cleanup_error_count as i64)
            .unwrap_or(0)
    }

    // ── Task Spawn / Promise / Cancel / Status ───────────────────────────────

    pub(crate) fn extract_task(task_val: &Value) -> Result<(ObjRef, u64), BuiltinError> {
        match task_val {
            Value::Null => Err(BuiltinError::Exception {
                class: "Std.NullReferenceException",
                message: "Task reference cannot be null.".to_string(),
            }),
            Value::Object(obj) => {
                let id_val = read_task_field(obj, "_id");
                let Value::I64(id) = id_val else {
                    return Err(BuiltinError::Argument(
                        "expected Std.Threading.Task instance".to_string(),
                    ));
                };
                Ok((ObjRef::clone(obj), id as u64))
            }
            _ => Err(BuiltinError::Argument(
                "expected Std.Threading.Task instance".to_string(),
            )),
        }
    }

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
                let env_vec = data.env.borrow().to_boxed_vec();
                let frozen = ArrayObj::alloc_frozen(ctx.heap(), &env_vec);
                (data.fn_id.0, Some(ctx.heap().pin_persistent_root(frozen)))
            }
            other => {
                return Err(BuiltinError::Argument(format!(
                    "__task_spawn: expected async callable, got {other:?}"
                )))
            }
        };

        let task_id = self.alloc_id();
        write_task_field(ctx, task_obj, "_id", &Value::I64(task_id as i64));

        let parent_cancel = if scope_id != 0 {
            self.scopes
                .with(scope_id, |s| s.cancel_node_id)
                .unwrap_or_else(|| self.current_cancel_node(ctx))
        } else if detached {
            0
        } else {
            self.current_cancel_node(ctx)
        };
        let cancel_node_id = self.new_cancel_node(parent_cancel);
        let cancel_requested = self.is_cancel_node_canceled(cancel_node_id);
        let deadline_ns = if detached {
            0
        } else {
            self.current_deadline_ns(ctx)
        };

        if scope_id != 0 {
            let ok = self.scopes.with_mut(scope_id, |scope| {
                if scope.closing {
                    false
                } else {
                    scope.active_children += 1;
                    scope.children.push(task_id);
                    true
                }
            });
            if ok != Some(true) {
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
        write_task_field(ctx, task_obj, "_id", &Value::I64(task_id as i64));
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
        write_task_field(ctx, &target, field, &val_to_write);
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

    // ── Await / Wait Primitives ──────────────────────────────────────────────

    fn check_pre_wait_cancel_or_timeout(
        &self,
        ctx: &VmContext,
        module: &Module,
    ) -> Option<Value> {
        if self.is_current_canceled(ctx) {
            return Some(make_canceled_exception(ctx, module));
        }
        if self.is_current_timed_out(ctx) {
            return Some(make_timeout_exception(ctx, module));
        }
        None
    }

    fn arm_slot_cancel_and_deadline(
        &self,
        rt_arc: &Arc<Self>,
        _ctx: &VmContext,
        slot_id: u64,
        cancel_nid: u64,
        deadline_ns: i64,
    ) {
        if cancel_nid != 0 && !self.bind_wait_slot_to_cancel(cancel_nid, slot_id) {
            self.win_wait_slot(slot_id, WAIT_CANCELED, 0);
            return;
        }
        if deadline_ns > 0 {
            if monotonic_ns() >= deadline_ns {
                self.win_wait_slot(slot_id, WAIT_TIMEOUT, 0);
            } else {
                self.timers.schedule(
                    Arc::downgrade(rt_arc),
                    deadline_ns,
                    TimerAction::WinSlot {
                        slot_id,
                        winner: WAIT_TIMEOUT,
                        hint: 0,
                    },
                );
            }
        }
    }

    /// `__await_task(task)`: fast-path returns `_result` or throws `_exception` synchronously
    /// if already settled; otherwise creates a `WaitSlot` and pushes a park sentinel continuation.
    pub(crate) fn await_task(
        &self,
        rt_arc: &Arc<Self>,
        ctx: &VmContext,
        module: &Module,
        task_val: &Value,
    ) -> Result<Value, BuiltinError> {
        if let Some(exc) = self.check_pre_wait_cancel_or_timeout(ctx, module) {
            return Err(BuiltinError::Thrown(exc));
        }
        let (task_obj, target_id) = Self::extract_task(task_val)?;

        // Fast path: check if already in a terminal state without allocating a WaitSlot!
        let fast = self.tasks.with_mut(target_id, |rec| {
            if is_terminal_status(rec.status) {
                rec.exception_observed = true;
                Some(rec.status)
            } else {
                None
            }
        });
        if let Some(Some(status)) = fast {
            return match status {
                TASK_COMPLETED => Ok(read_task_field(&task_obj, "_result")),
                _ => {
                    let exc = {
                        let e = read_task_field(&task_obj, "_exception");
                        if matches!(e, Value::Null) {
                            make_canceled_exception(ctx, module)
                        } else {
                            e
                        }
                    };
                    stitch_awaiter_stack_trace(&exc, ctx, module);
                    Err(BuiltinError::Thrown(exc))
                }
            };
        }

        let slot_id = self.alloc_id();
        let waiter_tid = ctx.exec().current_task_id();
        let shielded = ctx.exec().is_cancel_shielded();
        let cancel_nid = if shielded { 0 } else { self.current_cancel_node(ctx) };
        let deadline_ns = if shielded { 0 } else { self.current_deadline_ns(ctx) };

        let mut slot = WaitSlot::new(
            waiter_tid,
            WaitKind::SingleTask {
                target_task_id: target_id,
                rethrow: true,
            },
            cancel_nid,
            None,
        );
        slot.target_root = Some(ctx.heap().pin_persistent_root(*task_val));
        self.wait_slots.insert(slot_id, slot);

        let already_done = self
            .tasks
            .with_mut(target_id, |rec| {
                if is_terminal_status(rec.status) {
                    true
                } else {
                    rec.waiters.push((slot_id, 0));
                    false
                }
            })
            .unwrap_or(true);

        if already_done {
            self.win_wait_slot(slot_id, WAIT_READY, 0);
        } else {
            self.arm_slot_cancel_and_deadline(rt_arc, ctx, slot_id, cancel_nid, deadline_ns);
        }

        self.park_task_wait(ctx, slot_id)?;
        Ok(Value::Null)
    }

    /// `__sync_task(task)`: synchronous bridge for `sync <task>` / `Task.BlockOn(task)`.
    pub(crate) fn sync_task(
        &self,
        ctx: &VmContext,
        module: &Module,
        task_val: &Value,
    ) -> Result<Value, BuiltinError> {
        let (task_obj, target_id) = Self::extract_task(task_val)?;
        let _target = ctx.heap().pin_all([*task_val]);
        let step = self
            .drive_until_task_done(ctx, module, target_id, &task_obj)
            .map_err(|e| BuiltinError::Internal(e.to_string()))?;
        match step {
            StepInput::Value(v) => Ok(v),
            StepInput::Thrown(exc) => Err(BuiltinError::Thrown(exc)),
        }
    }

    /// `__task_wait_single_settled(task)`: awaits until `task` settles OR outer cancel/timeout wins,
    /// returning `1` (`WAIT_READY`), `2` (`WAIT_CANCELED`), or `3` (`WAIT_TIMEOUT`) without throwing!
    pub(crate) fn wait_single_settled(
        &self,
        rt_arc: &Arc<Self>,
        ctx: &VmContext,
        task_val: &Value,
    ) -> Result<i32, BuiltinError> {
        if self.is_current_canceled(ctx) {
            return Ok(WAIT_CANCELED as i32);
        }
        if self.is_current_timed_out(ctx) {
            return Ok(WAIT_TIMEOUT as i32);
        }
        let (_obj, target_id) = Self::extract_task(task_val)?;
        let done = self
            .tasks
            .with(target_id, |r| is_terminal_status(r.status))
            .unwrap_or(true);
        if done {
            return Ok(WAIT_READY as i32);
        }

        let slot_id = self.alloc_id();
        let waiter_tid = ctx.exec().current_task_id();
        let shielded = ctx.exec().is_cancel_shielded();
        let cancel_nid = if shielded { 0 } else { self.current_cancel_node(ctx) };
        let deadline_ns = if shielded { 0 } else { self.current_deadline_ns(ctx) };

        let mut slot = WaitSlot::new(
            waiter_tid,
            WaitKind::SingleTask {
                target_task_id: target_id,
                rethrow: false,
            },
            cancel_nid,
            None,
        );
        slot.target_root = Some(ctx.heap().pin_persistent_root(*task_val));
        self.wait_slots.insert(slot_id, slot);
        let settled_now = self
            .tasks
            .with_mut(target_id, |rec| {
                if is_terminal_status(rec.status) {
                    true
                } else {
                    rec.waiters.push((slot_id, 0));
                    false
                }
            })
            .unwrap_or(true);
        if settled_now {
            self.win_wait_slot(slot_id, WAIT_READY, 0);
        } else {
            self.arm_slot_cancel_and_deadline(rt_arc, ctx, slot_id, cancel_nid, deadline_ns);
        }
        self.park_task_wait(ctx, slot_id)?;
        Ok(0)
    }

    /// `__task_wait_any_settled(tasks)`: returns winning index `0..N` if any task in `tasks`
    /// is settled (or settles first), `-2` on cancel, `-3` on timeout.
    pub(crate) fn wait_any_settled(
        &self,
        rt_arc: &Arc<Self>,
        ctx: &VmContext,
        tasks_arr: &Value,
    ) -> Result<i64, BuiltinError> {
        if self.is_current_canceled(ctx) {
            return Ok(-2);
        }
        if self.is_current_timed_out(ctx) {
            return Ok(-3);
        }
        let ids = Self::extract_task_ids(tasks_arr)?;
        if let Some(first) = self.first_settled(&ids, is_terminal_status) {
            return Ok(first as i64);
        }
        let ids: Arc<[u64]> = ids.into();

        let slot_id = self.alloc_id();
        let waiter_tid = ctx.exec().current_task_id();
        let shielded = ctx.exec().is_cancel_shielded();
        let cancel_nid = if shielded { 0 } else { self.current_cancel_node(ctx) };
        let deadline_ns = if shielded { 0 } else { self.current_deadline_ns(ctx) };

        let mut slot = WaitSlot::new(
            waiter_tid,
            WaitKind::AnyTask(Arc::clone(&ids)),
            cancel_nid,
            None,
        );
        slot.target_root = Some(ctx.heap().pin_persistent_root(*tasks_arr));
        self.wait_slots.insert(slot_id, slot);

        let mut already_won = false;
        for (idx, &tid) in ids.iter().enumerate() {
            let idx = idx as u32;
            let done_now = self
                .tasks
                .with_mut(tid, |rec| {
                    if is_terminal_status(rec.status) {
                        true
                    } else {
                        rec.waiters.push((slot_id, idx));
                        false
                    }
                })
                .unwrap_or(true);
            if done_now {
                self.win_wait_slot(slot_id, WAIT_READY, idx);
                already_won = true;
                break;
            }
        }
        if !already_won {
            self.arm_slot_cancel_and_deadline(rt_arc, ctx, slot_id, cancel_nid, deadline_ns);
        }
        self.park_task_wait(ctx, slot_id)?;
        Ok(-1)
    }

    pub(crate) fn find_first_completed(
        &self,
        tasks: &Value,
        successful: bool,
    ) -> Result<i64, BuiltinError> {
        let ids = Self::extract_task_ids(tasks)?;
        Ok(self
            .first_settled(&ids, |status| (status == TASK_COMPLETED) == successful)
            .map_or(-1, |index| index as i64))
    }

    fn extract_task_ids(tasks: &Value) -> Result<Vec<u64>, BuiltinError> {
        let Value::Array(array) = tasks else {
            return Err(BuiltinError::Argument("expected Task[]".to_string()));
        };
        array
            .borrow()
            .to_boxed_vec()
            .iter()
            .map(|task| Self::extract_task(task).map(|(_, id)| id))
            .collect()
    }

    fn first_settled(
        &self,
        targets: &[u64],
        matches_status: impl Fn(u8) -> bool,
    ) -> Option<usize> {
        // Take a snapshot before scanning so a newly settled task cannot overtake one we already visited.
        let next = self.next_completion.load(Ordering::Relaxed);
        targets
            .iter()
            .enumerate()
            .filter_map(|(index, &id)| {
                self.tasks
                    .with(id, |task| {
                        let order = task.completion_order;
                        (order != 0 && order < next && matches_status(task.status))
                            .then_some((index, order))
                    })
                    .flatten()
            })
            .min_by_key(|&(_, order)| order)
            .map(|(index, _)| index)
    }

    /// `__task_delay(millis)`: suspends for `millis` ms (or returns immediately for `<= 0`
    /// after checking active cancellation/deadline).
    pub(crate) fn delay(
        &self,
        rt_arc: &Arc<Self>,
        ctx: &VmContext,
        module: &Module,
        millis: i64,
    ) -> Result<(), BuiltinError> {
        if let Some(exc) = self.check_pre_wait_cancel_or_timeout(ctx, module) {
            return Err(BuiltinError::Thrown(exc));
        }
        if millis <= 0 {
            return Ok(());
        }
        let slot_id = self.alloc_id();
        let waiter_tid = ctx.exec().current_task_id();
        let shielded = ctx.exec().is_cancel_shielded();
        let cancel_nid = if shielded { 0 } else { self.current_cancel_node(ctx) };
        let ambient_dl = if shielded { 0 } else { self.current_deadline_ns(ctx) };
        let delay_dl = monotonic_ns().saturating_add(millis.saturating_mul(1_000_000));

        self.wait_slots.insert(
            slot_id,
            WaitSlot::new(waiter_tid, WaitKind::Delay, cancel_nid, None),
        );
        self.timers.schedule(
            Arc::downgrade(rt_arc),
            delay_dl,
            TimerAction::WinSlot {
                slot_id,
                winner: WAIT_READY,
                hint: 0,
            },
        );
        self.arm_slot_cancel_and_deadline(rt_arc, ctx, slot_id, cancel_nid, ambient_dl);
        push_park_sentinel(ctx, slot_id).map_err(|e| BuiltinError::Internal(e.to_string()))?;
        Ok(())
    }

    /// `__task_wait_signals(monitors, epochs, selector_deadline_ns)`: atomically subscribes
    /// to each monitor if its `signal_epoch` still matches `epochs[i]`. Returns `1` immediately
    /// if any epoch already advanced, `0` immediately if `selector_deadline_ns` already elapsed,
    /// or parks via `WaitKind::SignalWait`.
    pub(crate) fn wait_signals(
        &self,
        rt_arc: &Arc<Self>,
        ctx: &VmContext,
        module: &Module,
        monitors_val: &Value,
        epochs_val: &Value,
        selector_deadline_ns: i64,
    ) -> Result<i32, BuiltinError> {
        if let Some(exc) = self.check_pre_wait_cancel_or_timeout(ctx, module) {
            return Err(BuiltinError::Thrown(exc));
        }
        if selector_deadline_ns > 0 && monotonic_ns() >= selector_deadline_ns {
            return Ok(0);
        }
        let (Value::Array(mons_arr), Value::Array(eps_arr)) = (monitors_val, epochs_val) else {
            return Err(BuiltinError::Argument(
                "__task_wait_signals: expected (object[], long[])".to_string(),
            ));
        };
        let mons = mons_arr.borrow().to_boxed_vec();
        let eps = eps_arr.borrow().to_boxed_vec();

        let slot_id = self.alloc_id();
        let waiter_tid = ctx.exec().current_task_id();
        let shielded = ctx.exec().is_cancel_shielded();
        let cancel_nid = if shielded { 0 } else { self.current_cancel_node(ctx) };
        let ambient_dl = if shielded { 0 } else { self.current_deadline_ns(ctx) };

        self.wait_slots.insert(
            slot_id,
            WaitSlot::new(waiter_tid, WaitKind::SignalWait, cancel_nid, None),
        );

        let waker: Arc<dyn MonitorWaker> = Arc::new(SlotMonitorWaker {
            rt: Arc::downgrade(rt_arc),
            slot_id,
        });

        for (m_val, ep_val) in mons.iter().zip(eps.iter()) {
            let Value::Object(m_obj) = m_val else {
                continue;
            };
            let Value::I64(expected_ep) = ep_val else {
                continue;
            };
            let subscribed = {
                let b = m_obj.borrow();
                match b.native() {
                    NativeData::Monitor(mon) => {
                        mon.subscribe_signal_if_epoch(*expected_ep as u64, Arc::clone(&waker))
                    }
                    _ => true,
                }
            };
            if !subscribed {
                let _ = self.take_and_cleanup_wait_slot(slot_id);
                return Ok(1);
            }
        }

        if selector_deadline_ns > 0 {
            self.timers.schedule(
                Arc::downgrade(rt_arc),
                selector_deadline_ns,
                TimerAction::WinSlot {
                    slot_id,
                    winner: WAIT_TIMEOUT,
                    hint: 1,
                },
            );
        }
        self.arm_slot_cancel_and_deadline(rt_arc, ctx, slot_id, cancel_nid, ambient_dl);
        push_park_sentinel(ctx, slot_id).map_err(|e| BuiltinError::Internal(e.to_string()))?;
        Ok(1)
    }

    pub(crate) fn schedule_cancel_after(&self, rt_arc: &Arc<Self>, node_id: u64, millis: i64) {
        if node_id == 0 {
            return;
        }
        if millis <= 0 {
            self.cancel_node_cascade(node_id);
            return;
        }
        let dl = monotonic_ns().saturating_add(millis.saturating_mul(1_000_000));
        self.timers.schedule(
            Arc::downgrade(rt_arc),
            dl,
            TimerAction::CancelNode { node_id },
        );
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
