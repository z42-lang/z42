//! Quantum execution, continuation parking/resumption, root/sync driving loops,
//! and detached task shutdown for `TaskRuntime`.

use crate::exec::async_cont::{
    peel_park_sentinel, resume_continuation_with_input, ContinuationStep, StepInput,
};
use crate::exec::exception::{make_stdlib_exception, populate_stack_trace, read_stack_trace};
use crate::exec::outcome::ExecOutcome;
use crate::exec::stack::format_stack_trace;
use crate::metadata::dispatch::fn_by_id;
use crate::metadata::Module;
use crate::object::{store_field_slot, tokens::TypeKeyCell, ObjRef, Value};
use crate::vm::VmContext;
use anyhow::{bail, Result};
use std::sync::atomic::Ordering;

use super::timer::monotonic_ns;
use super::types::{
    is_terminal_status, SyncWaiter, TaskEntry, WaitKind, PARK_PARKED, PARK_UNWINDING,
    PARK_WOKEN_BEFORE_PARK, TASK_CANCELED, TASK_COMPLETED, TASK_FAULTED, TASK_RUNNING,
    WAIT_CANCELED, WAIT_READY, WAIT_TIMEOUT, WAIT_WAITING,
};
use super::TaskRuntime;

const SPAWNED_TRACE_DIVIDER: &str = "\n--- End of stack trace from spawned task ---\n";

struct TaskQuantumGuard<'a> {
    ctx: &'a VmContext,
    prev_task: u64,
    prev_shield: bool,
}

impl<'a> TaskQuantumGuard<'a> {
    fn enter(ctx: &'a VmContext, task_id: u64, cancel_shielded: bool) -> Self {
        let prev_task = ctx.exec().set_current_task_id(task_id);
        let prev_shield = ctx.exec().is_cancel_shielded();
        ctx.exec().exit_cancel_shield(cancel_shielded);
        Self {
            ctx,
            prev_task,
            prev_shield,
        }
    }
}

impl Drop for TaskQuantumGuard<'_> {
    fn drop(&mut self) {
        self.ctx.exec().exit_cancel_shield(self.prev_shield);
        self.ctx.exec().set_current_task_id(self.prev_task);
    }
}

pub(crate) fn is_operation_canceled_exception(
    value: &Value,
    ctx: &VmContext,
    module: &Module,
) -> bool {
    let Value::Object(rc) = value else {
        return false;
    };
    static KEY: TypeKeyCell = TypeKeyCell::new();
    let desc = rc.type_desc();
    crate::exec::ops::cast::isa_td(
        ctx,
        &module.type_registry,
        &desc,
        "Std.OperationCanceledException",
        &KEY,
    )
}

pub(crate) fn make_canceled_exception(ctx: &VmContext, module: &Module) -> Value {
    let exc = make_stdlib_exception(
        ctx,
        module,
        "Std.OperationCanceledException",
        "The operation was canceled.".to_string(),
    )
    .or_else(|_| {
        make_stdlib_exception(
            ctx,
            module,
            "Std.Exception",
            "The operation was canceled.".to_string(),
        )
    })
    .unwrap_or_else(|_| Value::Str("The operation was canceled.".into()));
    populate_stack_trace(&exc, ctx, module);
    exc
}

pub(crate) fn make_timeout_exception(ctx: &VmContext, module: &Module) -> Value {
    let exc = make_stdlib_exception(
        ctx,
        module,
        "Std.TimeoutException",
        "The operation has timed out.".to_string(),
    )
    .or_else(|_| {
        make_stdlib_exception(
            ctx,
            module,
            "Std.Exception",
            "The operation has timed out.".to_string(),
        )
    })
    .unwrap_or_else(|_| Value::Str("The operation has timed out.".into()));
    populate_stack_trace(&exc, ctx, module);
    exc
}

/// Stitch the current awaiter's stack trace below a spawned task's exception trace.
pub(crate) fn stitch_awaiter_stack_trace(exc: &Value, ctx: &VmContext, module: &Module) {
    let Value::Object(rc) = exc else {
        return;
    };
    let Some(existing) = read_stack_trace(exc, ctx, module) else {
        populate_stack_trace(exc, ctx, module);
        return;
    };
    let mut frames = ctx.exec().snapshot_call_stack();
    for (segment, split_depth) in ctx.exec().snapshot_async_parents().into_iter().rev() {
        let pos = split_depth.min(frames.len());
        frames.splice(pos..pos, segment);
    }
    if frames.is_empty() {
        return;
    }
    let awaiter_trace = format_stack_trace(&frames);
    if awaiter_trace.is_empty() {
        return;
    }
    let slot = {
        let b = rc.borrow();
        b.type_desc.field_index.get("StackTrace").copied()
    };
    if let Some(slot) = slot {
        let combined = format!("{existing}{SPAWNED_TRACE_DIVIDER}{awaiter_trace}");
        let val = Value::Str(combined.into());
        let _ = store_field_slot(ctx.heap(), rc, slot, &val);
    }
}

