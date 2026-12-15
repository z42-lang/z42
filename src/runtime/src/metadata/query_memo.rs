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
mod tests {
    use super::*;
    use std::sync::{Arc, Weak};

    struct Owner(Weak<Mutex<QueryMemo<usize, Owner>>>, usize);

    impl Drop for Owner {
        fn drop(&mut self) {
            if let Some(table) = self.0.upgrade() {
                assert!(table.try_lock().is_some(), "dropped owner under the query lock");
            }
        }
    }

    #[test]
    fn replacement_rotation_and_reload_release_owners_after_unlocking() {
        let table = Arc::new(Mutex::new(QueryMemo::default()));
        let put = |key, id| QueryMemo::publish(table.lock(), key, Owner(Arc::downgrade(&table), id));
        for key in 0..=WINDOW {
            put(key, key);
        }
        put(0, 42);
        put(WINDOW, 43);
        {
            let memo = table.lock();
            assert_eq!(memo.len(), WINDOW + 1);
            assert_eq!(memo.get(&0).unwrap().1, 42);
            assert_eq!(memo.get(&WINDOW).unwrap().1, 43);
        }
        for key in WINDOW + 1..=2 * WINDOW {
            put(key, key);
        }
        assert!(table.lock().get(&0).is_none(), "late write promoted a prior key");
        let retired = QueryMemo::detach(&table, || assert!(table.try_lock().is_none()));
        assert_eq!(table.lock().len(), 0);
        assert_eq!(retired.len(), WINDOW + 1);
        drop(retired);
        assert_eq!(QueryMemo::usage(&table), Some((0, 0)));
    }
}
