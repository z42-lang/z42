//! Cancellation graph and node lifetimes. No task, timer or wait-slot locks.

use indexmap::IndexSet;
use rustc_hash::FxBuildHasher;
use smallvec::SmallVec;

use super::types::ShardedTable;

#[derive(Default)]
pub(crate) struct CancellationRegistry {
    nodes: ShardedTable<CancelNode>,
    timers: Option<std::sync::Arc<super::timer::TimerDriver>>,
}

/// Detached work. No node lock may survive into wait arbitration.
#[must_use]
#[derive(Default)]
pub(super) struct Cascade {
    pub(super) slots: Vec<u64>,
    pub(super) callbacks: Vec<i64>,
    pub(super) retired: Vec<u64>,
    pub(super) timers: Vec<u64>,
}

/// Hierarchical cancellation tree node (`CancellationSource`, `TaskScope`, or child `Task`).
struct CancelNode {
    parent_id: u64,
    extra_parents: SmallVec<[u64; 2]>,
    canceled: bool,
    owner_released: bool,
    token_exports: usize,
    children: IndexSet<u64, FxBuildHasher>,
    bound_wait_slots: SmallVec<[u64; 2]>,
    callback_ids: SmallVec<[i64; 2]>,
    timer_ids: SmallVec<[u64; 1]>,
}

impl CancelNode {
    fn reclaimable(&self) -> bool {
        self.owner_released
            && self.token_exports == 0
            && self.children.is_empty()
            && self.bound_wait_slots.is_empty()
            && self.callback_ids.is_empty()
    }
}

impl CancellationRegistry {
    pub(super) fn with_timers(timers: std::sync::Arc<super::timer::TimerDriver>) -> Self {
        Self {
            nodes: ShardedTable::default(),
            timers: Some(timers),
        }
    }

    pub(super) fn diagnostic_len(&self) -> Option<usize> {
        self.nodes.diagnostic_len()
    }

    #[cfg(test)]
    pub(crate) fn with_exports<R>(&self, id: u64, f: impl FnOnce(usize) -> R) -> Option<R> {
        self.nodes.with(id, |node| f(node.token_exports))
    }

    #[cfg(test)]
    pub(super) fn is_live_uncanceled(&self, id: u64) -> bool {
        self.nodes.with(id, |node| !node.canceled) == Some(true)
    }

    pub(super) fn insert(&self, id: u64, parent_id: u64) {
        self.nodes.insert(
            id,
            CancelNode {
                parent_id,
                extra_parents: SmallVec::new(),
                canceled: false,
                owner_released: false,
                token_exports: 0,
                children: Default::default(),
                bound_wait_slots: SmallVec::new(),
                callback_ids: SmallVec::new(),
                timer_ids: SmallVec::new(),
            },
        );
    }

    /// Attach a `CancelAfter` timer ID to `node_id`. Returns `false` if the node is
    /// already canceled or reclaimed (caller should immediately cancel `timer_id`).
    pub(super) fn attach_timer(&self, node_id: u64, timer_id: u64) -> bool {
        if node_id == 0 || timer_id == 0 {
            return false;
        }
        self.nodes
            .with_mut(node_id, |node| {
                if node.canceled {
                    false
                } else {
                    node.timer_ids.push(timer_id);
                    true
                }
            })
            .unwrap_or(false)
    }

    // One hold per CurrentToken read. Value copies share the same GC handle.
    pub(crate) fn export_token(&self, node_id: u64) -> bool {
        node_id != 0 && self.nodes.with_mut(node_id, |node| node.token_exports += 1).is_some()
    }

    pub(crate) fn release_export(&self, node_id: u64) {
        let retired = self.nodes.with_mut(node_id, |node| {
            node.token_exports -= 1;
            node.reclaimable()
        });
        if retired == Some(true) {
            self.reclaim_cancel_nodes(node_id, false);
        }
    }

    pub(crate) fn release_owner(&self, node_id: u64) {
        self.reclaim_cancel_nodes(node_id, true);
    }

    /// Drop retired leaves and follow their primary and linked parent edges upwards.
    /// No two node shards are locked together, and any attached timers are canceled
    /// only after all shard locks are released.
    fn reclaim_cancel_nodes(&self, root_id: u64, release_owner: bool) {
        let mut timers: SmallVec<[u64; 2]> = SmallVec::new();
        let mut pending: SmallVec<[(u64, bool); 4]> = SmallVec::new();
        if root_id != 0 {
            pending.push((root_id, release_owner));
        }
        while let Some((node_id, release)) = pending.pop() {
            let Some(node) = self.nodes.remove_if(node_id, |node| {
                node.owner_released |= release;
                node.reclaimable()
            }) else {
                continue;
            };
            timers.extend(node.timer_ids);
            if node.parent_id != 0 && self.remove_cancel_child(node.parent_id, node_id) {
                pending.push((node.parent_id, false));
            }
            for parent_id in node.extra_parents {
                if parent_id != 0 && self.remove_cancel_child(parent_id, node_id) {
                    pending.push((parent_id, false));
                }
            }
        }
        self.cancel_timers(&timers);
    }

    fn cancel_timers(&self, timers: &[u64]) {
        if !timers.is_empty() {
            if let Some(driver) = &self.timers {
                for &tid in timers {
                    driver.cancel(tid);
                }
            }
        }
    }

