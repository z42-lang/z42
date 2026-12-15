//! Bounded storage for recomputable type queries, never for loader bindings.
//! Rotation affects retention only. Namespace reload still invalidates both
//! windows and the fixed-size front caches together.
use parking_lot::{Mutex, MutexGuard};
use rustc_hash::FxHashMap;

// Keep a full prior window so a burst crossing the boundary does not flush
// the working set. Hits need no bookkeeping or promotion.
const WINDOW: usize = 8192;

pub(super) struct QueryMemo<K, V> {
    recent: FxHashMap<K, V>,
    prior: FxHashMap<K, V>,
}

impl<K, V> Default for QueryMemo<K, V> {
    fn default() -> Self {
        Self { recent: Default::default(), prior: Default::default() }
    }
}

impl<K: Eq + std::hash::Hash, V> QueryMemo<K, V> {
    #[inline]
    pub(super) fn get(&self, key: &K) -> Option<&V> {
        self.recent.get(key).or_else(|| self.prior.get(key))
    }

    /// Call under the same guard used to validate the namespace generation.
    /// Release the lock before dropping the displaced table and its owner names.
    pub(super) fn publish(mut memo: MutexGuard<'_, Self>, key: K, value: V) {
        let retired = if memo.recent.len() == WINDOW {
            let full = std::mem::take(&mut memo.recent);
            Some(std::mem::replace(&mut memo.prior, full))
        } else {
            None
        };
        memo.recent.insert(key, value);
        drop(memo);
        drop(retired);
    }

    pub(super) fn len(&self) -> usize {
        self.recent.len() + self.prior.len()
    }

    pub(super) fn usage(table: &Mutex<Self>) -> Option<(usize, usize)> {
        let memo = table.try_lock()?;
        Some((memo.len(), memo.recent.capacity() + memo.prior.capacity()))
    }
}
