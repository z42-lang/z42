//! Wait registration, single-winner arbitration, cleanup and notification.
use crate::gc::{Heap, PersistentRoot};
use super::{Arc, BuiltinError, Module, MonitorWaker, NativeData, Ordering, TaskRuntime,
    TimerAction, TimerTarget, Value, VmContext, WaitKind, WaitSlot, Weak, PARK_PARKED, PARK_WOKEN_BEFORE_PARK,
    WAIT_READY, WAIT_TIMEOUT, WAIT_CANCELED, TASK_COMPLETED,
    StepInput, is_terminal_status, make_canceled_exception, make_timeout_exception,
    monotonic_ns, push_park_sentinel};

use super::types::{WaitMode, WaitGroup, ShardedTable, PARK_UNWINDING, WAIT_WAITING};

#[derive(Debug)]
struct SlotMonitorWaker {
    rt: Weak<TaskRuntime>,
    slot_id: u64,
}

impl MonitorWaker for SlotMonitorWaker {
    fn wake(&self) -> bool {
        self.rt.upgrade().is_some_and(|rt| {
            crate::exec::with_current_sched_exec(|caller| {
                rt.win_wait_slot_from(caller, self.slot_id, WAIT_READY, 0)
            })
        })
    }
}

struct SlotIoWaker {
    rt: Weak<TaskRuntime>,
    slot_id: u64,
}

impl crate::tasks::io_reactor::IoTaskWaker for SlotIoWaker {
    fn wake_io(&self, closed: bool) -> bool {
        self.rt
            .upgrade()
            .is_some_and(|rt| rt.win_wait_slot(self.slot_id, WAIT_READY, if closed { 1 } else { 0 }))
    }
}

/// A single cutoff for the whole scan. Only an earlier completion can
/// replace a winner, so equal IDs keep their first array position.
struct FirstCompletion {
    before: u64,
    winner: Option<usize>,
}

impl FirstCompletion {
    fn new(rt: &TaskRuntime) -> Self {
        Self { before: rt.tasks.cutoff(), winner: None }
    }

    #[inline]
    fn consider(&mut self, rt: &TaskRuntime, index: usize, id: u64, matches: impl FnOnce(u8) -> bool) {
        // Sequence numbers start at one. The caller still validates later elements.
        if self.before == 1 {
            return;
        }
        if let Some(status) = super::presettled_status(id) {
            if 1 < self.before && matches(status) {
                self.before = 1;
                self.winner = Some(index);
            }
            return;
        }
        rt.tasks.with(id, |task| {
            let order = task.completion_order;
            if order != 0 && order < self.before && matches(task.status) {
                self.before = order;
                self.winner = Some(index);
            }
        });
    }
}

/// The shard protects registration and the park/wake handoff. Never call
/// the scheduler, acquire a second shard or signal a waiter inside it.
#[derive(Default)]
pub(super) struct WaitRegistry {
    slots: ShardedTable<WaitSlot>,
}

enum Wake {
    Task(u64),
    RootDriver,
    UnparkedTask,
}

impl WaitRegistry {
    pub(super) fn diagnostic_len(&self) -> Option<usize> {
        self.slots.diagnostic_len()
    }

    #[cfg(test)]
    pub(super) fn ids(&self) -> Vec<u64> {
        self.slots.collect_ids(|_| true)
    }

    pub(super) fn insert(&self, id: u64, slot: WaitSlot) {
        self.slots.insert(id, slot);
    }

    fn take(&self, id: u64) -> Option<WaitSlot> {
        self.slots.remove(id)
    }

    /// False transfers responsibility for resumption back to the driver.
    /// A prior winner already published WOKEN, so no second lookup is needed.
    pub(super) fn park(&self, id: u64) -> bool {
        self.slots.with(id, |slot| {
            slot.park_state.compare_exchange(
                PARK_UNWINDING, PARK_PARKED, Ordering::AcqRel, Ordering::Acquire,
            ).is_ok()
        }).unwrap_or(false)
    }

    pub(super) fn outcome(&self, id: u64) -> Option<(u8, u32)> {
        self.slots.with(id, WaitSlot::outcome)
    }

    pub(super) fn ready(&self, id: u64) -> bool {
        id == 0 || !matches!(self.outcome(id), Some((WAIT_WAITING, _)))
    }

    pub(super) fn attach_timer(&self, id: u64, timer_id: u64) -> bool {
        self.slots
            .with(id, |slot| slot.attach_timer(timer_id))
            .unwrap_or(false)
    }

