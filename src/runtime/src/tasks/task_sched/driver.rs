//! Quantum execution, continuation parking/resumption, root/sync driving loops,
//! and detached task shutdown for `TaskRuntime`.

use crate::tasks::async_cont::{
    peel_park_sentinel, resume_continuation_with_input, ContinuationStep, StepInput,
};
use crate::exec::exception::{make_stdlib_exception, populate_stack_trace, read_stack_trace};
use crate::exec::outcome::ExecOutcome;
use crate::exec::stack::format_stack_trace;
use crate::gc::PersistentRoot;
use crate::metadata::dispatch::fn_by_id;
use crate::metadata::Module;
use crate::object::{store_field_slot, tokens::TypeKeyCell, ObjRef, Value};
use crate::vm::VmContext;
use anyhow::{bail, Result};
use std::sync::atomic::Ordering;

use super::timer::{monotonic_ns, TimerTarget};
use super::types::{
    is_terminal_status, TaskEntry, WaitKind, TASK_CANCELED, TASK_COMPLETED, TASK_FAULTED,
    WAIT_CANCELED, WAIT_READY, WAIT_TIMEOUT,
};
use super::{read_task_field, TaskRuntime};

const SPAWNED_TRACE_DIVIDER: &str = "\n--- End of stack trace from spawned task ---\n";

struct TaskQuantumGuard<'a> {
    exec: &'a crate::exec::ThreadExecState,
    prev_task: u64,
    prev_shield: bool,
}

impl<'a> TaskQuantumGuard<'a> {
    fn enter(exec: &'a crate::exec::ThreadExecState, task_id: u64, cancel_shielded: bool) -> Self {
        let prev_task = exec.set_current_task_id(task_id);
        let prev_shield = exec.is_cancel_shielded();
        exec.exit_cancel_shield(cancel_shielded);
        Self {
            exec,
            prev_task,
            prev_shield,
        }
    }
}

impl Drop for TaskQuantumGuard<'_> {
    fn drop(&mut self) {
        self.exec.exit_cancel_shield(self.prev_shield);
        self.exec.set_current_task_id(self.prev_task);
    }
}

