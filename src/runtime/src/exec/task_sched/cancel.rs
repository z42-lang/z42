//! Hierarchical cancellation tree (`CancelNode`) operations on `TaskRuntime`.

use smallvec::SmallVec;

use super::types::{CancelNode, WAIT_CANCELED};
use super::TaskRuntime;

impl TaskRuntime {
    /// Allocate a new `CancelNode`, optionally linked under `parent_id` (`0` = root).
    /// If the parent is already canceled, the new node starts in the `canceled = true` state.
    pub(crate) fn new_cancel_node(&self, parent_id: u64) -> u64 {
        let id = self.alloc_id();
        self.cancel_nodes.insert(
            id,
            CancelNode {
                parent_id,
                canceled: false,
                children: SmallVec::new(),
                bound_wait_slots: SmallVec::new(),
                callback_ids: SmallVec::new(),
            },
        );
        // The parent can start a cascade as soon as it sees the edge.
        self.link_cancel_child(parent_id, id);
        id
    }

    /// Link an existing `child_id` under an additional `parent_id` (`Cancellation.Bind` DAG edge).
    /// If `parent_id` is already canceled, immediately cascades cancellation to `child_id`.
    pub(crate) fn link_cancel_child(&self, parent_id: u64, child_id: u64) {
        if parent_id == 0 || child_id == 0 || parent_id == child_id {
            return;
        }
        let parent_already_canceled = self
            .cancel_nodes
            .with_mut(parent_id, |parent| {
                if parent.canceled {
                    true
                } else {
                    if !parent.children.contains(&child_id) {
                        parent.children.push(child_id);
                    }
                    false
                }
            })
            .unwrap_or(false);
        if parent_already_canceled {
            self.cancel_node_cascade(child_id);
        }
    }

    /// Remove `child_id` from `parent_id`'s children list (`Cancellation.Bind` ScopeGuard disposal).
    pub(crate) fn unlink_cancel_node(&self, parent_id: u64, child_id: u64) {
        if parent_id == 0 || child_id == 0 {
            return;
        }
        self.cancel_nodes.with_mut(parent_id, |parent| {
            if let Some(pos) = parent.children.iter().position(|&c| c == child_id) {
                parent.children.swap_remove(pos);
            }
        });
    }

    #[inline]
    pub(crate) fn is_cancel_node_canceled(&self, node_id: u64) -> bool {
        if node_id == 0 {
            return false;
        }
        self.cancel_nodes
            .with(node_id, |n| n.canceled)
            .unwrap_or(false)
    }

    /// Bind a `WaitSlot` to `node_id`. Returns `false` if `node_id` is already canceled.
    pub(crate) fn bind_wait_slot_to_cancel(&self, node_id: u64, slot_id: u64) -> bool {
        if node_id == 0 {
            return true;
        }
        self.cancel_nodes
            .with_mut(node_id, |node| {
                if node.canceled {
                    false
                } else {
                    node.bound_wait_slots.push(slot_id);
                    true
                }
            })
            .unwrap_or(true)
    }

    pub(crate) fn unbind_wait_slot_from_cancel(&self, node_id: u64, slot_id: u64) {
        if node_id == 0 || slot_id == 0 {
            return;
        }
        self.cancel_nodes.with_mut(node_id, |node| {
            if let Some(pos) = node.bound_wait_slots.iter().position(|&s| s == slot_id) {
                node.bound_wait_slots.swap_remove(pos);
            }
        });
    }

    /// Register a managed callback ID on `node_id`. Returns `false` if `node_id` is already
    /// canceled (caller should run the callback synchronously and immediately).
    pub(crate) fn register_cancel_callback(&self, node_id: u64, callback_id: i64) -> bool {
        if node_id == 0 {
            return true;
        }
        self.cancel_nodes
            .with_mut(node_id, |node| {
                if node.canceled {
                    false
                } else {
                    node.callback_ids.push(callback_id);
                    true
                }
            })
            .unwrap_or(true)
    }

    pub(crate) fn unregister_cancel_callback(&self, node_id: u64, callback_id: i64) {
        if node_id == 0 {
            return;
        }
        self.cancel_nodes.with_mut(node_id, |node| {
            if let Some(pos) = node.callback_ids.iter().position(|&c| c == callback_id) {
                node.callback_ids.remove(pos);
            }
        });
    }

    /// Cascade cancellation across `root_node_id` and all descendants.
    /// Wakes every bound `WaitSlot` via single-winner CAS (`WAIT_CANCELED`) and collects
    /// registered callback IDs in LIFO order onto `fired_callbacks`.
    pub(crate) fn cancel_node_cascade(&self, root_node_id: u64) -> Vec<i64> {
        if root_node_id == 0 {
            return Vec::new();
        }
        let mut stack = vec![root_node_id];
        let mut slots_to_win: Vec<u64> = Vec::new();
        let mut callbacks_lifo: Vec<i64> = Vec::new();

        while let Some(nid) = stack.pop() {
            let step = self.cancel_nodes.with_mut(nid, |node| {
                if node.canceled {
                    return None;
                }
                node.canceled = true;
                let children: Vec<u64> = node.children.iter().copied().collect();
                let slots: Vec<u64> = node.bound_wait_slots.drain(..).collect();
                let mut cbs: Vec<i64> = node.callback_ids.drain(..).collect();
                cbs.reverse();
                Some((children, slots, cbs))
            });
            if let Some(Some((children, slots, cbs))) = step {
                for child in children {
                    stack.push(child);
                }
                slots_to_win.extend(slots);
                callbacks_lifo.extend(cbs);
            }
        }

        if !callbacks_lifo.is_empty() {
            self.fired_callbacks.lock().extend(callbacks_lifo.iter().copied());
        }
        for slot_id in slots_to_win {
            self.win_wait_slot(slot_id, WAIT_CANCELED, 0);
        }
        callbacks_lifo
    }

    /// Pop one queued managed cancellation callback ID (`0` when empty).
    pub(crate) fn pop_fired_callback(&self) -> i64 {
        self.fired_callbacks.lock().pop_front().unwrap_or(0)
    }
}