    /// Attach `child_id` as a linked child of `parent_id` and record the reverse edge on
    /// `child_id` so explicit `Dispose` or GC reclamation detaches it cleanly.
    /// Returns `true` only when `parent_id` was already canceled.
    #[must_use]
    pub(super) fn link_linked_parent(&self, parent_id: u64, child_id: u64) -> bool {
        if parent_id == 0 || child_id == 0 || parent_id == child_id {
            return false;
        }
        if self.link_child(parent_id, child_id) {
            return true;
        }
        let attached = self
            .nodes
            .with_mut(child_id, |child| {
                if !child.extra_parents.contains(&parent_id) {
                    child.extra_parents.push(parent_id);
                }
            })
            .is_some();
        if !attached {
            self.unlink(parent_id, child_id);
        }
        false
    }

    /// Detach all linked parent edges and cancel pending timers owned by `node_id`.
    /// The node itself stays alive for `IsCanceled` queries until its owner handle is GC'd.
    pub(super) fn detach_linked_parents_and_timers(&self, node_id: u64) {
        if node_id == 0 {
            return;
        }
        let Some((parents, timers)) = self.nodes.with_mut(node_id, |node| {
            (
                std::mem::take(&mut node.extra_parents),
                std::mem::take(&mut node.timer_ids),
            )
        }) else {
            return;
        };
        for parent_id in parents {
            self.unlink(parent_id, node_id);
        }
        self.cancel_timers(&timers);
    }

    /// Attach the child under the parent shard lock. Return true only when the
    /// parent was already canceled, so the scheduler must cancel the child directly.
    #[must_use]
    pub(super) fn link_child(&self, parent_id: u64, child_id: u64) -> bool {
        if parent_id == 0 || child_id == 0 || parent_id == child_id {
            return false;
        }
        self.nodes.with_mut(parent_id, |parent| {
            if parent.canceled {
                return true;
            }
            parent.children.insert(child_id);
            false
        }).unwrap_or(false)
    }

    fn remove_cancel_child(&self, parent_id: u64, child_id: u64) -> bool {
        if parent_id == 0 || child_id == 0 {
            return false;
        }
        self.nodes
            .with_mut(parent_id, |parent| {
                parent.children.swap_remove(&child_id) && parent.reclaimable()
            })
            .unwrap_or(false)
    }

    pub(super) fn unlink(&self, parent_id: u64, child_id: u64) {
        if self.remove_cancel_child(parent_id, child_id) {
            self.reclaim_cancel_nodes(parent_id, false);
        }
    }

    pub(super) fn detach_parent(&self, child_id: u64) {
        let parent_id = self
            .nodes
            .with_mut(child_id, |child| std::mem::take(&mut child.parent_id))
            .unwrap_or(0);
        self.unlink(parent_id, child_id);
    }

    #[inline]
    pub(crate) fn is_canceled(&self, node_id: u64) -> bool {
        if node_id == 0 {
            return false;
        }
        self.nodes
            .with(node_id, |n| n.canceled)
            .unwrap_or(false)
    }

    /// Bind a `WaitSlot` to `node_id`. Returns `false` if `node_id` is already canceled.
    pub(super) fn bind_wait(&self, node_id: u64, slot_id: u64) -> bool {
        if node_id == 0 {
            return true;
        }
        self.nodes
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

    pub(super) fn unbind_wait(&self, node_id: u64, slot_id: u64) {
        if node_id == 0 || slot_id == 0 {
            return;
        }
        let reclaimable = self.nodes.with_mut(node_id, |node| {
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
    pub(crate) fn register_callback(&self, node_id: u64, callback_id: i64) -> bool {
        if node_id == 0 {
            return true;
        }
        self.nodes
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

    pub(crate) fn unregister_callback(&self, node_id: u64, callback_id: i64) {
        if node_id == 0 {
            return;
        }
        let reclaimable = self.nodes.with_mut(node_id, |node| {
            if let Some(pos) = node.callback_ids.iter().position(|&c| c == callback_id) {
                node.callback_ids.remove(pos);
            }
            node.reclaimable()
        });
        if reclaimable == Some(true) {
            self.reclaim_cancel_nodes(node_id, false);
        }
    }

    /// Drain each reachable node once. Reverse callbacks within a node, preserving
    /// the traversal order across nodes, including those shared by two parents.
    pub(super) fn cascade(&self, root_node_id: u64) -> Cascade {
        let mut work = Cascade::default();
        if root_node_id == 0 {
            return work;
        }
        let mut stack = vec![root_node_id];
        while let Some(nid) = stack.pop() {
            let step = self.nodes.with_mut(nid, |node| {
                if node.canceled {
                    return None;
                }
                node.canceled = true;
                let children: Vec<u64> = node.children.iter().copied().collect();
                let slots: Vec<u64> = node.bound_wait_slots.drain(..).collect();
                let mut cbs: Vec<i64> = node.callback_ids.drain(..).collect();
                let timers: SmallVec<[u64; 1]> = node.timer_ids.drain(..).collect();
                cbs.reverse();
                Some((children, slots, cbs, timers, node.reclaimable()))
            });
            if let Some(Some((children, slots, cbs, timers, reclaimable))) = step {
                for child in children {
                    stack.push(child);
                }
                work.slots.extend(slots);
                work.callbacks.extend(cbs);
                work.timers.extend(timers);
                if reclaimable {
                    work.retired.push(nid);
                }
            }
        }

        work
    }

    pub(super) fn reclaim_retired(&self, retired: Vec<u64>) {
        for node_id in retired {
            self.reclaim_cancel_nodes(node_id, false);
        }
    }
}

#[cfg(test)]
#[path = "cancel_tests.rs"]
mod cancel_tests;