pub(crate) fn write_task_field(ctx: &VmContext, task_obj: &ObjRef, name: &str, val: &Value) {
    let slot = task_obj.type_desc().field_index.get(name).copied();
    if let Some(slot) = slot {
        let _ = store_field_slot(ctx.heap(), task_obj, slot, val);
    }
}

pub(crate) fn read_task_field(task_obj: &ObjRef, name: &str) -> Value {
    let b = task_obj.borrow();
    b.type_desc
        .field_index
        .get(name)
        .map(|&s| b.field_value(s))
        .unwrap_or(Value::Null)
}

impl TaskRuntime {
    /// Poll due timers synchronously (needed on single-threaded / wasm32 and to avoid wakeup lag).
    pub(crate) fn poll_timers(&self) {
        let (due, _) = self.timers.pop_due(monotonic_ns());
        for action in due {
            self.fire_timer_action(action);
        }
    }

    fn pop_next_ready(&self, ctx: &VmContext) -> Option<u64> {
        ctx.exec()
            .pop_local_ready()
            .or_else(|| self.global_ready.lock().pop_front())
    }

    /// Resolve a finished `WaitSlot` into the `StepInput` delivered to its resuming continuation.
    pub(crate) fn resolve_wait_slot_input(
        &self,
        ctx: &VmContext,
        module: &Module,
        slot_id: u64,
    ) -> StepInput {
        if slot_id == 0 {
            return StepInput::Value(Value::Null);
        }
        let Some(slot) = self.take_and_cleanup_wait_slot(slot_id) else {
            return StepInput::Value(Value::Null);
        };
        let (winner, hint) = slot.outcome();
        let input = match slot.kind {
            WaitKind::SingleTask {
                target_task_id,
                rethrow,
            } => {
                if rethrow {
                    match winner {
                        WAIT_CANCELED => StepInput::Thrown(make_canceled_exception(ctx, module)),
                        WAIT_TIMEOUT => StepInput::Thrown(make_timeout_exception(ctx, module)),
                        _ => match slot.target_root.and_then(|root| ctx.heap().read_root(root)) {
                            Some(Value::Object(target)) => {
                                self.deliver_awaited_task_value(ctx, module, target_task_id, &target)
                            }
                            _ => StepInput::Value(Value::Null),
                        },
                    }
                } else {
                    StepInput::Value(Value::I64(winner as i64))
                }
            }
            WaitKind::AnyTask(targets) => {
                let code = match winner {
                    // Notification order can differ from publication order across producers.
                    WAIT_READY => self
                        .first_settled(&targets, is_terminal_status)
                        .map_or(hint as i64, |idx| idx as i64),
                    WAIT_CANCELED => -2,
                    WAIT_TIMEOUT => -3,
                    _ => -1,
                };
                StepInput::Value(Value::I64(code))
            }
            WaitKind::Delay => match winner {
                WAIT_CANCELED => StepInput::Thrown(make_canceled_exception(ctx, module)),
                WAIT_TIMEOUT => StepInput::Thrown(make_timeout_exception(ctx, module)),
                _ => StepInput::Value(Value::Null),
            },
            WaitKind::ScopeJoin => StepInput::Value(Value::Null),
            WaitKind::SignalWait => match winner {
                WAIT_CANCELED => StepInput::Thrown(make_canceled_exception(ctx, module)),
                WAIT_TIMEOUT if hint == 1 => {
                    // `hint == 1` marks the Selector's own `SelectTimer` arm rather than an ambient `Task.Timeout`.
                    StepInput::Value(Value::I64(0))
                }
                WAIT_TIMEOUT => StepInput::Thrown(make_timeout_exception(ctx, module)),
                _ => StepInput::Value(Value::I64(1)),
            },
        };
        if let Some(root) = slot.target_root {
            ctx.heap().unpin_root(root);
        }
        input
    }

