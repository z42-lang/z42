//! Task records, completion publication and managed handle retirement.
use super::types::{
    is_terminal_status, presettled_status, ShardedTable, TaskEntry, TaskRecord, TASK_CANCELED,
    TASK_COMPLETED, TASK_CREATED, TASK_EXECUTING, TASK_FAULTED, TASK_QUEUED, TASK_SUSPENDED,
};
use crate::gc::RootHandle;
use smallvec::SmallVec;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) struct TaskRegistry {
    records: ShardedTable<TaskRecord>,
    next_completion: AtomicU64,
    // Only observed tasks serialize sequence assignment and queue insertion.
    stream_order: parking_lot::Mutex<()>,
}

pub(super) struct Published {
    pub(super) scope_id: u64,
    pub(super) cancel_node_id: u64,
    pub(super) detached: bool,
    pub(super) is_promise: bool,
    pub(super) root: Option<RootHandle>,
    pub(super) streams: SmallVec<[u64; 1]>,
    pub(super) waiters: SmallVec<[(u64, u32); 2]>,
}

/// The winner writes the managed field outside the shard lock. Dropping an
/// unpublished claim (e.g. missing promise target) permits another attempt.
pub(super) struct Claim<'a> {
    registry: &'a TaskRegistry,
    pub(super) id: u64,
    pub(super) root: Option<RootHandle>,
    published: bool,
}

impl TaskRegistry {
    pub(super) fn new() -> Self {
        // Reserve completion_order = 1 for pre-settled sentinel tasks.
        Self { records: ShardedTable::new(), next_completion: AtomicU64::new(2), stream_order: Default::default() }
    }

    pub(super) fn diagnostic_len(&self) -> Option<usize> {
        self.records.diagnostic_len()
    }

    pub(super) fn insert(&self, id: u64, record: TaskRecord) {
        self.records.insert(id, record);
    }

    pub(super) fn with<R>(&self, id: u64, read: impl FnOnce(&TaskRecord) -> R) -> Option<R> {
        self.records.with(id, read)
    }

    #[inline]
    pub(super) fn status_of(&self, id: u64) -> u8 {
        if id == 0 {
            return TASK_CREATED;
        }
        if let Some(status) = presettled_status(id) {
            return status;
        }
        self.records.with(id, |r| r.status).unwrap_or(TASK_COMPLETED)
    }

    pub(super) fn observe(&self, id: u64) -> Option<u8> {
        if let Some(status) = presettled_status(id) {
            return Some(status);
        }
        self.records.with_mut(id, |task| {
            task.exception_observed = true;
            task.status
        })
    }

    /// Probing a pending task must not hide a future unobserved fault.
    #[cfg(test)]
    pub(super) fn observe_terminal(&self, id: u64) -> Option<u8> {
        self.observe_terminal_with_first(id).map(|(status, _)| status)
    }

    /// Observe a terminal task and report whether this caller was the first to
    /// observe it (`first == true`), so shared faulted exceptions only stitch once.
    pub(super) fn observe_terminal_with_first(&self, id: u64) -> Option<(u8, bool)> {
        if let Some(status) = presettled_status(id) {
            return Some((status, false));
        }
        self.records.with_mut(id, |task| {
            if !is_terminal_status(task.status) {
                return None;
            }
            let first = !std::mem::replace(&mut task.exception_observed, true);
            Some((task.status, first))
        })?
    }

    pub(super) fn take_quantum(&self, id: u64) -> Option<(TaskEntry, bool, u64)> {
        self.records.with_mut(id, |task| {
            if is_terminal_status(task.status) {
                return None;
            }
            task.status = TASK_EXECUTING;
            let entry = std::mem::replace(&mut task.entry, TaskEntry::None);
            Some((entry, task.cancel_requested, task.cancel_node_id))
        })?
    }

    pub(super) fn mark_queued(&self, id: u64) {
        self.records.with_mut(id, |task| {
            if !is_terminal_status(task.status) {
                task.status = TASK_QUEUED;
            }
        });
    }

    pub(super) fn mark_executing(&self, id: u64) {
        self.records.with_mut(id, |task| {
            if !is_terminal_status(task.status) {
                task.status = TASK_EXECUTING;
            }
        });
    }

    pub(super) fn save_continuation(
        &self, id: u64, cont_root: RootHandle, wait_slot_id: u64, cancel_shielded: bool,
    ) -> bool {
        self.records.with_mut(id, |task| {
            if !is_terminal_status(task.status) {
                task.status = if wait_slot_id == 0 { TASK_QUEUED } else { TASK_SUSPENDED };
            }
            task.entry = TaskEntry::Continuation { cont_root, wait_slot_id, cancel_shielded };
        }).is_some()
    }