    fn win(&self, id: u64, winner: u8, hint: u32) -> Option<Wake> {
        self.slots.with(id, |slot| {
            if !slot.try_win(winner, hint) {
                return None;
            }
            let parked = slot.park_state.swap(PARK_WOKEN_BEFORE_PARK, Ordering::AcqRel) == PARK_PARKED;
            if slot.waiter_task_id == 0 {
                Some(Wake::RootDriver)
            } else if parked {
                Some(Wake::Task(slot.waiter_task_id))
            } else {
                Some(Wake::UnparkedTask)
            }
        })?
    }

    /// Evaluate a task completion notification against `slot_id` without holding
    /// the wait-slot shard during `ready.publish`.
    fn notify_task(&self, id: u64, hint: u32, task_status: u8) -> Option<Wake> {
        self.slots.with(id, |slot| {
            let (win_now, win_hint) = match &slot.kind {
                WaitKind::Group(group) if !group.mode.selects(task_status) => {
                    (group.remaining.fetch_sub(1, Ordering::AcqRel) == 1, u32::MAX)
                }
                _ => (true, hint),
            };
            if !win_now || !slot.try_win(WAIT_READY, win_hint) {
                return None;
            }
            let parked = slot.park_state.swap(PARK_WOKEN_BEFORE_PARK, Ordering::AcqRel) == PARK_PARKED;
            if slot.waiter_task_id == 0 {
                Some(Wake::RootDriver)
            } else if parked {
                Some(Wake::Task(slot.waiter_task_id))
            } else {
                Some(Wake::UnparkedTask)
            }
        })?
    }
}

/// Removing a slot transfers its target pin to the consumer until delivery ends.
pub(super) struct RetiredWait<'a> {
    pub(super) kind: WaitKind,
    pub(super) outcome: (u8, u32),
    pub(super) target: PersistentRoot<'a>,
}

impl TaskRuntime {
    /// Deliver the winning notification after releasing the slot's shard.
    pub(crate) fn win_wait_slot(&self, slot_id: u64, winner: u8, hint: u32) -> bool {
        self.win_wait_slot_from(None, slot_id, winner, hint)
    }

    /// Like `win_wait_slot`, but when called from a thread actively driving the scheduler,
    /// hands the woken task off via the lock-free local `runnext` slot (spilling to global
    /// only on excess parallelism) to keep sequential ping-pong chains L1-hot with zero futexes.
    pub(crate) fn win_wait_slot_from(
        &self,
        caller: Option<&crate::exec::ThreadExecState>,
        slot_id: u64,
        winner: u8,
        hint: u32,
    ) -> bool {
        let Some(wake) = self.wait_slots.win(slot_id, winner, hint) else {
            return false;
        };
        self.deliver_wake(caller, wake);
        true
    }

    /// Deliver one task completion event to a subscribed wait slot (supporting O(N) `AllTasks`/`AnySuccess`).
    pub(super) fn notify_task_waiter_from(
        &self,
        caller: Option<&crate::exec::ThreadExecState>,
        slot_id: u64,
        hint: u32,
        task_status: u8,
    ) -> bool {
        let Some(wake) = self.wait_slots.notify_task(slot_id, hint, task_status) else {
            return false;
        };
        self.deliver_wake(caller, wake);
        true
    }

    #[inline]
    fn deliver_wake(&self, caller: Option<&crate::exec::ThreadExecState>, wake: Wake) {
        match wake {
            Wake::Task(tid) => {
                self.tasks.mark_queued(tid);
                if let Some(exec) = caller {
                    if exec.is_driving_scheduler() {
                        self.schedule_local(exec, tid);
                        return;
                    }
                }
                self.ready.publish(Some(tid));
                self.worker_pool.ensure_worker();
            }
            Wake::RootDriver => {
                self.ready.publish(None);
            }
            Wake::UnparkedTask => {}
        }
    }

    fn schedule_slot_timer(self: &Arc<Self>, slot_id: u64, deadline_ns: i64, winner: u8, hint: u32) {
        let timer_id = self.schedule_timer(
            deadline_ns,
            TimerAction::WinSlot { slot_id, winner, hint },
        );
        if timer_id != 0 && !self.wait_slots.attach_timer(slot_id, timer_id) {
            self.timers.cancel(timer_id);
        }
    }