    pub(crate) fn deliver_awaited_task_value(
        &self,
        ctx: &VmContext,
        module: &Module,
        target_task_id: u64,
        target: &ObjRef,
    ) -> StepInput {
        let status = self.tasks.with_mut(target_task_id, |rec| {
            rec.exception_observed = true;
            rec.status
        });
        let Some(status) = status else {
            return StepInput::Value(Value::Null);
        };
        match status {
            TASK_COMPLETED => StepInput::Value(read_task_field(target, "_result")),
            TASK_FAULTED | TASK_CANCELED => {
                let exception = read_task_field(target, "_exception");
                let exc = if matches!(exception, Value::Null) {
                    make_canceled_exception(ctx, module)
                } else {
                    exception
                };
                stitch_awaiter_stack_trace(&exc, ctx, module);
                StepInput::Thrown(exc)
            }
            _ => StepInput::Value(Value::Null),
        }
    }

    /// Execute one scheduling quantum of `task_id` on `ctx`.
    pub(crate) fn run_task_quantum(&self, ctx: &VmContext, module: &Module, task_id: u64) -> Result<()> {
        let taken = self.tasks.with_mut(task_id, |rec| {
            if is_terminal_status(rec.status) {
                return None;
            }
            rec.status = TASK_RUNNING;
            let entry = std::mem::replace(&mut rec.entry, TaskEntry::None);
            Some((entry, rec.cancel_requested, rec.cancel_node_id))
        });
        let Some(Some((entry, cancel_req, cancel_nid))) = taken else {
            return Ok(());
        };

        let cancel_shielded = matches!(
            &entry,
            TaskEntry::Continuation {
                cancel_shielded: true,
                ..
            }
        );
        let _guard = TaskQuantumGuard::enter(ctx, task_id, cancel_shielded);

        let step_result: ContinuationStep = match entry {
            TaskEntry::None | TaskEntry::Promise => return Ok(()),
            TaskEntry::InitialCallable { fn_id, args_root } => {
                if cancel_req || self.is_cancel_node_canceled(cancel_nid) {
                    if let Some(h) = args_root {
                        ctx.heap().unpin_root(h);
                    }
                    let exc = make_canceled_exception(ctx, module);
                    self.complete_task(ctx, module, task_id, ExecOutcome::Thrown(exc));
                    return Ok(());
                }
                let args_vec = match args_root {
                    None => Vec::new(),
                    Some(h) => {
                        let val = ctx.heap().read_root(h);
                        ctx.heap().unpin_root(h);
                        match val {
                            Some(env_arr @ Value::Array(_)) => vec![env_arr],
                            _ => Vec::new(),
                        }
                    }
                };
                let _arg_pins = ctx.heap().pin_all(args_vec.iter().copied());
                let Some(func) = ctx
                    .core()
                    .runtime()
                    .callable_fn(crate::object::tokens::FnId(fn_id))
                    .or_else(|| fn_by_id(ctx.funcs(), module, fn_id))
                else {
                    bail!("TaskRuntime: unknown spawned FnId {fn_id}");
                };
                let arena_mark = ctx.exec().struct_arena_mark();
                let fid = ctx.exec().next_frame_id();
                let invoke_res = crate::exec::indirect_return::invoke(
                    ctx,
                    module,
                    func,
                    fn_id as usize,
                    fid,
                    args_vec,
                );
                ctx.exec().truncate_struct_arena(arena_mark);
                let outcome = invoke_res?;
                if matches!(outcome, ExecOutcome::Suspended) {
                    let Some((head, _)) = ctx.exec().take_async_cont() else {
                        bail!("spawned task suspended without continuation chain");
                    };
                    ContinuationStep::Yielded { head }
                } else {
                    ContinuationStep::Completed(outcome)
                }
            }
            TaskEntry::Continuation {
                cont_root,
                wait_slot_id,
                ..
            } => {
                let cont_val = ctx.heap().read_root(cont_root);
                let Some(Value::Object(head)) = cont_val else {
                    ctx.heap().unpin_root(cont_root);
                    bail!("TaskRuntime: corrupt continuation root for task {task_id}");
                };
                let input = self.resolve_wait_slot_input(ctx, module, wait_slot_id);
                ctx.heap().unpin_root(cont_root);
                resume_continuation_with_input(ctx, module, head, input)?
            }
        };

        match step_result {
            ContinuationStep::Completed(outcome) => {
                self.complete_task(ctx, module, task_id, outcome);
            }
            ContinuationStep::Yielded { head } => {
                let (slot_id, next_head) = peel_park_sentinel(head)?;
                let Some(rem_head) = next_head else {
                    self.complete_task(ctx, module, task_id, ExecOutcome::Returned(None));
                    return Ok(());
                };
                let cont_root = ctx.heap().pin_persistent_root(Value::Object(rem_head));
                self.tasks.with_mut(task_id, |rec| {
                    rec.entry = TaskEntry::Continuation {
                        cont_root,
                        wait_slot_id: slot_id,
                        cancel_shielded: ctx.exec().is_cancel_shielded(),
                    };
                });
                if slot_id == 0 {
                    ctx.exec().push_local_ready(task_id);
                } else {
                    let already_woken = self
                        .wait_slots
                        .with(slot_id, |slot| {
                            slot.park_state
                                .compare_exchange(
                                    PARK_UNWINDING,
                                    PARK_PARKED,
                                    Ordering::AcqRel,
                                    Ordering::Acquire,
                                )
                                .is_err()
                        })
                        .unwrap_or(true);
                    if already_woken {
                        self.wait_slots.with(slot_id, |slot| {
                            slot.park_state.store(PARK_WOKEN_BEFORE_PARK, Ordering::Release);
                        });
                        ctx.exec().push_local_ready(task_id);
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn complete_task(
        &self,
        ctx: &VmContext,
        module: &Module,
        task_id: u64,
        outcome: ExecOutcome,
    ) {
        let mut pinned_result = ctx.heap().pinned_roots();
        let (final_status, res_val, exc_val) = match outcome {
            ExecOutcome::Returned(v) => {
                let val = v.unwrap_or(Value::Null);
                pinned_result.pin(val);
                (TASK_COMPLETED, val, Value::Null)
            }
            ExecOutcome::Thrown(exc) => {
                pinned_result.pin(exc);
                let is_canc = is_operation_canceled_exception(&exc, ctx, module)
                    && self
                        .tasks
                        .with(task_id, |rec| {
                            rec.cancel_requested
                                || self.is_cancel_node_canceled(rec.active_cancel_node_id)
                        })
                        .unwrap_or(false);
                let st = if is_canc { TASK_CANCELED } else { TASK_FAULTED };
                (st, Value::Null, exc)
            }
            ExecOutcome::Suspended => (TASK_COMPLETED, Value::Null, Value::Null),
        };

        // Claim -> write field -> publish terminal status (see `promise_complete`): an observer
        // must never see a terminal status before `_result` / `_exception` is written.
        let claimed = self.tasks.with_mut(task_id, |rec| {
            if is_terminal_status(rec.status) || rec.completing {
                return None;
            }
            rec.completing = true;
            Some(rec.task_obj_root)
        });
        let Some(task_root_opt) = claimed.flatten() else {
            return;
        };
        if let Some(root) = task_root_opt {
            if let Some(Value::Object(task_obj)) = ctx.heap().read_root(root) {
                if final_status == TASK_COMPLETED {
                    write_task_field(ctx, &task_obj, "_result", &res_val);
                } else {
                    write_task_field(ctx, &task_obj, "_exception", &exc_val);
                }
            }
        }
        let settled = self.tasks.with_mut(task_id, |rec| {
            rec.completion_order = self.next_completion.fetch_add(1, Ordering::Relaxed);
            rec.status = final_status;
            let waiters = std::mem::take(&mut rec.waiters);
            (
                rec.scope_id,
                waiters,
                rec.detached,
                rec.task_obj_root.take(),
                rec.cancel_node_id,
            )
        });
        let Some((scope_id, waiters, detached, root, cancel_node_id)) = settled else {
            return;
        };

        self.release_cancel_owner(cancel_node_id);

        if detached {
            self.active_detached.fetch_sub(1, Ordering::AcqRel);
        }

        for (slot_id, hint) in waiters {
            self.win_wait_slot(slot_id, WAIT_READY, hint);
        }

        if scope_id != 0 {
            self.on_scope_child_settled(ctx, scope_id, task_id, final_status, exc_val);
        }
        if let Some(root) = root {
            ctx.heap().unpin_root(root);
        }
        self.driver_cv.notify_all();
    }

    fn on_scope_child_settled(
        &self,
        ctx: &VmContext,
        scope_id: u64,
        child_task_id: u64,
        final_status: u8,
        exc_val: Value,
    ) {
        let mut cancel_node_to_cascade = 0u64;
        let mut join_slot_to_wake = 0u64;

        let fault_root = if final_status == TASK_FAULTED && !matches!(exc_val, Value::Null) {
            Some(ctx.heap().pin_persistent_root(exc_val))
        } else {
            None
        };

        let found = self.scopes.with_mut(scope_id, |scope| {
            scope.active_children = scope.active_children.saturating_sub(1);
            if let Some(eroot) = fault_root {
                let was_empty = scope.faulted_children.is_empty();
                if !was_empty && scope.closing {
                    scope.cleanup_error_count = scope.cleanup_error_count.saturating_add(1);
                }
                scope.faulted_children.push((child_task_id, eroot));
                if !scope.supervise && !scope.canceled {
                    scope.canceled = true;
                    cancel_node_to_cascade = scope.cancel_node_id;
                }
            }
            if scope.active_children == 0 {
                if let Some(jslot) = scope.join_wait_slot.take() {
                    join_slot_to_wake = jslot;
                }
            }
        });

        if found.is_none() {
            if let Some(eroot) = fault_root {
                ctx.heap().unpin_root(eroot);
            }
        }
        if cancel_node_to_cascade != 0 {
            self.cancel_node_cascade(cancel_node_to_cascade);
        }
        if join_slot_to_wake != 0 {
            self.win_wait_slot(join_slot_to_wake, WAIT_READY, 0);
        }
    }

    /// Drive a top-level suspended continuation (`async Main`, `[Test] async void`, REPL, `sync <call>`)
    /// interleaved with all queued `Task`s until the root continuation itself finishes.
    pub(crate) fn drive_root_continuation(
        &self,
        ctx: &VmContext,
        module: &Module,
    ) -> Result<ExecOutcome> {
        let Some((initial_head, _)) = ctx.exec().take_async_cont() else {
            bail!("drive_root_continuation called without pending async_cont");
        };
        let saved_task = ctx.exec().set_current_task_id(0);
        let res = self.drive_root_loop(ctx, module, initial_head);
        ctx.exec().set_current_task_id(saved_task);
        res
    }

    fn drive_root_loop(
        &self,
        ctx: &VmContext,
        module: &Module,
        initial_head: ObjRef,
    ) -> Result<ExecOutcome> {
        let (root_slot_id, next_opt) = peel_park_sentinel(initial_head)?;
        let Some(first_head) = next_opt else {
            return Ok(ExecOutcome::Returned(None));
        };
        let root_cont_pin = ctx.heap().pin_persistent_root(Value::Object(first_head));
        let result = self.resume_root_loop(ctx, module, root_cont_pin, root_slot_id);
        ctx.heap().unpin_root(root_cont_pin);
        result
    }

    fn resume_root_loop(
        &self,
        ctx: &VmContext,
        module: &Module,
        root_cont_pin: crate::gc::RootHandle,
        mut root_slot_id: u64,
    ) -> Result<ExecOutcome> {
        let mut root_sync_waiter: Option<std::sync::Arc<SyncWaiter>> = None;
        if root_slot_id != 0 {
            let sw = std::sync::Arc::new(SyncWaiter::default());
            self.attach_sync_waiter_to_slot(root_slot_id, std::sync::Arc::clone(&sw));
            root_sync_waiter = Some(sw);
        }

        loop {
            self.poll_timers();

            let root_ready = root_slot_id == 0
                || self
                    .wait_slots
                    .with(root_slot_id, |s| s.outcome().0 != WAIT_WAITING)
                    .unwrap_or(true);

            if root_ready {
                // A root yield gives a ready task a quantum, including the initial yield.
                if root_slot_id == 0 {
                    if let Some(tid) = self.pop_next_ready(ctx) {
                        self.run_task_quantum(ctx, module, tid)?;
                    }
                }
                let head_val = ctx.heap().read_root(root_cont_pin);
                let Some(Value::Object(head_obj)) = head_val else {
                    bail!("drive_root_loop: lost root continuation");
                };
                let input = self.resolve_wait_slot_input(ctx, module, root_slot_id);
                root_sync_waiter = None;
                // ActiveAsyncParentGuard takes over tracing the resumed chain.
                ctx.heap().replace_root(root_cont_pin, Value::Null);
                match resume_continuation_with_input(ctx, module, head_obj, input)? {
                    ContinuationStep::Completed(outcome) => return Ok(outcome),
                    ContinuationStep::Yielded { head } => {
                        let (next_slot, next_head_opt) = peel_park_sentinel(head)?;
                        let Some(nh) = next_head_opt else {
                            return Ok(ExecOutcome::Returned(None));
                        };
                        ctx.heap().replace_root(root_cont_pin, Value::Object(nh));
                        root_slot_id = next_slot;
                        if root_slot_id != 0 {
                            let sw = std::sync::Arc::new(SyncWaiter::default());
                            self.attach_sync_waiter_to_slot(root_slot_id, std::sync::Arc::clone(&sw));
                            root_sync_waiter = Some(sw);
                        }
                        continue;
                    }
                }
            }

            if let Some(tid) = self.pop_next_ready(ctx) {
                self.run_task_quantum(ctx, module, tid)?;
                continue;
            }

            // Nothing ready right now: park at GC safepoint until either a ready task is enqueued,
            // a timer fires, or `root_sync_waiter` is notified.
            self.wait_for_activity(ctx, root_slot_id, root_sync_waiter.as_deref());
        }
    }

    /// Synchronous bridge for `sync <task>` / `Task.BlockOn(task)`.
    pub(crate) fn drive_until_task_done(
        &self,
        ctx: &VmContext,
        module: &Module,
        target_task_id: u64,
        target: &ObjRef,
    ) -> Result<StepInput> {
        let saved_task = ctx.exec().set_current_task_id(0);
        let res = (|| -> Result<StepInput> {
            loop {
                self.poll_timers();
                let done = self
                    .tasks
                    .with(target_task_id, |r| is_terminal_status(r.status))
                    .unwrap_or(true);
                if done {
                    return Ok(self.deliver_awaited_task_value(ctx, module, target_task_id, target));
                }
                if let Some(tid) = self.pop_next_ready(ctx) {
                    self.run_task_quantum(ctx, module, tid)?;
                    continue;
                }
                self.wait_for_task_or_activity(ctx, target_task_id);
            }
        })();
        ctx.exec().set_current_task_id(saved_task);
        res
    }

    /// On process/entry exit (`invoke_entry`), cancel all remaining detached tasks and give them
    /// a bounded cooperative grace window (`50ms`) to flush cleanup without blocking exit forever.
    pub(crate) fn shutdown_detached_tasks(&self, ctx: &VmContext, module: &Module) {
        if self.active_detached.load(Ordering::Acquire) == 0 {
            return;
        }
        let detached_ids = self
            .tasks
            .collect_ids(|r| r.detached && !is_terminal_status(r.status));
        for tid in detached_ids {
            self.cancel_single_task(tid);
        }
        let grace_deadline = monotonic_ns().saturating_add(50_000_000);
        let saved_task = ctx.exec().set_current_task_id(0);
        while self.active_detached.load(Ordering::Acquire) > 0 && monotonic_ns() < grace_deadline {
            self.poll_timers();
            if let Some(tid) = self.pop_next_ready(ctx) {
                let _ = self.run_task_quantum(ctx, module, tid);
            } else {
                break;
            }
        }
        ctx.exec().set_current_task_id(saved_task);
    }

    fn attach_sync_waiter_to_slot(&self, slot_id: u64, sw: std::sync::Arc<SyncWaiter>) {
        let already_won = self
            .wait_slots
            .with_mut(slot_id, |slot| {
                if slot.outcome().0 != WAIT_WAITING {
                    true
                } else {
                    slot.sync_waiter = Some(std::sync::Arc::clone(&sw));
                    slot.park_state.store(PARK_PARKED, Ordering::Release);
                    false
                }
            })
            .unwrap_or(true);
        if already_won {
            sw.notify();
        }
    }

    fn wait_for_activity(
        &self,
        ctx: &VmContext,
        root_slot_id: u64,
        _sw: Option<&SyncWaiter>,
    ) {
        let _park = crate::threads::safepoint::NativeParkGuard::enter(ctx);
        let mut g = self.driver_lock.lock();
        let root_done = root_slot_id == 0
            || self
                .wait_slots
                .with(root_slot_id, |s| s.outcome().0 != WAIT_WAITING)
                .unwrap_or(true);
        if root_done || !self.global_ready.lock().is_empty() {
            return;
        }
        self.driver_cv
            .wait_for(&mut g, std::time::Duration::from_millis(2));
    }

    fn wait_for_task_or_activity(&self, ctx: &VmContext, target_task_id: u64) {
        let _park = crate::threads::safepoint::NativeParkGuard::enter(ctx);
        let mut g = self.driver_lock.lock();
        let done = self
            .tasks
            .with(target_task_id, |r| is_terminal_status(r.status))
            .unwrap_or(true);
        if done || !self.global_ready.lock().is_empty() {
            return;
        }
        self.driver_cv
            .wait_for(&mut g, std::time::Duration::from_millis(2));
    }
}
