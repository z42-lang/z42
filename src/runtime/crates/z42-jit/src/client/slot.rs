//! Lazy compilation policy. Function metadata and the code lease stay with the VM.
use std::sync::{OnceLock, atomic::{AtomicU32, Ordering}};

/// A single publication decides either native entry or permanent rejection.
/// Readers cannot observe a rejected slot and a published entry simultaneously.
pub struct JitSlot<T> {
    decision: OnceLock<Option<T>>,
    calls: AtomicU32,
}

impl<T> Default for JitSlot<T> {
    fn default() -> Self {
        Self { decision: OnceLock::new(), calls: AtomicU32::new(0) }
    }
}

impl<T> JitSlot<T> {
    /// Prepare without the compiler lock: binding tokens may load a package.
    /// A missing guard is a transient deferral. An unsupported body or a failed
    /// translation is a final decision. Publish before releasing the guard.
    pub fn resolve<P, G>(
        &self, threshold: u32,
        prepare: impl FnOnce() -> Option<P>,
        acquire: impl FnOnce() -> Option<G>,
        compile: impl FnOnce(&mut G, P) -> Option<T>,
        published: impl FnOnce(std::time::Instant),
    ) -> Option<&T> {
        if !self.should_compile(threshold) { return self.entry(); }
        let Some(input) = prepare() else { return self.publish(None) };
        let Some(mut guard) = acquire() else { return self.entry() };
        if !self.decided() {
            let start = std::time::Instant::now();
            let entry = compile(&mut guard, input);
            let success = entry.is_some();
            self.publish(entry);
            if success { published(start); }
        }
        self.entry()
    }

    #[inline]
    pub fn entry(&self) -> Option<&T> {
        self.decision.get()?.as_ref()
    }

    /// Count a cold call. Zero requests immediate compilation without counting.
    /// The caller rechecks the decision under its compiler lock before compiling.
    #[inline]
    pub fn should_compile(&self, threshold: u32) -> bool {
        !self.decided() && (threshold == 0 || self.calls.fetch_add(1, Ordering::Relaxed) >= threshold - 1)
    }

    #[inline]
    pub fn decided(&self) -> bool {
        self.decision.get().is_some()
    }

    /// Publish only final decisions. Transient deferrals must leave the slot open.
    pub fn publish(&self, entry: Option<T>) -> Option<&T> {
        self.decision.get_or_init(|| entry).as_ref()
    }

    pub fn calls(&self) -> u32 {
        self.calls.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolution_rechecks_after_lock_and_defers_without_rejecting() {
        let slot = JitSlot::<usize>::default();
        assert_eq!(slot.resolve(1, || Some(()), || None::<()>, |_, _| panic!(), |_| panic!()), None);
        assert!(!slot.decided());
        let hit = slot.resolve(1, || Some(()), || {
            // An earlier lock holder publishes while this thread is waiting.
            slot.publish(Some(42));
            Some(())
        }, |_, _| panic!("compiled a published slot"), |_| panic!());
        assert_eq!(hit, Some(&42));
        assert_eq!(slot.calls(), 2);
    }

    #[test]
    fn compiler_guard_covers_publication_but_not_preparation() {
        let slot = JitSlot::default();
        let compiler = std::sync::Mutex::new(0);
        let result = slot.resolve(0,
            || { assert!(compiler.try_lock().is_ok()); Some(7) },
            || compiler.lock().ok(),
            |guard, input| { **guard += input; Some(**guard) },
            |_| {
                assert!(compiler.try_lock().is_err());
                assert_eq!(slot.entry(), Some(&7));
            });
        assert_eq!(result, Some(&7));
        assert!(compiler.try_lock().is_ok());
    }


    #[test]
    fn deferral_does_not_reject_or_double_count_a_hot_entry() {
        let slot = JitSlot::default();
        assert!(!slot.should_compile(2));
        assert!(slot.should_compile(2));
        assert!(slot.should_compile(2));
        assert_eq!(slot.publish(Some(7)), Some(&7));
        assert_eq!(slot.publish(None), Some(&7));
        assert!(!slot.should_compile(2));
        assert_eq!(slot.calls(), 3);
    }

    #[test]
    fn immediate_rejection_is_final_across_threads() {
        let slot = JitSlot::default();
        assert!(slot.should_compile(0));
        assert_eq!(slot.publish(None), None);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert!(!slot.should_compile(1));
                assert_eq!(slot.publish(Some(7)), None);
            });
        });
        assert_eq!(slot.calls(), 0);
        assert!(slot.decided());
        assert!(slot.entry().is_none());
    }
}

use std::sync::{Mutex, MutexGuard, TryLockError};
use super::osr::OsrCache;

/// VM-supplied sparse storage. A lookup must never allocate a segment.
pub trait Slots<E> {
    fn lookup(&self, id: usize) -> Option<&JitSlot<E>>;
    fn reserve(&self, id: usize) -> Option<&JitSlot<E>>;
}

/// Ordinary and OSR entries share the same compiler lease. Drop both caches
/// before the compiler releases executable memory.
pub struct Compilation<E, S, C> {
    slots: S,
    osr: OsrCache<E>,
    compiler: Mutex<C>,
}

impl<E: Clone, S: Slots<E>, C> Compilation<E, S, C> {
    pub fn new(slots: S, compiler: C) -> Self {
        Self { slots, osr: OsrCache::default(), compiler: Mutex::new(compiler) }
    }

    #[inline]
    pub fn peek(&self, id: usize) -> Option<&E> {
        self.slots.lookup(id)?.entry()
    }

    #[inline]
    pub fn resolve<'a>(&'a self, id: usize, cold: impl FnOnce() -> Option<&'a E>) -> Option<&'a E> {
        self.peek(id).or_else(cold)
    }

    pub fn slot(&self, id: usize) -> Option<&JitSlot<E>> { self.slots.reserve(id) }
    pub fn probe(&self, id: usize) -> Option<&JitSlot<E>> { self.slots.lookup(id) }

    pub fn lock(&self) -> MutexGuard<'_, C> {
        self.compiler.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn try_lock(&self) -> Option<MutexGuard<'_, C>> {
        match self.compiler.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    pub fn osr<F>(&self, key: (usize, usize), prepare: impl FnOnce() -> Option<(F, bool)>,
        compile: impl FnOnce(&mut C, F) -> Option<E>, hit: impl Fn()) -> Option<E> {
        self.osr.resolve(key, &self.compiler, prepare, compile, hit)
    }
}
