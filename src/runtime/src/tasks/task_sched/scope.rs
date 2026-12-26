//! Scope membership and settlement. Release the scope shard before cancellation or wakeup.
use super::{ArrayObject, BuiltinError, ShardedTable, TaskRuntime, Value, WaitKind, WaitSlot,
            WAIT_READY, TASK_FAULTED};

use crate::gc::{Heap, RootHandle};

/// Structured concurrency scope record (`Task.Scope()` or `Task.Supervise()`).
struct ScopeRecord {
    supervise: bool,
    cancel_node_id: u64,
    canceled: bool,
    closing: bool,
    active_children: usize,
    faulted_children: Vec<(u64, RootHandle)>,
    cleanup_error_count: u32,
    join_wait_slot: Option<u64>,
}

/// A removed scope keeps its original fault pins until the result array
/// owns the values. Dropping the batch releases even unread entries.
struct HarvestedFaults<'a> {
    heap: &'a Heap,
    entries: Vec<(u64, RootHandle)>,
}

impl Drop for HarvestedFaults<'_> {
    fn drop(&mut self) {
        for &(_, root) in &self.entries {
            self.heap.unpin_root(root);
        }
    }
}

/// No task, cancellation or waiter table is accessed under a scope lock.
#[derive(Default)]
pub(super) struct ScopeRegistry {
    records: ShardedTable<ScopeRecord>,
}

#[derive(Default)]
struct Settlement {
    cancel: Option<u64>,
    wake: Option<u64>,
}

impl ScopeRegistry {
    pub(super) fn diagnostic_len(&self) -> Option<usize> {
        self.records.diagnostic_len()
    }

    fn insert(&self, scope_id: u64, supervise: bool, cancel_node_id: u64, canceled: bool) {
        self.records.insert(scope_id, ScopeRecord {
            supervise,
            cancel_node_id,
            canceled,
            closing: false,
            active_children: 0,
            faulted_children: Vec::new(),
            cleanup_error_count: 0,
            join_wait_slot: None,
        });
    }

    pub(super) fn cancel_node(&self, scope_id: u64) -> Option<u64> {
        self.records.with(scope_id, |s| s.cancel_node_id)
    }

    pub(super) fn attach_child(&self, scope_id: u64) -> bool {
        self.records.with_mut(scope_id, |scope| {
            if scope.closing { return false; }
            scope.active_children += 1;
            true
        }).unwrap_or(false)
    }

    fn request_cancel(&self, id: u64) -> Option<u64> {
        self.records.with_mut(id, |s| {
            s.canceled = true;
            s.cancel_node_id
        })
    }

    // The allocator only reserves an ID. Publish the wait slot after unlocking.
    fn begin_join(&self, id: u64, reserve: impl FnOnce() -> u64) -> Option<u64> {
        self.records.with_mut(id, |scope| {
            scope.closing = true;
            if scope.active_children == 0 {
                return None;
            }
            let slot = reserve();
            scope.join_wait_slot = Some(slot);
            Some(slot)
        })?
    }

    pub(super) fn drained(&self, id: u64) -> bool {
        self.records.with(id, |scope| scope.active_children == 0).unwrap_or(true)
    }

    fn settle(&self, id: u64, child: u64, fault: Option<RootHandle>) -> Option<Settlement> {
        self.records.with_mut(id, |scope| {
            let mut actions = Settlement::default();
            scope.active_children = scope.active_children.saturating_sub(1);
            if let Some(root) = fault {
                if scope.closing && !scope.faulted_children.is_empty() {
                    scope.cleanup_error_count = scope.cleanup_error_count.saturating_add(1);
                }
                scope.faulted_children.push((child, root));
                if !scope.supervise && !scope.canceled {
                    scope.canceled = true;
                    actions.cancel = Some(scope.cancel_node_id);
                }
            }
            if scope.active_children == 0 {
                actions.wake = scope.join_wait_slot.take();
            }
            actions
        })
    }

    fn cleanup_errors(&self, id: u64) -> u32 {
        self.records.with(id, |scope| scope.cleanup_error_count).unwrap_or(0)
    }

