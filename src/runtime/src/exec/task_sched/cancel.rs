//! Hierarchical cancellation tree (`CancelNode`) operations on `TaskRuntime`.

use smallvec::SmallVec;

use super::types::{CancelNode, WAIT_CANCELED};
use super::TaskRuntime;

impl CancelNode {
    fn reclaimable(&self) -> bool {
        self.owner_released
            && self.token_exports == 0
            && self.children.is_empty()
            && self.bound_wait_slots.is_empty()
            && self.callback_ids.is_empty()
    }
}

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
                owner_released: false,
                token_exports: 0,
                children: Default::default(),
                bound_wait_slots: SmallVec::new(),
                callback_ids: SmallVec::new(),
            },
        );
        // The parent can start a cascade as soon as it sees the edge.
        self.link_cancel_child(parent_id, id);
        id
    }

    // One hold per CurrentToken read. Value copies share the same GC handle.
    pub(crate) fn export_cancel_token(&self, node_id: u64) -> bool {
        node_id != 0 && self.cancel_nodes.with_mut(node_id, |node| node.token_exports += 1).is_some()
    }

    pub(crate) fn release_cancel_export(&self, node_id: u64) {
        let retired = self.cancel_nodes.with_mut(node_id, |node| {
            node.token_exports -= 1;
            node.reclaimable()
        });
        if retired == Some(true) {
            self.reclaim_cancel_nodes(node_id, false);
        }
    }

    pub(crate) fn release_cancel_owner(&self, node_id: u64) {
        self.reclaim_cancel_nodes(node_id, true);
    }

    /// Drop retired leaves and follow their primary edges upwards. Bound nodes detach
    /// their secondary edge before retirement. No two node shards are locked together.
    fn reclaim_cancel_nodes(&self, mut node_id: u64, mut release_owner: bool) {
        while node_id != 0 {
            let Some(node) = self.cancel_nodes.remove_if(node_id, |node| {
                node.owner_released |= release_owner;
                node.reclaimable()
            }) else {
                return;
            };
            if !self.remove_cancel_child(node.parent_id, node_id) {
                return;
            }
            node_id = node.parent_id;
            release_owner = false;
        }
    }

    /// Link `child_id` under `parent_id`. Callers add each edge once.
    /// If `parent_id` is already canceled, immediately cascades cancellation to `child_id`.
    pub(crate) fn link_cancel_child(&self, parent_id: u64, child_id: u64) {
        if parent_id == 0 || child_id == 0 || parent_id == child_id {
            return;
        }
        let parent_already_canceled = self
            .cancel_nodes
            .with_mut(parent_id, |parent| {
                if parent.canceled {
                    return true;
                }
                parent.children.insert(child_id);
                false
            })
            .unwrap_or(false);
        if parent_already_canceled {
            self.cancel_node_cascade(child_id);
        }
    }

    fn remove_cancel_child(&self, parent_id: u64, child_id: u64) -> bool {
        if parent_id == 0 || child_id == 0 {
            return false;
        }
        self.cancel_nodes
            .with_mut(parent_id, |parent| {
                parent.children.swap_remove(&child_id) && parent.reclaimable()
            })
            .unwrap_or(false)
    }

    pub(crate) fn unlink_cancel_node(&self, parent_id: u64, child_id: u64) {
        if self.remove_cancel_child(parent_id, child_id) {
            self.reclaim_cancel_nodes(parent_id, false);
        }
    }

    pub(crate) fn detach_cancel_parent(&self, child_id: u64) {
        let parent_id = self
            .cancel_nodes
            .with_mut(child_id, |child| std::mem::take(&mut child.parent_id))
            .unwrap_or(0);
        self.unlink_cancel_node(parent_id, child_id);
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
        let reclaimable = self.cancel_nodes.with_mut(node_id, |node| {
            if let Some(pos) = node.bound_wait_slots.iter().position(|&s| s == slot_id) {
                node.bound_wait_slots.swap_remove(pos);
            }
            node.reclaimable()
        });
        if reclaimable == Some(true) {
            self.reclaim_cancel_nodes(node_id, false);
        }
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
        let reclaimable = self.cancel_nodes.with_mut(node_id, |node| {
            if let Some(pos) = node.callback_ids.iter().position(|&c| c == callback_id) {
                node.callback_ids.remove(pos);
            }
            node.reclaimable()
        });
        if reclaimable == Some(true) {
            self.reclaim_cancel_nodes(node_id, false);
        }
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
        let mut retired_leaves = Vec::new();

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
                Some((children, slots, cbs, node.reclaimable()))
            });
            if let Some(Some((children, slots, cbs, reclaimable))) = step {
                for child in children {
                    stack.push(child);
                }
                slots_to_win.extend(slots);
                callbacks_lifo.extend(cbs);
                if reclaimable {
                    retired_leaves.push(nid);
                }
            }
        }

        if !callbacks_lifo.is_empty() {
            self.fired_callbacks.lock().extend(callbacks_lifo.iter().copied());
        }
        for slot_id in slots_to_win {
            self.win_wait_slot(slot_id, WAIT_CANCELED, 0);
        }
        for node_id in retired_leaves {
            self.reclaim_cancel_nodes(node_id, false);
        }
        callbacks_lifo
    }

    /// Pop one queued managed cancellation callback ID (`0` when empty).
    pub(crate) fn pop_fired_callback(&self) -> i64 {
        self.fired_callbacks.lock().pop_front().unwrap_or(0)
    }
}