    pub(super) fn retire_wait<'a>(&self, heap: &'a Heap, slot_id: u64) -> Option<RetiredWait<'a>> {
        let mut slot = self.wait_slots.take(slot_id)?;
        let target = PersistentRoot::adopt(heap, slot.target_root.take());
        self.unsubscribe(slot_id, &slot);
        Some(RetiredWait { outcome: slot.outcome(), kind: slot.kind, target })
    }

    #[cfg(test)]
    pub(super) fn take_and_cleanup_wait_slot(&self, slot_id: u64) -> Option<WaitSlot> {
        let slot = self.wait_slots.take(slot_id)?;
        assert!(slot.target_root.is_none(), "use retire_wait for rooted slots");
        self.unsubscribe(slot_id, &slot);
        Some(slot)
    }

    fn unsubscribe(&self, slot_id: u64, slot: &WaitSlot) {
        for timer_id in slot.take_timers() {
            if timer_id != 0 {
                self.timers.cancel(timer_id);
            }
        }
        if slot.cancel_node_id != 0 {
            self.cancellation.unbind_wait(slot.cancel_node_id, slot_id);
        }
        let targets: &[u64] = match &slot.kind {
            WaitKind::SingleTask { target_task_id, .. } => std::slice::from_ref(target_task_id),
            WaitKind::Group(group) => &group.targets,
            WaitKind::SignalWait { task_targets, .. } => task_targets.as_slice(),
            _ => &[],
        };
        for &target in targets {
            self.tasks.unsubscribe(target, slot_id);
        }
    }

    pub(super) fn park_task_wait(
        &self, heap: &Heap, exec: &crate::exec::ThreadExecState, slot_id: u64,
    ) -> Result<(), BuiltinError> {
        if exec.has_no_suspend_frame() {
            drop(self.retire_wait(heap, slot_id));
            return Err(BuiltinError::InvalidOperation(
                "[NoSuspend] function cannot suspend asynchronously.".into(),
            ));
        }
        if let Err(err) = push_park_sentinel(heap, exec, slot_id) {
            drop(self.retire_wait(heap, slot_id));
            return Err(BuiltinError::Internal(err.to_string()));
        }
        Ok(())
    }

    // ── Await / Wait Primitives ──────────────────────────────────────────────

    pub(super) fn check_pre_wait_cancel_or_timeout(
        &self,
        ctx: &VmContext,
        module: &Module,
    ) -> Option<Value> {
        if self.is_current_canceled(ctx.exec()) {
            return Some(make_canceled_exception(ctx, module));
        }
        if self.is_current_timed_out(ctx.exec()) {
            return Some(make_timeout_exception(ctx, module));
        }
        None
    }

    fn arm_slot_cancel_and_deadline(
        self: &Arc<Self>,
        slot_id: u64,
        cancel_nid: u64,
        deadline_ns: i64,
    ) {
        if cancel_nid != 0 && !self.cancellation.bind_wait(cancel_nid, slot_id) {
            self.win_wait_slot(slot_id, WAIT_CANCELED, 0);
            return;
        }
        if deadline_ns > 0 {
            if monotonic_ns() >= deadline_ns {
                self.win_wait_slot(slot_id, WAIT_TIMEOUT, 0);
            } else {
                self.schedule_slot_timer(slot_id, deadline_ns, WAIT_TIMEOUT, 0);
            }
        }
    }

    /// `__await_task(task)`: fast-path returns `_result` or throws `_exception` synchronously
    /// if already settled; otherwise creates a `WaitSlot` and pushes a park sentinel continuation.
    pub(crate) fn await_task(
        self: &Arc<Self>,
        ctx: &VmContext,
        module: &Module,
        task_val: &Value,
    ) -> Result<Value, BuiltinError> {
        crate::exec::stack_guard::ensure_running(ctx).map_err(BuiltinError::Internal)?;
        if let Some(exc) = self.check_pre_wait_cancel_or_timeout(ctx, module) {
            return Err(BuiltinError::Thrown(exc));
        }
        let (task_obj, target_id) = Self::extract_task(task_val)?;

        // Fast path: check if already in a terminal state without allocating a WaitSlot!
        if let Some((status, first_observer)) = self.tasks.observe_terminal_with_first(target_id) {
            return Self::wait_result(Self::terminal_input(ctx, module, &task_obj, status, first_observer));
        }

        let slot_id = self.alloc_id_for(ctx.exec());
        let (waiter_tid, cancel_nid, deadline_ns) = self.wait_context(ctx.exec());

        let mut slot = WaitSlot::new(
            waiter_tid,
            WaitKind::SingleTask {
                target_task_id: target_id,
                rethrow: true,
            },
            cancel_nid,
        );
        slot.target_root = Some(ctx.heap().pin_persistent_root(*task_val));
        self.wait_slots.insert(slot_id, slot);

        let already_done = !self.tasks.subscribe(target_id, slot_id, 0);

        if already_done {
            self.win_wait_slot(slot_id, WAIT_READY, 0);
        } else {
            self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, deadline_ns);
        }

        self.park_task_wait(ctx.heap(), ctx.exec(), slot_id)?;
        Ok(Value::Null)
    }

    /// `__task_wait_timeout(task, timeout_ms)`: awaits `task` up to `timeout_ms` ms (`-1` = infinite),
    /// throwing `TimeoutException` if `timeout_ms` expires before `task` settles without canceling `task`.
    pub(crate) fn await_task_timeout(
        self: &Arc<Self>,
        ctx: &VmContext,
        module: &Module,
        task_val: &Value,
        timeout_ms: i64,
    ) -> Result<Value, BuiltinError> {
        if timeout_ms < -1 {
            return Err(BuiltinError::ArgumentOutOfRange(
                "timeoutMs must be >= -1".into(),
            ));
        }
        if timeout_ms == -1 {
            return self.await_task(ctx, module, task_val);
        }
        crate::exec::stack_guard::ensure_running(ctx).map_err(BuiltinError::Internal)?;
        if let Some(exc) = self.check_pre_wait_cancel_or_timeout(ctx, module) {
            return Err(BuiltinError::Thrown(exc));
        }
        let (task_obj, target_id) = Self::extract_task(task_val)?;
        if let Some((status, first_observer)) = self.tasks.observe_terminal_with_first(target_id) {
            return Self::wait_result(Self::terminal_input(ctx, module, &task_obj, status, first_observer));
        }
        if timeout_ms == 0 {
            return Err(BuiltinError::Thrown(make_timeout_exception(ctx, module)));
        }

        let slot_id = self.alloc_id_for(ctx.exec());
        let (waiter_tid, cancel_nid, deadline_ns) = self.wait_context(ctx.exec());
        let mut slot = WaitSlot::new(
            waiter_tid,
            WaitKind::SingleTask {
                target_task_id: target_id,
                rethrow: true,
            },
            cancel_nid,
        );
        slot.target_root = Some(ctx.heap().pin_persistent_root(*task_val));
        self.wait_slots.insert(slot_id, slot);

        let already_done = !self.tasks.subscribe(target_id, slot_id, 0);
        if already_done {
            self.win_wait_slot(slot_id, WAIT_READY, 0);
        } else {
            let op_dl = monotonic_ns().saturating_add(timeout_ms.saturating_mul(1_000_000));
            self.schedule_slot_timer(slot_id, op_dl, WAIT_TIMEOUT, 0);
            self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, deadline_ns);
        }

        self.park_task_wait(ctx.heap(), ctx.exec(), slot_id)?;
        Ok(Value::Null)
    }

    /// `__sync_task(task)`: synchronous bridge for `sync <task>` / `Task.BlockOn(task)`.
    pub(crate) fn sync_task(
        &self,
        ctx: &VmContext,
        module: &Module,
        task_val: &Value,
    ) -> Result<Value, BuiltinError> {
        crate::exec::stack_guard::ensure_running(ctx).map_err(BuiltinError::Internal)?;
        let (task_obj, target_id) = Self::extract_task(task_val)?;
        if let Some((status, first_observer)) = self.tasks.observe_terminal_with_first(target_id) {
            return Self::wait_result(Self::terminal_input(ctx, module, &task_obj, status, first_observer));
        }
        let _target = ctx.heap().pin_all([*task_val]);
        let step = self
            .drive_until_task_done(ctx, module, target_id, &task_obj)
            .map_err(|e| BuiltinError::Internal(e.to_string()))?;
        Self::wait_result(step)
    }

    fn wait_result(step: StepInput) -> Result<Value, BuiltinError> {
        match step {
            StepInput::Value(v) => Ok(v),
            StepInput::Thrown(exc) => Err(BuiltinError::Thrown(exc)),
        }
    }

    /// `__task_wait_single_settled(task)`: awaits until `task` settles OR outer cancel/timeout wins,
    /// returning `1` (`WAIT_READY`), `2` (`WAIT_CANCELED`), or `3` (`WAIT_TIMEOUT`) without throwing!
    pub(crate) fn wait_single_settled(
        self: &Arc<Self>,
        ctx: &VmContext,
        task_val: &Value,
    ) -> Result<i32, BuiltinError> {
        if self.is_current_canceled(ctx.exec()) {
            return Ok(WAIT_CANCELED as i32);
        }
        if self.is_current_timed_out(ctx.exec()) {
            return Ok(WAIT_TIMEOUT as i32);
        }
        let (_obj, target_id) = Self::extract_task(task_val)?;
        if is_terminal_status(self.tasks.status_of(target_id)) {
            return Ok(WAIT_READY as i32);
        }

        let slot_id = self.alloc_id_for(ctx.exec());
        let (waiter_tid, cancel_nid, deadline_ns) = self.wait_context(ctx.exec());

        let mut slot = WaitSlot::new(
            waiter_tid,
            WaitKind::SingleTask {
                target_task_id: target_id,
                rethrow: false,
            },
            cancel_nid,
        );
        slot.target_root = Some(ctx.heap().pin_persistent_root(*task_val));
        self.wait_slots.insert(slot_id, slot);
        let settled_now = !self.tasks.subscribe(target_id, slot_id, 0);
        if settled_now {
            self.win_wait_slot(slot_id, WAIT_READY, 0);
        } else {
            self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, deadline_ns);
        }
        self.park_task_wait(ctx.heap(), ctx.exec(), slot_id)?;
        Ok(0)
    }

    pub(crate) fn task_stream(&self, tasks: &Value) -> Result<Arc<crate::object::TaskCompletions>, BuiltinError> {
        let ids = Self::extract_task_ids(tasks)?;
        self.tasks.stream(&ids).ok_or_else(|| BuiltinError::Argument("unknown task in WhenEach".into()))
    }

    pub(crate) fn wait_each(self: &Arc<Self>, ctx: &VmContext, handle: &Value) -> Result<i64, BuiltinError> {
        let Value::Object(obj) = handle else {
            return Err(BuiltinError::Argument("expected completion queue".into()));
        };
        let NativeData::TaskCompletions(queue) = obj.borrow().native() else {
            return Err(BuiltinError::Argument("expected completion queue".into()));
        };
        if self.is_current_canceled(ctx.exec()) { return Ok(-2); }
        if self.is_current_timed_out(ctx.exec()) { return Ok(-3); }
        let (tid, cancel, deadline) = self.wait_context(ctx.exec());
        let id = {
            let mut state = queue.state.lock();
            if let Some((_, index)) = state.ready.pop_front() {
                return Ok(index as i64);
            }
            if state.waiting.is_some() {
                return Err(BuiltinError::Argument("concurrent MoveNext on one enumerator".into()));
            }
            let id = self.alloc_id_for(ctx.exec());
            self.wait_slots.insert(id, WaitSlot::new(tid, WaitKind::Each(Arc::clone(queue)), cancel));
            state.waiting = Some(id);
            id
        };
        self.arm_slot_cancel_and_deadline(id, cancel, deadline);
        self.park_task_wait(ctx.heap(), ctx.exec(), id)?;
        Ok(-1)
    }

    pub(crate) fn wait_any_settled(self: &Arc<Self>, ctx: &VmContext, tasks: &Value) -> Result<i64, BuiltinError> {
        self.wait_group(ctx, tasks, WaitMode::AnySettled)
    }

    pub(crate) fn wait_all_or_fail(self: &Arc<Self>, ctx: &VmContext, tasks: &Value) -> Result<i64, BuiltinError> {
        self.wait_group(ctx, tasks, WaitMode::AllSuccess)
    }

    pub(crate) fn wait_any_success(self: &Arc<Self>, ctx: &VmContext, tasks: &Value) -> Result<i64, BuiltinError> {
        self.wait_group(ctx, tasks, WaitMode::AnySuccess)
    }

    pub(crate) fn wait_group(
        self: &Arc<Self>, ctx: &VmContext, tasks: &Value, mode: WaitMode,
    ) -> Result<i64, BuiltinError> {
        if self.is_current_canceled(ctx.exec()) { return Ok(-2); }
        if self.is_current_timed_out(ctx.exec()) { return Ok(-3); }

        // Probe without allocating. Validate the tail even after finding a winner.
        let array = Self::task_array(tasks)?;
        let mut reader = super::task_object::TaskIds::default();
        let mut pending = false;
        let cutoff = self.tasks.cutoff();
        let mut best = cutoff;
        let mut result = -1;
        for (index, value) in array.iter_boxed().enumerate() {
            let (_, id) = reader.read(value)?;
            if let Some(status) = super::presettled_status(id) {
                if 1 < best && mode.selects(status) {
                    best = 1;
                    result = index as i64;
                }
                continue;
            }
            self.tasks.with(id, |task| {
                let order = task.completion_order;
                if order == 0 || order >= cutoff {
                    pending = true;
                } else if order < best && mode.selects(task.status) {
                    best = order;
                    result = index as i64;
                }
            });
        }
        if result >= 0 || !pending { return Ok(result); }

        // Only a parked wait needs a stable ID snapshot and a persistent root.
        let group = WaitGroup::new(Self::extract_task_ids(tasks)?, mode);
        let id = self.alloc_id_for(ctx.exec());
        let (tid, cancel, deadline) = self.wait_context(ctx.exec());
        let mut slot = WaitSlot::new(tid, WaitKind::Group(Arc::clone(&group)), cancel);
        slot.target_root = Some(ctx.heap().pin_persistent_root(*tasks));
        self.wait_slots.insert(id, slot);

        for (index, &target) in group.targets.iter().enumerate() {
            let hint = index as u32;
            if !self.tasks.subscribe(target, id, hint) {
                let status = self.tasks.status_of(target);
                if self.notify_task_waiter_from(Some(ctx.exec()), id, hint, status) {
                    break;
                }
            }
        }
        // Release the registration guard after all immediate completions are counted.
        if group.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.win_wait_slot(id, WAIT_READY, u32::MAX);
        } else if !self.wait_slots.ready(id) {
            self.arm_slot_cancel_and_deadline(id, cancel, deadline);
        }
        self.park_task_wait(ctx.heap(), ctx.exec(), id)?;
        Ok(-1)
    }

    pub(crate) fn find_first_completed(
        &self,
        tasks: &Value,
        successful: bool,
    ) -> Result<i64, BuiltinError> {
        let array = Self::task_array(tasks)?;
        let mut reader = super::task_object::TaskIds::default();
        let mut first = FirstCompletion::new(self);
        for (index, task) in array.iter_boxed().enumerate() {
            let (_, id) = reader.read(task)?;
            first.consider(self, index, id, |status| (status == TASK_COMPLETED) == successful);
        }
        Ok(first.winner.map_or(-1, |index| index as i64))
    }

    fn task_array(tasks: &Value) -> Result<&super::ArrayObject, BuiltinError> {
        let Value::Array(array) = tasks else {
            return Err(BuiltinError::Argument("expected Task[]".to_string()));
        };
        Ok(array.borrow())
    }

    pub(super) fn extract_task_ids(tasks: &Value) -> Result<Vec<u64>, BuiltinError> {
        let array = Self::task_array(tasks)?;
        let mut ids = Vec::with_capacity(array.len());
        let mut reader = super::task_object::TaskIds::default();
        for task in array.iter_boxed() {
            ids.push(reader.read(task)?.1);
        }
        Ok(ids)
    }

    pub(super) fn first_settled(
        &self,
        targets: &[u64],
        matches_status: impl Fn(u8) -> bool,
    ) -> Option<usize> {
        let mut first = FirstCompletion::new(self);
        for (index, &id) in targets.iter().enumerate() {
            first.consider(self, index, id, &matches_status);
        }
        first.winner
    }

    /// `__task_delay(millis)`: suspends for `millis` ms (or returns immediately for `<= 0`
    /// after checking active cancellation/deadline).
    pub(crate) fn delay(
        self: &Arc<Self>,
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
        let slot_id = self.alloc_id_for(ctx.exec());
        let (waiter_tid, cancel_nid, ambient_dl) = self.wait_context(ctx.exec());
        let delay_dl = monotonic_ns().saturating_add(millis.saturating_mul(1_000_000));

        self.wait_slots.insert(
            slot_id,
            WaitSlot::new(waiter_tid, WaitKind::Delay, cancel_nid),
        );
        self.schedule_slot_timer(slot_id, delay_dl, WAIT_READY, 0);
        self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, ambient_dl);
        self.park_task_wait(ctx.heap(), ctx.exec(), slot_id)?;
        Ok(())
    }

    /// `__task_wait_signals(monitors, epochs, selector_deadline_ns)`: atomically subscribes
    /// to each monitor if its `signal_epoch` still matches `epochs[i]`. Returns `1` immediately
    /// if any epoch already advanced, `0` immediately if `selector_deadline_ns` already elapsed,
    /// or parks via `WaitKind::SignalWait`.
    pub(crate) fn wait_signals(
        self: &Arc<Self>,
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

        let mut task_targets: super::SmallVec<[u64; 2]> = super::SmallVec::new();
        {
            let mut reader = super::task_object::TaskIds::default();
            for m_val in mons_arr.borrow().iter_boxed() {
                let Value::Object(m_obj) = m_val else {
                    continue;
                };
                if !matches!(m_obj.borrow().native(), NativeData::Monitor(_)) {
                    let (_, tid) = reader.read(Value::Object(m_obj))?;
                    if is_terminal_status(self.tasks.status_of(tid)) {
                        return Ok(1);
                    }
                    task_targets.push(tid);
                }
            }
        }

        let slot_id = self.alloc_id_for(ctx.exec());
        let (waiter_tid, cancel_nid, ambient_dl) = self.wait_context(ctx.exec());

        let waker: Arc<dyn MonitorWaker> = Arc::new(SlotMonitorWaker {
            rt: Arc::downgrade(self),
            slot_id,
        });
        let subscription = Arc::downgrade(&waker);
        self.wait_slots.insert(
            slot_id,
            WaitSlot::new(
                waiter_tid,
                WaitKind::SignalWait {
                    _waker: waker,
                    task_targets: task_targets.clone(),
                },
                cancel_nid,
            ),
        );

        // Publish the slot before subscribing. A concurrent release may win before we park.
        for &tid in &task_targets {
            if !self.tasks.subscribe(tid, slot_id, 0) {
                drop(self.retire_wait(ctx.heap(), slot_id));
                return Ok(1);
            }
        }

        for (m_val, ep_val) in mons_arr.borrow().iter_boxed().zip(eps_arr.borrow().iter_boxed()) {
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
                        mon.subscribe_signal_if_epoch(expected_ep as u64, &subscription)
                    }
                    _ => true,
                }
            };
            if !subscribed {
                drop(self.retire_wait(ctx.heap(), slot_id));
                return Ok(1);
            }
        }

        if selector_deadline_ns > 0 {
            self.schedule_slot_timer(slot_id, selector_deadline_ns, WAIT_TIMEOUT, 1);
        }
        self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, ambient_dl);
        self.park_task_wait(ctx.heap(), ctx.exec(), slot_id)?;
        Ok(1)
    }

    /// Non-blocking async monitor acquire for tasks: returns `Ok(true)` immediately if the
    /// monitor is acquired without suspension; otherwise subscribes to `async_entry_waiters`
    /// and parks the task, resuming with `false` so the caller loops and retries acquisition.
    pub(crate) fn monitor_try_enter_or_wait(
        self: &Arc<Self>,
        ctx: &VmContext,
        module: &Module,
        monitor: &crate::object::Monitor,
        owner: crate::object::ExecOwner,
    ) -> Result<bool, BuiltinError> {
        use crate::object::Acquired;

        crate::exec::stack_guard::ensure_running(ctx).map_err(BuiltinError::Internal)?;
        if let Some(exc) = self.check_pre_wait_cancel_or_timeout(ctx, module) {
            monitor.wake_one_entry_if_unlocked();
            return Err(BuiltinError::Thrown(exc));
        }

        match monitor.acquire(owner) {
            Acquired::Taken => return Ok(true),
            Acquired::HeldByCaller => {
                return Err(BuiltinError::Exception {
                    class: "Std.Threading.LockRecursionException",
                    message: "Recursive lock acquisition is not allowed: the calling task already holds this lock.".into(),
                });
            }
            Acquired::HeldByAnother => {}
        }

        // Brief multi-core spin absorbs short critical sections without allocating WaitSlot + Continuation.
        if self.worker_pool.is_multi_worker() {
            for _ in 0..16 {
                std::hint::spin_loop();
                if monitor.is_unlocked() && monitor.acquire(owner) == Acquired::Taken {
                    return Ok(true);
                }
            }
        }

        let slot_id = self.alloc_id_for(ctx.exec());
        let (waiter_tid, cancel_nid, ambient_dl) = self.wait_context(ctx.exec());
        let waker: Arc<dyn MonitorWaker> = Arc::new(SlotMonitorWaker {
            rt: Arc::downgrade(self),
            slot_id,
        });
        let subscription = Arc::downgrade(&waker);
        self.wait_slots.insert(
            slot_id,
            WaitSlot::new(
                waiter_tid,
                WaitKind::MonitorWait {
                    _waker: waker,
                    ready_value: false,
                },
                cancel_nid,
            ),
        );

        match monitor.try_enter_or_subscribe_entry(owner, &subscription) {
            Acquired::Taken => {
                drop(self.retire_wait(ctx.heap(), slot_id));
                return Ok(true);
            }
            Acquired::HeldByCaller => {
                drop(self.retire_wait(ctx.heap(), slot_id));
                return Err(BuiltinError::Exception {
                    class: "Std.Threading.LockRecursionException",
                    message: "Recursive lock acquisition is not allowed: the calling task already holds this lock.".into(),
                });
            }
            Acquired::HeldByAnother => {}
        }

        self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, ambient_dl);
        self.park_task_wait(ctx.heap(), ctx.exec(), slot_id)?;
        Ok(false)
    }

    /// Atomically release `monitor` and suspend the current task until signaled or `timeout_ms`
    /// elapses (`timeout_ms < 0` = infinite, `0` = release and return `false` immediately).
    /// Callers must re-acquire `monitor` after return (even on cancel/timeout if `finally` exits).
    pub(crate) fn monitor_release_and_wait(
        self: &Arc<Self>,
        ctx: &VmContext,
        module: &Module,
        monitor: &crate::object::Monitor,
        owner: crate::object::ExecOwner,
        sender: bool,
        timeout_ms: i64,
    ) -> Result<bool, BuiltinError> {
        crate::exec::stack_guard::ensure_running(ctx).map_err(BuiltinError::Internal)?;
        let not_held = || BuiltinError::Exception {
            class: "Std.Threading.SynchronizationLockException",
            message: "Object synchronization method was called from an unsynchronized block of code.".into(),
        };

        if let Some(exc) = self.check_pre_wait_cancel_or_timeout(ctx, module) {
            monitor.release_and_subscribe_wait(owner, None, sender).map_err(|()| not_held())?;
            return Err(BuiltinError::Thrown(exc));
        }

        if timeout_ms == 0 {
            monitor.release_and_subscribe_wait(owner, None, sender).map_err(|()| not_held())?;
            return Ok(false);
        }

        if ctx.exec().has_no_suspend_frame() {
            return Err(BuiltinError::InvalidOperation(
                "[NoSuspend] function cannot suspend asynchronously.".into(),
            ));
        }

        let slot_id = self.alloc_id_for(ctx.exec());
        let (waiter_tid, cancel_nid, ambient_dl) = self.wait_context(ctx.exec());
        let waker: Arc<dyn MonitorWaker> = Arc::new(SlotMonitorWaker {
            rt: Arc::downgrade(self),
            slot_id,
        });
        let subscription = Arc::downgrade(&waker);
        self.wait_slots.insert(
            slot_id,
            WaitSlot::new(
                waiter_tid,
                WaitKind::MonitorWait {
                    _waker: waker,
                    ready_value: true,
                },
                cancel_nid,
            ),
        );

        if monitor.release_and_subscribe_wait(owner, Some(&subscription), sender).is_err() {
            drop(self.retire_wait(ctx.heap(), slot_id));
            return Err(not_held());
        }

        if timeout_ms > 0 {
            let dl = monotonic_ns().saturating_add(timeout_ms.saturating_mul(1_000_000));
            self.schedule_slot_timer(slot_id, dl, WAIT_TIMEOUT, 1);
        }
        self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, ambient_dl);
        self.park_task_wait(ctx.heap(), ctx.exec(), slot_id)?;
        Ok(true)
    }

    /// Suspend the current task until `reg` reports `interest` ready, closes, hits `op_timeout_ms`,
    /// or the ambient task is canceled/timed out.
    ///
    /// Return values (both synchronous fast path and resumed continuation value):
    /// - `1`: handle ready for I/O
    /// - `0`: handle closed
    /// - `-1`: per-operation timeout elapsed
    pub(crate) fn wait_io(
        self: &Arc<Self>,
        ctx: &VmContext,
        module: &Module,
        reg: &crate::tasks::io_reactor::IoRegistration,
        interest: crate::pal::io::Interest,
        op_timeout_ms: i64,
    ) -> Result<i32, BuiltinError> {
        crate::exec::stack_guard::ensure_running(ctx).map_err(BuiltinError::Internal)?;
        if let Some(exc) = self.check_pre_wait_cancel_or_timeout(ctx, module) {
            return Err(BuiltinError::Thrown(exc));
        }
        if let Some(ready) = reg.try_consume_ready(interest) {
            return Ok(if ready { 1 } else { 0 });
        }

        let slot_id = self.alloc_id_for(ctx.exec());
        let (waiter_tid, cancel_nid, ambient_dl) = self.wait_context(ctx.exec());

        let waker: Arc<dyn crate::tasks::io_reactor::IoTaskWaker> = Arc::new(SlotIoWaker {
            rt: Arc::downgrade(self),
            slot_id,
        });
        let weak_waker = Arc::downgrade(&waker);
        self.wait_slots.insert(
            slot_id,
            WaitSlot::new(waiter_tid, WaitKind::IoWait { _waker: waker }, cancel_nid),
        );

        match reg.register_waiter(interest, crate::tasks::io_reactor::IoWaker::Task(weak_waker)) {
            Ok(crate::tasks::io_reactor::IoRegisterOutcome::Ready) => {
                drop(self.retire_wait(ctx.heap(), slot_id));
                return Ok(1);
            }
            Ok(crate::tasks::io_reactor::IoRegisterOutcome::Closed) => {
                drop(self.retire_wait(ctx.heap(), slot_id));
                return Ok(0);
            }
            Ok(crate::tasks::io_reactor::IoRegisterOutcome::Parked) => {}
            Err(e) => {
                drop(self.retire_wait(ctx.heap(), slot_id));
                return Err(BuiltinError::Internal(format!("io_reactor wait failed: {e}")));
            }
        }

        if op_timeout_ms > 0 {
            let op_dl = monotonic_ns().saturating_add(op_timeout_ms.saturating_mul(1_000_000));
            self.schedule_slot_timer(slot_id, op_dl, WAIT_TIMEOUT, 1);
        }
        self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, ambient_dl);
        self.park_task_wait(ctx.heap(), ctx.exec(), slot_id)?;
        Ok(1)
    }
}