fn is_operation_canceled_exception(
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
fn stitch_awaiter_stack_trace(exc: &Value, ctx: &VmContext, module: &Module) {
    let Value::Object(rc) = exc else {
        return;
    };
    let Some(existing) = read_stack_trace(exc, ctx, module) else {
        populate_stack_trace(exc, ctx, module);
        return;
    };
    let frames = ctx.exec().logical_stack();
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

impl TaskRuntime {
    /// Transfer the pin to the task before parking. If the record is gone,
    /// release both the continuation and the wait target outside the shard lock.
    pub(super) fn save_or_retire(
        &self,
        heap: &crate::gc::Heap,
        task_id: u64,
        cont_root: crate::gc::RootHandle,
        slot_id: u64,
        cancel_shielded: bool,
    ) -> bool {
        if self.tasks.save_continuation(task_id, cont_root, slot_id, cancel_shielded) {
            return true;
        }
        heap.unpin_root(cont_root);
        if slot_id != 0 {
            drop(self.retire_wait(heap, slot_id));
        }
        false
    }

    /// Poll due timers synchronously (needed on single-threaded / wasm32 and to avoid wakeup lag).
    #[inline]
    pub(crate) fn poll_timers(&self) {
        if self.timers.has_armed_timers() {
            self.poll_timers_at(monotonic_ns());
        }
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
        let Some(slot) = self.retire_wait(ctx.heap(), slot_id) else {
            return StepInput::Value(Value::Null);
        };
        let (winner, hint) = slot.outcome;
        match slot.kind {
            WaitKind::SingleTask {
                target_task_id,
                rethrow,
            } => {
                if rethrow {
                    match winner {
                        WAIT_CANCELED => StepInput::Thrown(make_canceled_exception(ctx, module)),
                        WAIT_TIMEOUT => StepInput::Thrown(make_timeout_exception(ctx, module)),
                        _ => match slot.target.read() {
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
            WaitKind::Each(queue) => {
                let mut state = queue.state.lock();
                if state.waiting == Some(slot_id) {
                    state.waiting = None;
                }
                let code = match winner {
                    WAIT_CANCELED => -2,
                    WAIT_TIMEOUT => -3,
                    _ => state.ready.pop_front().map_or(-1, |(_, index)| index as i64),
                };
                StepInput::Value(Value::I64(code))
            }
            WaitKind::Group(group) => {
                // Wake delivery may be reordered across producers. Resolve by publication order.
                let code = match winner {
                    WAIT_READY if hint == u32::MAX => -1,
                    WAIT_READY => self.first_settled(&group.targets, |s| group.mode.selects(s))
                        .map_or(hint as i64, |index| index as i64),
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
            WaitKind::SignalWait { .. } => match winner {
                WAIT_CANCELED => StepInput::Thrown(make_canceled_exception(ctx, module)),
                WAIT_TIMEOUT if hint == 1 => {
                    // `hint == 1` marks the Selector's own `SelectTimer` arm rather than an ambient `Task.Timeout`.
                    StepInput::Value(Value::I64(0))
                }
                WAIT_TIMEOUT => StepInput::Thrown(make_timeout_exception(ctx, module)),
                _ => StepInput::Value(Value::I64(1)),
            },
            WaitKind::MonitorWait { ready_value, .. } => match winner {
                WAIT_CANCELED => StepInput::Thrown(make_canceled_exception(ctx, module)),
                WAIT_TIMEOUT if hint == 1 => StepInput::Value(Value::Bool(false)),
                WAIT_TIMEOUT => StepInput::Thrown(make_timeout_exception(ctx, module)),
                _ => StepInput::Value(Value::Bool(ready_value)),
            },
            WaitKind::IoWait { .. } => match winner {
                WAIT_CANCELED => StepInput::Thrown(make_canceled_exception(ctx, module)),
                WAIT_TIMEOUT if hint == 1 => StepInput::Value(Value::I64(-1)),
                WAIT_TIMEOUT => StepInput::Thrown(make_timeout_exception(ctx, module)),
                WAIT_READY if hint == 1 => StepInput::Value(Value::I64(0)),
                _ => StepInput::Value(Value::I64(1)),
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn resolve_wait_slot_input_for_test(
        &self,
        ctx: &VmContext,
        module: &Module,
        slot_id: u64,
    ) -> Option<StepInput> {
        if !self.wait_slots.ready(slot_id) {
            return None;
        }
        Some(self.resolve_wait_slot_input(ctx, module, slot_id))
    }

    pub(crate) fn deliver_awaited_task_value(
        &self,
        ctx: &VmContext,
        module: &Module,
        target_task_id: u64,
        target: &ObjRef,
    ) -> StepInput {
        let Some((status, first_observer)) = self.tasks.observe_terminal_with_first(target_task_id) else {
            let status = match read_task_field(target, "_id") {
                Value::I64(id) => super::types::presettled_status(id as u64).unwrap_or(TASK_COMPLETED),
                _ => TASK_COMPLETED,
            };
            return Self::terminal_input(ctx, module, target, status, false);
        };
        Self::terminal_input(ctx, module, target, status, first_observer)
    }

    pub(super) fn terminal_input(
        ctx: &VmContext, module: &Module, target: &ObjRef, status: u8, stitch_trace: bool,
    ) -> StepInput {
        debug_assert!(is_terminal_status(status));
        match status {
            TASK_COMPLETED => StepInput::Value(read_task_field(target, "_result")),
            TASK_FAULTED | TASK_CANCELED => {
                let exception = read_task_field(target, "_exception");
                let exc = if matches!(exception, Value::Null) {
                    make_canceled_exception(ctx, module)
                } else {
                    exception
                };
                if stitch_trace {
                    stitch_awaiter_stack_trace(&exc, ctx, module);
                }
                StepInput::Thrown(exc)
            }
            _ => StepInput::Value(Value::Null),
        }
    }

    /// Execute one scheduling quantum of `task_id` on `ctx`.
    pub(crate) fn run_task_quantum(&self, ctx: &VmContext, module: &Module, task_id: u64) -> Result<()> {
        let Some((entry, cancel_req, cancel_nid)) = self.tasks.take_quantum(task_id) else {
            return Ok(());
        };

        self.run_claimed_quantum(ctx, module, task_id, entry, cancel_req, cancel_nid)
            .inspect_err(|error| {
                // This is a VM failure. Publish the fatal flag before waking waiters,
                // and never introduce a managed exception into the enclosing scope.
                self.fail_task(ctx, task_id, &error.to_string());
            })
    }

    fn run_claimed_quantum(
        &self,
        ctx: &VmContext,
        module: &Module,
        task_id: u64,
        entry: TaskEntry,
        cancel_req: bool,
        cancel_nid: u64,
    ) -> Result<()> {
        let cancel_shielded = matches!(
            &entry,
            TaskEntry::Continuation {
                cancel_shielded: true,
                ..
            }
        );
        let _guard = TaskQuantumGuard::enter(ctx.exec(), task_id, cancel_shielded);

        let step_result: ContinuationStep = match entry {
            TaskEntry::None | TaskEntry::Promise | TaskEntry::DelayTimer { .. } => return Ok(()),
            TaskEntry::InitialCallable { fn_id, args_root } => {
                let root = PersistentRoot::adopt(ctx.heap(), args_root);
                if cancel_req || self.cancellation.is_canceled(cancel_nid) {
                    drop(root);
                    let exc = make_canceled_exception(ctx, module);
                    self.complete_task(ctx, module, task_id, ExecOutcome::Thrown(exc));
                    return Ok(());
                }
                // Keep the original persistent root across lookup, invocation and error exits.
                let environment = root.read().filter(|v| matches!(v, Value::Array(_)));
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
                let invoke_res = crate::exec::indirect_return::invoke_task(
                    ctx,
                    module,
                    func,
                    fn_id as usize,
                    fid,
                    environment,
                );
                ctx.exec().truncate_struct_arena(arena_mark);
                let outcome = invoke_res?;
                if matches!(outcome, ExecOutcome::Suspended) {
                    let Some((wait_slot_id, cont)) = ctx.exec().take_async_suspend() else {
                        bail!("spawned task suspended without continuation chain");
                    };
                    ContinuationStep::Yielded {
                        wait_slot_id,
                        head: cont.map(|(head, _)| head),
                    }
                } else {
                    ContinuationStep::Completed(outcome)
                }
            }
            TaskEntry::Continuation {
                cont_root,
                wait_slot_id,
                ..
            } => {
                let continuation = PersistentRoot::adopt(ctx.heap(), Some(cont_root));
                let Some(Value::Object(head)) = continuation.read() else {
                    drop(self.retire_wait(ctx.heap(), wait_slot_id));
                    bail!("TaskRuntime: corrupt continuation root for task {task_id}");
                };
                let input = self.resolve_wait_slot_input(ctx, module, wait_slot_id);
                drop(continuation);
                resume_continuation_with_input(ctx, module, head, input)?
            }
        };

        match step_result {
            ContinuationStep::Completed(outcome) => {
                self.complete_task(ctx, module, task_id, outcome);
            }
            ContinuationStep::Yielded { wait_slot_id, head } => {
                ctx.counters().async_suspensions.fetch_add(1, Ordering::Relaxed);
                let Some((slot_id, rem_head)) = self.take_parked_frame(ctx.heap(), wait_slot_id, head)? else {
                    self.complete_task(ctx, module, task_id, ExecOutcome::Returned(None));
                    return Ok(());
                };
                let cont_root = ctx.heap().pin_persistent_root(Value::Object(rem_head));
                if !self.save_or_retire(
                    ctx.heap(), task_id, cont_root, slot_id, ctx.exec().is_cancel_shielded(),
                ) {
                    return Ok(());
                }
                if slot_id == 0 || !self.wait_slots.park(slot_id) {
                    self.schedule_local(ctx.exec(), task_id);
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
        if crate::exec::stack_guard::is_fatal(ctx) {
            self.settle_task(ctx, task_id, TASK_FAULTED, Value::Null);
            return;
        }
        let mut pinned_result = ctx.exec().scoped_roots();
        let (final_status, payload) = match outcome {
            ExecOutcome::Returned(v) => {
                let val = v.unwrap_or(Value::Null);
                pinned_result.pin(val);
                (TASK_COMPLETED, val)
            }
            ExecOutcome::Thrown(exc) => {
                pinned_result.pin(exc);
                let is_canc = is_operation_canceled_exception(&exc, ctx, module)
                    && self
                        .tasks
                        .with(task_id, |rec| {
                            // A RunBlocking promise has no cancellation subtree.
                            (matches!(rec.entry, TaskEntry::Promise) || rec.cancel_requested, rec.active_cancel_node_id)
                        })
                        .is_some_and(|(requested, node)| requested || self.cancellation.is_canceled(node));
                let st = if is_canc { TASK_CANCELED } else { TASK_FAULTED };
                (st, exc)
            }
            ExecOutcome::Suspended => {
                self.fail_task(ctx, task_id, "suspended task reached terminal publication");
                return;
            }
        };

        self.settle_task(ctx, task_id, final_status, payload);
    }

    pub(crate) fn fail_task(&self, ctx: &VmContext, task_id: u64, message: &str) {
        if !crate::exec::stack_guard::is_fatal(ctx) {
            let _ = crate::exec::stack_guard::fatal_error(ctx, message);
        }
        self.settle_task(ctx, task_id, TASK_FAULTED, Value::Null);
    }

    fn settle_task(&self, ctx: &VmContext, task_id: u64, status: u8, payload: Value) {
        let heap = ctx.heap();
        let Some(claim) = self.tasks.claim(task_id, false) else {
            return;
        };
        let target = match claim.root.and_then(|root| heap.read_root(root)) {
            Some(Value::Object(target)) => Some(target),
            _ => None,
        };
        self.publish_completion(heap, Some(ctx.exec()), claim, target, status, payload);
    }

    /// Drive a top-level suspended continuation (`async Main`, `[Test] async void`, REPL, `sync <call>`)
    /// interleaved with all queued `Task`s until the root continuation itself finishes.
    pub(crate) fn drive_root_continuation(
        &self,
        ctx: &VmContext,
        module: &Module,
    ) -> Result<ExecOutcome> {
        let Some((initial_slot, initial_cont)) = ctx.exec().take_async_suspend() else {
            bail!("drive_root_continuation called without pending async_cont");
        };
        let nested_root = ctx.exec().is_driving_scheduler();
        let saved_task = ctx.exec().set_current_task_id(0);
        let saved_root_owner = if nested_root {
            ctx.exec().set_current_root_owner_id(self.alloc_id_for(ctx.exec()))
        } else {
            ctx.exec().current_root_owner_id()
        };
        ctx.exec().enter_scheduler_driver();
        let res = self.drive_root_loop(ctx, module, initial_slot, initial_cont.map(|(h, _)| h));
        ctx.exec().exit_scheduler_driver();
        self.flush_thread_ready(ctx.exec());
        if nested_root {
            ctx.exec().set_current_root_owner_id(saved_root_owner);
        }
        ctx.exec().set_current_task_id(saved_task);
        res
    }

    // A sentinel with no caller cannot hand its wait off to a resumer.
    fn take_parked_frame(
        &self,
        heap: &crate::gc::Heap,
        wait_slot_id: u64,
        head_opt: Option<ObjRef>,
    ) -> Result<Option<(u64, ObjRef)>> {
        let Some(head) = head_opt else {
            if wait_slot_id != 0 {
                drop(self.retire_wait(heap, wait_slot_id));
            }
            return Ok(None);
        };
        if wait_slot_id != 0 {
            return Ok(Some((wait_slot_id, head)));
        }
        let (slot, frame) = peel_park_sentinel(head)?;
        if frame.is_none() && slot != 0 {
            drop(self.retire_wait(heap, slot));
        }
        Ok(frame.map(|h| (slot, h)))
    }

    fn drive_root_loop(
        &self,
        ctx: &VmContext,
        module: &Module,
        initial_slot: u64,
        initial_head: Option<ObjRef>,
    ) -> Result<ExecOutcome> {
        let Some((mut root_slot_id, first_head)) = self.take_parked_frame(ctx.heap(), initial_slot, initial_head)? else {
            return Ok(ExecOutcome::Returned(None));
        };
        let mut continuation = PersistentRoot::empty(ctx.heap());
        continuation.store(Value::Object(first_head));

        loop {
            // A different worker can terminate the VM while this driver is parked.
            if let Err(report) = crate::exec::stack_guard::ensure_running(ctx) {
                if root_slot_id != 0 {
                    drop(self.retire_wait(ctx.heap(), root_slot_id));
                }
                return Err(anyhow::Error::msg(report));
            }
            self.poll_timers();
            let can_drain_cbs = self.drain_fired_callbacks(ctx, module);

            let root_ready = self.wait_slots.ready(root_slot_id);

            if root_ready {
                // A root yield gives a ready task a quantum, including the initial yield.
                if root_slot_id == 0 {
                    self.publish_local_excess(ctx.exec());
                    if let Some(tid) = self.ready.next(ctx.exec()) {
                        self.run_task_quantum(ctx, module, tid)?;
                    }
                }
                let head_val = continuation.read();
                let Some(Value::Object(head_obj)) = head_val else {
                    if root_slot_id != 0 {
                        drop(self.retire_wait(ctx.heap(), root_slot_id));
                    }
                    bail!("drive_root_loop: lost root continuation");
                };
                let input = self.resolve_wait_slot_input(ctx, module, root_slot_id);
                // ActiveAsyncParentGuard takes over tracing the resumed chain.
                continuation.store(Value::Null);
                match resume_continuation_with_input(ctx, module, head_obj, input)? {
                    ContinuationStep::Completed(outcome) => return Ok(outcome),
                    ContinuationStep::Yielded { wait_slot_id, head } => {
                        let Some((next_slot, nh)) = self.take_parked_frame(ctx.heap(), wait_slot_id, head)? else {
                            return Ok(ExecOutcome::Returned(None));
                        };
                        continuation.store(Value::Object(nh));
                        root_slot_id = next_slot;
                        continue;
                    }
                }
            }

            self.publish_local_excess(ctx.exec());
            if let Some(tid) = self.ready.next(ctx.exec()) {
                // The root still owns this wait even if the failing task woke it.
                self.run_task_quantum(ctx, module, tid).inspect_err(|_| {
                    drop(self.retire_wait(ctx.heap(), root_slot_id));
                })?;
                continue;
            }

            // Nothing ready right now: park at GC safepoint until either a ready task is enqueued,
            // a timer fires, or the root slot settles.
            self.wait_for_activity(ctx, root_slot_id, can_drain_cbs);
        }
    }

    /// Drive any queued cancellation callbacks triggered asynchronously (e.g. `CancelAfter`).
    /// Returns `false` only when callbacks are pending but no managed drainer exists in `module`,
    /// so wait loops avoid busy-spinning in bare runtime unit tests.
    pub(super) fn drain_fired_callbacks(&self, ctx: &VmContext, module: &Module) -> bool {
        const DRAIN_FN: &str = "Std.Threading.Cancellation.DrainFiredCallbacks$0";
        if !self.has_pending_callbacks() {
            return true;
        }
        let lazy_holder;
        let func = if let Some((_, f)) = module.function_row(DRAIN_FN) {
            f
        } else if let Some(lazy) = ctx.loader().try_lookup_function(DRAIN_FN) {
            lazy_holder = lazy;
            &*lazy_holder
        } else {
            return false;
        };
        let _ = crate::exec::invoke(ctx, module, func, &[]);
        true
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
        ctx.exec().enter_scheduler_driver();
        let watch_slot_id = self.alloc_id();
        self.wait_slots.insert(
            watch_slot_id,
            super::types::WaitSlot::new(
                0,
                WaitKind::SingleTask {
                    target_task_id,
                    rethrow: false,
                },
                0,
            ),
        );
        if !self.tasks.subscribe(target_task_id, watch_slot_id, 0) {
            self.win_wait_slot(watch_slot_id, WAIT_READY, 0);
        }
        let res = (|| -> Result<StepInput> {
            loop {
                crate::exec::stack_guard::ensure_running(ctx).map_err(anyhow::Error::msg)?;
                self.poll_timers();
                let can_drain_cbs = self.drain_fired_callbacks(ctx, module);
                let done = self
                    .tasks
                    .with(target_task_id, |r| is_terminal_status(r.status))
                    .unwrap_or(true);
                if done {
                    return Ok(self.deliver_awaited_task_value(ctx, module, target_task_id, target));
                }
                self.publish_local_excess(ctx.exec());
                if let Some(tid) = self.ready.next(ctx.exec()) {
                    self.run_task_quantum(ctx, module, tid)?;
                    continue;
                }
                self.wait_for_task_or_activity(ctx, target_task_id, can_drain_cbs);
            }
        })();
        drop(self.retire_wait(ctx.heap(), watch_slot_id));
        ctx.exec().exit_scheduler_driver();
        self.flush_thread_ready(ctx.exec());
        ctx.exec().set_current_task_id(saved_task);
        res
    }

    /// On process/entry exit (`invoke_entry`), cancel all remaining spawned tasks (detached or
    /// un-awaited free `async` tasks) and give them a bounded cooperative grace window (`50ms`).
    pub(crate) fn shutdown_detached_tasks(&self, ctx: &VmContext, module: &Module) {
        if self.active_spawned.load(Ordering::Acquire) == 0 {
            return;
        }
        let active_ids = self.tasks.active_spawned_ids();
        for tid in active_ids {
            self.cancel_single_task(tid);
        }
        let grace_deadline = monotonic_ns().saturating_add(50_000_000);
        let saved_task = ctx.exec().set_current_task_id(0);
        ctx.exec().enter_scheduler_driver();
        while self.active_spawned.load(Ordering::Acquire) > 0
            && !crate::exec::stack_guard::is_fatal(ctx)
            && monotonic_ns() < grace_deadline
        {
            self.poll_timers();
            let _ = self.drain_fired_callbacks(ctx, module);
            if let Some(tid) = self.ready.next(ctx.exec()) {
                if self.run_task_quantum(ctx, module, tid).is_err() {
                    // run_task_quantum published the fatal report. Restore the carrier below.
                    break;
                }
            } else {
                break;
            }
        }
        ctx.exec().exit_scheduler_driver();
        self.flush_thread_ready(ctx.exec());
        ctx.exec().set_current_task_id(saved_task);
    }

    /// Non-blocking bounded poll for embedded hosts (`z42_host_poll`):
    /// polls due timers, drains fired cancellation callbacks, and executes up to `budget`
    /// ready task quanta without blocking for future timers or I/O.
    pub(crate) fn poll_budget(
        &self,
        ctx: &VmContext,
        module: &Module,
        budget: u32,
    ) -> Result<u32> {
        crate::exec::stack_guard::ensure_running(ctx).map_err(anyhow::Error::msg)?;
        let saved_task = ctx.exec().set_current_task_id(0);
        let res = (|| -> Result<u32> {
            self.poll_timers();
            let _ = self.drain_fired_callbacks(ctx, module);
            let mut processed = 0u32;
            while processed < budget {
                crate::exec::stack_guard::ensure_running(ctx).map_err(anyhow::Error::msg)?;
                let Some(tid) = self.ready.next(ctx.exec()) else {
                    break;
                };
                self.run_task_quantum(ctx, module, tid)?;
                processed += 1;
                self.poll_timers();
                let _ = self.drain_fired_callbacks(ctx, module);
            }
            Ok(processed)
        })();
        ctx.exec().set_current_task_id(saved_task);
        res
    }

    fn wait_for_activity(&self, ctx: &VmContext, root_slot_id: u64, can_drain_cbs: bool) {
        let prev_idle = ctx.exec().is_scheduler_idle_park();
        ctx.exec().set_scheduler_idle_park(true);
        let _park = crate::threads::safepoint::NativeParkGuard::enter(ctx);
        self.ready.wait_if_idle(|| {
            self.wait_slots.ready(root_slot_id)
                || (can_drain_cbs && self.has_pending_callbacks())
        });
        drop(_park);
        ctx.exec().set_scheduler_idle_park(prev_idle);
    }

    fn wait_for_task_or_activity(
        &self,
        ctx: &VmContext,
        target_task_id: u64,
        can_drain_cbs: bool,
    ) {
        let prev_idle = ctx.exec().is_scheduler_idle_park();
        ctx.exec().set_scheduler_idle_park(true);
        let _park = crate::threads::safepoint::NativeParkGuard::enter(ctx);
        self.ready.wait_if_idle(|| {
            (can_drain_cbs && self.has_pending_callbacks())
                || self.tasks.with(target_task_id, |r| is_terminal_status(r.status)).unwrap_or(true)
        });
        drop(_park);
        ctx.exec().set_scheduler_idle_park(prev_idle);
    }
}
