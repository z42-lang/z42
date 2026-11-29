//! Process-wide registry of the living `VmCore`s.
//!
//! The crash reporter walks it from a signal handler, so the one access that path takes
//! is a `try_lock` whose visitor runs under the lock: it must not block, allocate or re-enter
//! the registry.
use std::sync::{Arc, Mutex, Weak};

use super::VmCore;

/// Weak entries let Core teardown proceed independently of the registry.
static VM_CORES: Mutex<Vec<Weak<VmCore>>> = Mutex::new(Vec::new());

/// Register a Core and discard expired entries.
pub(crate) fn register(core: &Arc<VmCore>) {
    if let Ok(mut cores) = VM_CORES.lock() {
        cores.retain(|entry| entry.strong_count() > 0);
        cores.push(Arc::downgrade(core));
    }
}

/// Visit the registered entries under the registry lock; `None` when another thread holds
/// it. The visitor must not block, allocate or re-enter the registry.
pub(crate) fn try_with_entries<T>(visit: impl FnOnce(&[Weak<VmCore>]) -> T) -> Option<T> {
    let cores = VM_CORES.try_lock().ok()?;
    Some(visit(&cores))
}

/// Every Core that is still alive, for diagnostic tools outside the signal handler.
pub(crate) fn live_snapshot() -> Vec<Arc<VmCore>> {
    VM_CORES.lock()
        .ok()
        .map(|cores| cores.iter().filter_map(Weak::upgrade).collect())
        .unwrap_or_default()
}

/// Hold the registry from a test, to exercise a walker's contention path.
#[cfg(test)]
pub(crate) fn hold_for_test() -> std::sync::MutexGuard<'static, Vec<Weak<VmCore>>> {
    VM_CORES.lock().unwrap()
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod registry_tests;
