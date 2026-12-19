use crate::exec::builtin_abi::BuiltinError;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::sync::atomic::{AtomicU64, Ordering};

const REGISTRY_SHARDS: usize = 16;

#[inline]
const fn shard_index(id: u64) -> usize {
    ((id.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 60) as usize
}

#[repr(align(64))]
struct RegistryShard<T> {
    map: Mutex<FxHashMap<u64, T>>,
}

impl<T> Default for RegistryShard<T> {
    fn default() -> Self {
        Self {
            map: Mutex::new(FxHashMap::default()),
        }
    }
}

/// Per-VM sharded resource slots: IDs start at 1, are monotonic, and are never reused.
///
/// Cache-line-aligned shards keep concurrent socket, file, process, and thread lookups
/// independent across cores; blocking I/O clones `Arc` handles out under a single shard
/// lock and drops the guard before entering blocking syscalls.
pub(crate) struct ResourceRegistry<T> {
    shards: [RegistryShard<T>; REGISTRY_SHARDS],
    next_id: AtomicU64,
}

impl<T> ResourceRegistry<T> {
    /// Empty registry; the id counter starts at 1 (slot 0 is never handed out,
    /// reserved for invalid handles).
    pub(crate) fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| RegistryShard::default()),
            next_id: AtomicU64::new(1),
        }
    }

    #[inline]
    fn shard(&self, id: u64) -> &RegistryShard<T> {
        &self.shards[shard_index(id)]
    }

    /// Bump the monotonic counter and return a fresh id **without** inserting.
    #[inline]
    pub(crate) fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Insert `v` under an explicit pre-allocated `id`.
    #[inline]
    pub(crate) fn insert(&self, id: u64, v: T) -> Option<T> {
        self.shard(id).map.lock().insert(id, v)
    }

    /// Allocate a fresh id and insert `v` under it in one step. Returns the id.
    #[inline]
    pub(crate) fn insert_new(&self, v: T) -> u64 {
        let id = self.alloc_id();
        self.insert(id, v);
        id
    }

    /// Whether `id` is currently registered.
    #[inline]
    pub(crate) fn contains(&self, id: u64) -> bool {
        self.shard(id).map.lock().contains_key(&id)
    }

    /// Remove and return the slot's value (`None` if the id is unknown).
    #[inline]
    pub(crate) fn take(&self, id: u64) -> Option<T> {
        self.shard(id).map.lock().remove(&id)
    }

    /// Run `f` against an immutable reference to the slot under its shard lock.
    #[inline]
    pub(crate) fn with<R>(&self, id: u64, f: impl FnOnce(&T) -> R) -> Option<R> {
        self.shard(id).map.lock().get(&id).map(f)
    }

    /// Run `f` against a mutable reference to the slot in place; `None` if the
    /// id is unknown. Only the target shard lock is held for the duration of `f`.
    #[inline]
    pub(crate) fn with_mut<R>(&self, id: u64, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        self.shard(id).map.lock().get_mut(&id).map(f)
    }

    /// Validate `id` with `check` while holding its shard lock, removing and returning
    /// the entry only when `check` succeeds.
    pub(crate) fn try_take_with<R, E>(
        &self,
        id: u64,
        on_missing: impl FnOnce() -> E,
        check: impl FnOnce(&T) -> Result<R, E>,
    ) -> Result<(T, R), E> {
        let mut guard = self.shard(id).map.lock();
        let aux = {
            let Some(entry) = guard.get(&id) else {
                return Err(on_missing());
            };
            check(entry)?
        };
        let entry = guard.remove(&id).ok_or_else(on_missing)?;
        Ok((entry, aux))
    }

    /// Total number of live slots across all shards.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn count(&self) -> usize {
        self.shards.iter().map(|s| s.map.lock().len()).sum()
    }
}

impl<T: Clone> ResourceRegistry<T> {
    /// Clone the slot's value out (`None` if unknown) under its shard lock.
    #[cfg_attr(not(feature = "net"), allow(dead_code))]
    #[inline]
    pub(crate) fn get_cloned(&self, id: u64) -> Option<T> {
        self.shard(id).map.lock().get(&id).cloned()
    }
}

impl<T> Default for ResourceRegistry<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Mandatory state is installed by the facade before a VM can execute builtins.
pub(super) fn state<T: std::any::Any + Send + Sync>(
    ctx: &crate::vm::VmContext,
) -> Result<&T, crate::exec::builtin_abi::BuiltinError> {
    ctx.ext::<T>().ok_or_else(|| {
        BuiltinError::Internal(format!(
            "missing core-library VM state `{}`",
            std::any::type_name::<T>()
        ))
    })
}

#[cfg(test)]
#[path = "resource_registry_tests.rs"]
mod resource_registry_tests;
