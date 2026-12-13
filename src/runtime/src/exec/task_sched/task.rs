//! Task records, completion publication and managed handle retirement.
use super::types::{is_terminal_status, ShardedTable, TaskEntry, TaskRecord, TASK_CANCELED};
use crate::gc::RootHandle;
use smallvec::SmallVec;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) struct TaskRegistry {
    records: ShardedTable<TaskRecord>,
    next_completion: AtomicU64,
}

pub(super) struct Published {
    pub(super) scope_id: u64,
    pub(super) cancel_node_id: u64,
    pub(super) detached: bool,
    pub(super) root: Option<RootHandle>,
    pub(super) waiters: SmallVec<[(u64, u32); 2]>,
}

/// The winner writes the managed field outside the shard lock. Dropping an
/// unpublished claim (e.g. missing promise target) permits another attempt.
pub(super) struct Claim<'a> {
    registry: &'a TaskRegistry,
    id: u64,
    pub(super) root: Option<RootHandle>,
    published: bool,
}

impl TaskRegistry {
    pub(super) fn new() -> Self {
        Self { records: ShardedTable::new(), next_completion: AtomicU64::new(1) }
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

    pub(super) fn with_mut<R>(&self, id: u64, edit: impl FnOnce(&mut TaskRecord) -> R) -> Option<R> {
        self.records.with_mut(id, edit)
    }

    pub(super) fn active_detached_ids(&self) -> Vec<u64> {
        self.records.collect_ids(|r| r.detached && !is_terminal_status(r.status))
    }

    pub(super) fn abandon_worker(&self, id: u64) -> Option<RootHandle> {
        self.records.remove(id)?.task_obj_root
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

    /// Registration and terminal publication serialize on the same shard.
    pub(super) fn subscribe(&self, id: u64, slot: u64, hint: u32) -> bool {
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
        let result = self.registry.records.with_mut(self.id, |task| {
            task.completion_order = self.registry.next_completion.fetch_add(1, Ordering::Relaxed);
            task.status = status;
            if status == TASK_CANCELED && matches!(task.entry, TaskEntry::Promise) {
                task.cancel_requested = true;
            }
            Published {
                scope_id: task.scope_id,
                cancel_node_id: task.cancel_node_id,
                detached: task.detached,
                root: task.task_obj_root.take(),
                waiters: std::mem::take(&mut task.waiters),
            }
        });
        self.published = true;
        result
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if !self.published {
            self.registry.records.with_mut(self.id, |task| task.completing = false);
        }
    }
}
