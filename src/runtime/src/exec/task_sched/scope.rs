//! Scope membership and settlement. Release the scope shard before cancellation or wakeup.
use super::{ArrayObj, BuiltinError, ScopeRecord, TaskRuntime, Value, VmContext, WaitKind, WaitSlot,
            WAIT_READY, TASK_FAULTED, push_park_sentinel};

impl TaskRuntime {
    pub(super) fn scope_cancel_node(&self, scope_id: u64) -> Option<u64> {
        self.scopes.with(scope_id, |s| s.cancel_node_id)
    }

    pub(super) fn attach_child(&self, scope_id: u64, task_id: u64) -> bool {
        self.scopes.with_mut(scope_id, |scope| {
            if scope.closing { return false; }
            scope.active_children += 1;
            scope.children.push(task_id);
            true
        }).unwrap_or(false)
    }

    // ── Scopes ───────────────────────────────────────────────────────────────

    pub(crate) fn scope_new(&self, ctx: &VmContext, supervise: bool) -> i64 {
        let scope_id = self.alloc_id();
        let parent_cancel = self.current_cancel_node(ctx);
        let cancel_node_id = self.new_cancel_node(parent_cancel);
        let already_canceled = self.cancellation.is_canceled(cancel_node_id);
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
        self.cancellation.detach_parent(scope.cancel_node_id);
        self.cancellation.release_owner(scope.cancel_node_id);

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

    pub(super) fn on_scope_child_settled(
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
}
