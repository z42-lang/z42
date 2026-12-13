//! Wait registration, single-winner arbitration, cleanup and notification.
use crate::gc::{Heap, PersistentRoot};
use super::{Arc, BuiltinError, Module, MonitorWaker, NativeData, Ordering, TaskRuntime,
    TimerAction, TimerTarget, Value, VmContext, WaitKind, WaitSlot, Weak, PARK_PARKED, PARK_WOKEN_BEFORE_PARK,
    WAIT_READY, WAIT_TIMEOUT, WAIT_CANCELED, TASK_COMPLETED,
    StepInput, is_terminal_status, make_canceled_exception, make_timeout_exception,
    stitch_awaiter_stack_trace, monotonic_ns, push_park_sentinel, read_task_field};

use super::types::{ShardedTable, SyncWaiter, PARK_UNWINDING, WAIT_WAITING};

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

/// A single cutoff for the whole scan. Only an earlier completion can
/// replace a winner, so equal IDs keep their first array position.
struct FirstCompletion {
    before: u64,
    winner: Option<usize>,
}

impl FirstCompletion {
    fn new(rt: &TaskRuntime) -> Self {
        Self { before: rt.next_completion.load(Ordering::Relaxed), winner: None }
    }

    #[inline]
    fn consider(&mut self, rt: &TaskRuntime, index: usize, id: u64, matches: impl FnOnce(u8) -> bool) {
        // Sequence numbers start at one. The caller still validates later elements.
        if self.before == 1 {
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

struct Wake {
    task: Option<u64>,
    sync: Option<Arc<SyncWaiter>>,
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

    pub(super) fn attach(&self, id: u64, waiter: &Arc<SyncWaiter>) {
        let attached = self.slots.with_mut(id, |slot| {
            if slot.outcome().0 != WAIT_WAITING {
                return false;
            }
            slot.sync_waiter = Some(Arc::clone(waiter));
            slot.park_state.store(PARK_PARKED, Ordering::Release);
            true
        }).unwrap_or(false);
        if !attached {
            waiter.notify();
        }
    }

    fn win(&self, id: u64, winner: u8, hint: u32) -> Option<Wake> {
        self.slots.with(id, |slot| {
            if !slot.try_win(winner, hint) {
                return None;
            }
            let parked = slot.park_state.swap(PARK_WOKEN_BEFORE_PARK, Ordering::AcqRel) == PARK_PARKED;
            Some(Wake {
                task: (parked && slot.waiter_task_id != 0).then_some(slot.waiter_task_id),
                sync: slot.sync_waiter.clone(),
            })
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
        let Some(wake) = self.wait_slots.win(slot_id, winner, hint) else {
            return false;
        };
        if let Some(sw) = wake.sync {
            sw.notify();
        }
        if let Some(task) = wake.task {
            self.enqueue_global(task);
        }
        self.driver_cv.notify_all();
        true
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
        if slot.cancel_node_id != 0 {
            self.cancellation.unbind_wait(slot.cancel_node_id, slot_id);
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
    }

    fn park_task_wait(&self, ctx: &VmContext, slot_id: u64) -> Result<(), BuiltinError> {
        if let Err(err) = push_park_sentinel(ctx, slot_id) {
            drop(self.retire_wait(ctx.heap(), slot_id));
            return Err(BuiltinError::Internal(err.to_string()));
        }
        Ok(())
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
                self.schedule_timer(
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
        self: &Arc<Self>,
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
            self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, deadline_ns);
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
        self: &Arc<Self>,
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
            self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, deadline_ns);
        }
        self.park_task_wait(ctx, slot_id)?;
        Ok(0)
    }

    /// `__task_wait_any_settled(tasks)`: returns winning index `0..N` if any task in `tasks`
    /// is settled (or settles first), `-2` on cancel, `-3` on timeout.
    pub(crate) fn wait_any_settled(
        self: &Arc<Self>,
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
            self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, deadline_ns);
        }
        self.park_task_wait(ctx, slot_id)?;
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

    fn task_array(tasks: &Value) -> Result<&super::ArrayObj, BuiltinError> {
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
        self.schedule_timer(
            delay_dl,
            TimerAction::WinSlot {
                slot_id,
                winner: WAIT_READY,
                hint: 0,
            },
        );
        self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, ambient_dl);
        push_park_sentinel(ctx, slot_id).map_err(|e| BuiltinError::Internal(e.to_string()))?;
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

        let slot_id = self.alloc_id();
        let waiter_tid = ctx.exec().current_task_id();
        let shielded = ctx.exec().is_cancel_shielded();
        let cancel_nid = if shielded { 0 } else { self.current_cancel_node(ctx) };
        let ambient_dl = if shielded { 0 } else { self.current_deadline_ns(ctx) };

        let waker: Arc<dyn MonitorWaker> = Arc::new(SlotMonitorWaker {
            rt: Arc::downgrade(self),
            slot_id,
        });
        let subscription = Arc::downgrade(&waker);
        self.wait_slots.insert(
            slot_id,
            WaitSlot::new(waiter_tid, WaitKind::SignalWait { _waker: waker }, cancel_nid, None),
        );

        // Publish the slot before subscribing. A concurrent release may win before we park.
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
            self.schedule_timer(
                selector_deadline_ns,
                TimerAction::WinSlot {
                    slot_id,
                    winner: WAIT_TIMEOUT,
                    hint: 1,
                },
            );
        }
        self.arm_slot_cancel_and_deadline(slot_id, cancel_nid, ambient_dl);
        self.park_task_wait(ctx, slot_id)?;
        Ok(1)
    }
}