    /// Request cancellation on `id`. Returns `(cancel_node_id, parked_wait_slot_id, delay_timer_id)`.
    pub(super) fn request_cancel(&self, id: u64) -> (u64, u64, u64) {
        if id == 0 || presettled_status(id).is_some() {
            return (0, 0, 0);
        }
        self.records.with_mut(id, |task| {
            if is_terminal_status(task.status) {
                return (0, 0, 0);
            }
            task.cancel_requested = true;
            let parked_slot = match task.entry {
                TaskEntry::Continuation { wait_slot_id, cancel_shielded: false, .. } => wait_slot_id,
                _ => 0,
            };
            let delay_timer = match task.entry {
                TaskEntry::DelayTimer { timer_id } => timer_id,
                _ => 0,
            };
            (task.cancel_node_id, parked_slot, delay_timer)
        }).unwrap_or((0, 0, 0))
    }

    /// Lazily install a `CancelNode` on a task that started with `cancel_node_id == 0`.
    /// Returns `(node_id, was_already_canceled)`.
    pub(super) fn ensure_cancel_node(
        &self,
        id: u64,
        alloc_node: impl FnOnce() -> u64,
    ) -> Option<(u64, bool)> {
        self.records.with_mut(id, |task| {
            if task.active_cancel_node_id != 0 {
                return (task.active_cancel_node_id, false);
            }
            let nid = alloc_node();
            if task.cancel_node_id == 0 {
                task.cancel_node_id = nid;
            }
            task.active_cancel_node_id = nid;
            (nid, task.cancel_requested)
        })
    }

    /// Mark a task record as requiring GC handle finalization before removal
    /// (used only on the cold unscoped fault/cancel path for finalizer-free spawned tasks).
    pub(super) fn mark_needs_finalizer(&self, id: u64) -> bool {
        self.records.with_mut(id, |task| {
            if task.handle_collected {
                task.handle_collected = false;
                true
            } else {
                false
            }
        }).unwrap_or(false)
    }

    pub(super) fn attach_delay_timer(&self, id: u64, timer_id: u64) -> bool {
        self.records.with_mut(id, |task| {
            if is_terminal_status(task.status) || task.cancel_requested {
                return false;
            }
            if let TaskEntry::DelayTimer { timer_id: slot } = &mut task.entry {
                *slot = timer_id;
                return true;
            }
            false
        }).unwrap_or(false)
    }

    pub(super) fn push_deadline(&self, id: u64, deadline: i64) -> Option<i64> {
        self.records.with_mut(id, |task| {
            let prev = task.deadline_ns;
            task.deadline_ns = super::types::min_nonzero_deadline(prev, deadline);
            prev
        })
    }

    pub(super) fn restore_deadline(&self, id: u64, deadline: i64) -> bool {
        self.records.with_mut(id, |task| task.deadline_ns = deadline).is_some()
    }

    pub(super) fn bind_cancel(&self, id: u64, node: u64) -> bool {
        self.records.with_mut(id, |task| task.active_cancel_node_id = node).is_some()
    }

    pub(super) fn unsubscribe(&self, id: u64, slot: u64) {
        if id == 0 || presettled_status(id).is_some() {
            return;
        }
        self.records.with_mut(id, |task| task.waiters.retain(|entry| entry.0 != slot));
    }

    pub(super) fn active_spawned_ids(&self) -> Vec<u64> {
        self.records.collect_ids(|r| {
            !matches!(r.entry, TaskEntry::Promise | TaskEntry::DelayTimer { .. })
                && !is_terminal_status(r.status)
        })
    }

    pub(super) fn abandon_worker(&self, id: u64) -> Option<(Option<RootHandle>, u64)> {
        let rec = self.records.remove(id)?;
        Some((rec.task_obj_root, rec.cancel_node_id))
    }

    pub(super) fn handle_collected(&self, id: u64) {
        self.records.remove_if(id, |task| {
            task.handle_collected = true;
            // A scope can still need the observation flag of a collected faulted task.
            task.scope_id == 0
        });
    }

    pub(super) fn release_scope(&self, id: u64) {
        self.records.remove_if(id, |task| {
            task.scope_id = 0;
            task.handle_collected
        });
    }

    pub(super) fn cutoff(&self) -> u64 {
        self.next_completion.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn set_cutoff(&self, value: u64) {
        self.next_completion.store(value, Ordering::Relaxed);
    }

    pub(super) fn claim(&self, id: u64, promise_only: bool) -> Option<Claim<'_>> {
        self.records.with_mut(id, |task| {
            if task.completing || is_terminal_status(task.status)
                || (promise_only && !matches!(task.entry, TaskEntry::Promise))
            {
                return None;
            }
            task.completing = true;
            Some(Claim { registry: self, id, root: task.task_obj_root, published: false })
        })?
    }

