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
        // Another resolver may have published this key while we computed,
        // even far enough back to be in the previous window. Replace in place
        // (owner hash collisions need the new value), without promoting it.
        if let Some(slot) = memo.prior.get_mut(&key) {
            let old = std::mem::replace(slot, value);
            drop(memo);
            drop(old);
            return;
        }
        let retired = if memo.recent.len() == WINDOW && !memo.recent.contains_key(&key) {
            let full = std::mem::take(&mut memo.recent);
            Some(std::mem::replace(&mut memo.prior, full))
        } else {
            None
        };
        let replaced = memo.recent.insert(key, value);
        drop(memo);
        drop(replaced);
        drop(retired);
    }

    /// Reset any front cache in the same critical section as its backing
    /// windows. Releasing owner strings can be much slower than detaching them.
    pub(super) fn detach(table: &Mutex<Self>, reset_front: impl FnOnce()) -> Self {
        let mut memo = table.lock();
        let retired = std::mem::take(&mut *memo);
        reset_front();
        retired
    }

    pub(super) fn len(&self) -> usize {
        self.recent.len() + self.prior.len()
    }

    pub(super) fn usage(table: &Mutex<Self>) -> Option<(usize, usize)> {
        let memo = table.try_lock()?;
        Some((memo.len(), memo.recent.capacity() + memo.prior.capacity()))
    }
}

#[cfg(test)]
#[path = "query_memo_tests.rs"]
mod tests;
