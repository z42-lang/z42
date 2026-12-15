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