    pub(super) fn stream(&self, ids: &[u64]) -> Option<std::sync::Arc<crate::object::TaskCompletions>> {
        let queue = std::sync::Arc::new(crate::object::TaskCompletions::default());
        for (index, &id) in ids.iter().enumerate() {
            if presettled_status(id).is_some() {
                queue.state.lock().ready.push_back((1, index));
                continue;
            }
            let found = self.records.with_mut(id, |task| {
                if is_terminal_status(task.status) {
                    queue.state.lock().ready.push_back((task.completion_order, index));
                } else {
                    if task.streams.len() == task.streams.capacity() {
                        task.streams.retain(|(weak, _)| weak.strong_count() != 0);
                    }
                    task.streams.push((std::sync::Arc::downgrade(&queue), index));
                }
            });
            if found.is_none() {
                // Record was already retired upon successful completion.
                queue.state.lock().ready.push_back((1, index));
            }
        }
        // Completed before registration and completed during registration can interleave.
        queue.state.lock().ready.make_contiguous().sort_unstable();
        Some(queue)
    }

    /// Registration and terminal publication serialize on the same shard.
    pub(super) fn subscribe(&self, id: u64, slot: u64, hint: u32) -> bool {
        if presettled_status(id).is_some() {
            return false;
        }
        self.records.with_mut(id, |task| {
            if is_terminal_status(task.status) {
                return false;
            }
            task.waiters.push((slot, hint));
            true
        }).unwrap_or(false)
    }
}

impl Claim<'_> {
    pub(super) fn publish(mut self, status: u8) -> Option<Published> {
        debug_assert!(is_terminal_status(status));
        let mut published_out = None;
        self.registry.records.remove_if(self.id, |task| {
            let mut streams = SmallVec::new();
            let _order = (!task.streams.is_empty()).then(|| self.registry.stream_order.lock());
            task.completion_order = self.registry.next_completion.fetch_add(1, Ordering::Relaxed);
            task.status = status;
            let is_promise = matches!(task.entry, TaskEntry::Promise);
            if status == TASK_CANCELED && is_promise {
                task.cancel_requested = true;
            }
            for (weak, index) in std::mem::take(&mut task.streams) {
                if let Some(queue) = weak.upgrade() {
                    let mut state = queue.state.lock();
                    state.ready.push_back((task.completion_order, index));
                    if let Some(slot) = state.waiting.take() {
                        streams.push(slot);
                    }
                }
            }
            let settled_scope_id = task.scope_id;
            // Only faulted tasks retain their scope association until `scope_harvest_faults`
            // reads `exception_observed`; succeeded/canceled tasks detach immediately so
            // long-lived open `TaskScope`s never retain completed `TaskRecord`s.
            if status != TASK_FAULTED {
                task.scope_id = 0;
            }
            published_out = Some(Published {
                streams,
                scope_id: settled_scope_id,
                cancel_node_id: task.cancel_node_id,
                detached: task.detached,
                is_promise,
                root: task.task_obj_root.take(),
                waiters: std::mem::take(&mut task.waiters),
            });
            task.scope_id == 0 && task.handle_collected
        });
        self.published = true;
        published_out
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if !self.published {
            self.registry.records.with_mut(self.id, |task| task.completing = false);
        }
    }
}

#[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
pub(crate) struct DebugTask {
    pub id: u64,
    pub scope_id: u64,
    pub state: &'static str,
    pub cancel_requested: bool,
    pub waiters: usize,
}

#[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
impl super::TaskRuntime {
    pub(crate) fn debug_tasks(&self, limit: usize) -> (Vec<DebugTask>, bool) {
        let (mut rows, truncated) = self.tasks.records.debug_rows(limit, |id, task| {
            let state = match task.status {
                TASK_CREATED => "created",
                TASK_COMPLETED => "succeeded",
                TASK_FAULTED => "faulted",
                TASK_CANCELED => "canceled",
                _ if task.completing => "completing",
                TASK_QUEUED => match task.entry {
                    TaskEntry::Continuation { wait_slot_id: 0, .. } => "yielded",
                    _ => "queued",
                },
                TASK_EXECUTING => "running",
                TASK_SUSPENDED => match task.entry {
                    TaskEntry::Promise => "promise",
                    _ => "suspended",
                },
                _ => "running",
            };
            DebugTask {
                id, scope_id: task.scope_id, state, cancel_requested: task.cancel_requested,
                waiters: task.waiters.len(),
            }
        });
        rows.sort_unstable_by_key(|row| row.id);
        (rows, truncated)
    }
}