    fn take(&self, id: u64) -> Option<ScopeRecord> {
        self.records.remove(id)
    }
}

impl TaskRuntime {
    pub(crate) fn scope_new(&self, exec: &crate::exec::ThreadExecState, supervise: bool) -> i64 {
        let scope_id = self.alloc_id_for(exec);
        let parent_cancel = self.ensure_current_cancel_node(exec);
        let cancel_node_id = self.new_cancel_node_for(exec, parent_cancel);
        let already_canceled = self.cancellation.is_canceled(cancel_node_id);
        self.scopes.insert(scope_id, supervise, cancel_node_id, already_canceled);
        scope_id as i64
    }

    #[cfg(test)]
    pub(crate) fn scope_cancel(&self, scope_id: u64) {
        if let Some(nid) = self.scopes.request_cancel(scope_id) {
            self.cancel_node_cascade(nid);
        }
    }

    pub(crate) fn scope_cancel_sync(
        &self,
        exec: &crate::exec::ThreadExecState,
        scope_id: u64,
    ) {
        if let Some(nid) = self.scopes.request_cancel(scope_id) {
            self.cancel_node_cascade_sync(exec, nid);
        }
    }

    pub(crate) fn scope_join(
        &self, heap: &Heap, exec: &crate::exec::ThreadExecState, scope_id: u64,
    ) -> Result<(), BuiltinError> {
        let Some(slot_id) = self.scopes.begin_join(scope_id, || self.alloc_id_for(exec)) else {
            return Ok(());
        };
        let waiter_tid = exec.current_task_id();
        self.wait_slots.insert(
            slot_id,
            WaitSlot::new(waiter_tid, WaitKind::ScopeJoin, 0),
        );
        // Re-check in case the last child completed between reading `active_children` and inserting `WaitSlot`.
        if self.scopes.drained(scope_id) {
            self.win_wait_slot(slot_id, WAIT_READY, 0);
        }
        self.park_task_wait(heap, exec, slot_id)
    }

    pub(crate) fn scope_harvest_faults(&self, heap: &Heap, scope_id: u64) -> Value {
        let Some(scope) = self.scopes.take(scope_id) else {
            return Value::Null;
        };
        let faults = HarvestedFaults { heap, entries: scope.faulted_children };
        self.cancellation.detach_parent(scope.cancel_node_id);
        self.cancellation.release_owner(scope.cancel_node_id);

        let mut unobserved = Vec::new();
        for &(child_id, eroot) in &faults.entries {
            let observed = self
                .tasks
                .with(child_id, |r| r.exception_observed)
                .unwrap_or(false);
            if !observed {
                if let Some(exc_val) = heap.read_root(eroot) {
                    unobserved.push(exc_val);
                }
            }
            self.tasks.release_scope(child_id);
        }

        if unobserved.is_empty() {
            return Value::Null;
        }
        ArrayObject::alloc_typed(heap, "Std.Exception", unobserved)
    }

    pub(crate) fn scope_cleanup_error_count(&self, scope_id: u64) -> i64 {
        self.scopes.cleanup_errors(scope_id) as i64
    }

    pub(super) fn on_scope_child_settled(
        &self,
        heap: &Heap,
        scope_id: u64,
        child_task_id: u64,
        final_status: u8,
        exc_val: Value,
    ) {
        let fault_root = if final_status == TASK_FAULTED && !matches!(exc_val, Value::Null) {
            Some(heap.pin_persistent_root(exc_val))
        } else {
            None
        };

        let Some(actions) = self.scopes.settle(scope_id, child_task_id, fault_root) else {
            if let Some(root) = fault_root {
                heap.unpin_root(root);
            }
            if final_status == TASK_FAULTED {
                self.tasks.release_scope(child_task_id);
            }
            return;
        };
        if final_status == TASK_FAULTED && fault_root.is_none() {
            self.tasks.release_scope(child_task_id);
        }
        if let Some(node) = actions.cancel {
            self.cancel_node_cascade(node);
        }
        if let Some(slot) = actions.wake {
            self.win_wait_slot(slot, WAIT_READY, 0);
        }
    }
}

#[cfg(test)]
#[path = "scope_tests.rs"]
mod scope_tests;
