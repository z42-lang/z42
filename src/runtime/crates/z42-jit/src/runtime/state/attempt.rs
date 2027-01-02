//! Per-slot ownership of a tiered compilation attempt.

use std::sync::atomic::{AtomicU8, Ordering};

pub(super) const SLOT_UNTRIED: u8 = 0;
pub(super) const SLOT_REJECTED: u8 = 1;
const SLOT_TIERING: u8 = 2;

/// A tiered miss may defer to the interpreter, but must never wait on another
/// compiler (including a recursive request made during token resolution).
pub(super) struct TieredAttempt<'a>(&'a AtomicU8);

impl<'a> TieredAttempt<'a> {
    pub(super) fn try_claim(state: &'a AtomicU8) -> Option<Self> {
        state
            .compare_exchange(SLOT_UNTRIED, SLOT_TIERING, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Self(state))
    }
}

impl Drop for TieredAttempt<'_> {
    fn drop(&mut self) {
        // A failed preparation or compilation may already have rejected the slot.
        let _ = self.0.compare_exchange(
            SLOT_TIERING, SLOT_UNTRIED, Ordering::Release, Ordering::Relaxed,
        );
    }
}
