//! Dedicated Tier-0 baseline JIT code pool with per-slab live-function tracking
//! and quiescent-point slab reclamation when functions upgrade to optimizing tiers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::code_slab::{sync_code_range, DualSlab, JitWriteGuard};

/// Compact Tier-0 slab granularity (16 KiB, rounded up to host page size).
/// Smaller slabs allow upgraded hot functions' Tier-0 code pages to reach zero
/// live references and be unmapped back to the OS much sooner than 64 KiB slabs.
const TIER0_SLAB_BYTES: usize = 16 * 1024;
const TIER0_CODE_ALIGN: usize = 16;

/// Opaque ownership token held by a [`crate::runtime::frame::FnCodeSlot`] while
/// its active machine code resides in [`Tier0CodePool`].
#[derive(Debug)]
pub(crate) struct Tier0CodeHandle {
    slab_id: u32,
}

impl Tier0CodeHandle {
    #[inline]
    pub(crate) fn slab_id(&self) -> u32 {
        self.slab_id
    }

    #[inline]
    pub(crate) fn from_slab_id(slab_id: u32) -> Self {
        Self { slab_id }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tier0PoolStats {
    pub(crate) live_slabs: usize,
    pub(crate) retired_slabs: usize,
    pub(crate) reclaimed_slabs: usize,
    pub(crate) reclaimed_bytes: usize,
}

struct SlabEntry {
    slab: DualSlab,
    live_fns: usize,
    sealed: bool,
}

struct PoolState {
    next_id: u32,
    active_id: Option<u32>,
    slabs: HashMap<u32, SlabEntry>,
    retired: Vec<DualSlab>,
    reclaimed_slabs: usize,
    reclaimed_bytes: usize,
    unavailable: bool,
}

/// Thread-safe Tier-0 baseline JIT code allocator with safe slab reclamation.
///
/// Safety invariant: Tier-0 functions are never published into direct-call ICs
/// and are entered exclusively through [`Tier0ExecGuard`], which increments
/// `active_execs` before loading/invoking the Tier-0 pointer and decrements it
/// on every exit path. When a Tier-0 slab's `live_fns` drops to zero (after all
/// functions in that slab upgrade to Tier 2), it moves to `retired`; the retired
/// slabs are unmapped (`Drop` -> `munmap` / `UnmapViewOfFile`) as soon as
/// `active_execs == 0`.
pub(crate) struct Tier0CodePool {
    state: Mutex<PoolState>,
    active_execs: AtomicUsize,
}

impl Tier0CodePool {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(PoolState {
                next_id: 1,
                active_id: None,
                slabs: HashMap::new(),
                retired: Vec::new(),
                reclaimed_slabs: 0,
                reclaimed_bytes: 0,
                unavailable: false,
            }),
            active_execs: AtomicUsize::new(0),
        }
    }

    #[inline(always)]
    pub(crate) fn enter_exec(&self) -> Tier0ExecGuard<'_> {
        self.enter_exec_raw();
        Tier0ExecGuard { pool: self }
    }

    #[inline(always)]
    pub(crate) fn enter_exec_raw(&self) {
        self.active_execs.fetch_add(1, Ordering::Acquire);
    }

    #[inline(always)]
    pub(crate) fn exit_exec_raw(&self) {
        if self.active_execs.fetch_sub(1, Ordering::Release) == 1 {
            self.try_reclaim_retired();
        }
    }

    /// Emit raw machine code bytes into a Tier-0 dual-mapped slab, returning
    /// `(rx_entry_ptr, handle)`.
    pub(crate) fn emit_raw(&self, bytes: &[u8]) -> Option<(*const u8, Tier0CodeHandle)> {
        if bytes.is_empty() {
            return None;
        }
        let mut guard = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.unavailable {
            return None;
        }
        let (slab_id, rw, rx) = if let Some(active_id) = guard.active_id {
            if let Some(entry) = guard.slabs.get_mut(&active_id) {
                if let Some((rw, rx)) = entry.slab.try_reserve(bytes.len(), TIER0_CODE_ALIGN) {
                    entry.live_fns += 1;
                    (active_id, rw, rx)
                } else {
                    // Seal the full slab; if it somehow already has 0 live fns, retire it.
                    entry.sealed = true;
                    let empty = entry.live_fns == 0;
                    if empty {
                        if let Some(dead) = guard.slabs.remove(&active_id) {
                            guard.retired.push(dead.slab);
                        }
                    }
                    guard.active_id = None;
                    Self::alloc_new_slab(&mut guard, bytes.len())?
                }
            } else {
                guard.active_id = None;
                Self::alloc_new_slab(&mut guard, bytes.len())?
            }
        } else {
            Self::alloc_new_slab(&mut guard, bytes.len())?
        };

        {
            let _write_guard = JitWriteGuard::enter();
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), rw, bytes.len());
            }
        }
        if !sync_code_range(rw, rx, bytes.len()) {
            // Undo live_fns count on icache failure.
            if let Some(entry) = guard.slabs.get_mut(&slab_id) {
                entry.live_fns = entry.live_fns.saturating_sub(1);
            }
            return None;
        }
        Some((rx.cast_const(), Tier0CodeHandle { slab_id }))
    }

    fn alloc_new_slab(state: &mut PoolState, size: usize) -> Option<(u32, *mut u8, *mut u8)> {
        let mut slab = match DualSlab::alloc_with_default(size + TIER0_CODE_ALIGN, TIER0_SLAB_BYTES, false) {
            Some(s) => s,
            None => {
                state.unavailable = true;
                return None;
            }
        };
        let (rw, rx) = slab.try_reserve(size, TIER0_CODE_ALIGN)?;
        let id = state.next_id;
        state.next_id = state.next_id.wrapping_add(1).max(1);
        state.slabs.insert(
            id,
            SlabEntry {
                slab,
                live_fns: 1,
                sealed: false,
            },
        );
        state.active_id = Some(id);
        Some((id, rw, rx))
    }

    /// Release one Tier-0 function's code handle after its [`FnCodeSlot`] has
    /// atomically switched to Tier 2. Retires the slab once `live_fns == 0` and
    /// immediately unmaps retired slabs if no Tier-0 frames are currently active.
    pub(crate) fn release(&self, handle: Tier0CodeHandle) {
        let mut to_drop: Vec<DualSlab> = Vec::new();
        {
            let mut guard = match self.state.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            let should_retire = if let Some(entry) = guard.slabs.get_mut(&handle.slab_id) {
                entry.live_fns = entry.live_fns.saturating_sub(1);
                entry.live_fns == 0
            } else {
                false
            };
            if should_retire {
                if guard.active_id == Some(handle.slab_id) {
                    guard.active_id = None;
                }
                if let Some(dead) = guard.slabs.remove(&handle.slab_id) {
                    guard.retired.push(dead.slab);
                }
            }
            if !guard.retired.is_empty() && self.active_execs.load(Ordering::Acquire) == 0 {
                let n = guard.retired.len();
                let bytes: usize = guard.retired.iter().map(DualSlab::len).sum();
                guard.reclaimed_slabs += n;
                guard.reclaimed_bytes += bytes;
                core::mem::swap(&mut to_drop, &mut guard.retired);
            }
        }
        // Unmap outside the pool lock.
        drop(to_drop);
    }

    /// Reclaim any retired Tier-0 slabs if no Tier-0 executions are in flight.
    #[cold]
    #[inline(never)]
    pub(crate) fn try_reclaim_retired(&self) {
        let mut to_drop: Vec<DualSlab> = Vec::new();
        {
            let mut guard = match self.state.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if !guard.retired.is_empty() && self.active_execs.load(Ordering::Acquire) == 0 {
                let n = guard.retired.len();
                let bytes: usize = guard.retired.iter().map(DualSlab::len).sum();
                guard.reclaimed_slabs += n;
                guard.reclaimed_bytes += bytes;
                core::mem::swap(&mut to_drop, &mut guard.retired);
            }
        }
        drop(to_drop);
    }

    #[allow(dead_code)]
    pub(crate) fn stats(&self) -> Tier0PoolStats {
        let guard = match self.state.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        Tier0PoolStats {
            live_slabs: guard.slabs.len(),
            retired_slabs: guard.retired.len(),
            reclaimed_slabs: guard.reclaimed_slabs,
            reclaimed_bytes: guard.reclaimed_bytes,
        }
    }
}

pub(crate) struct Tier0ExecGuard<'a> {
    pool: &'a Tier0CodePool,
}

impl Drop for Tier0ExecGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        if self.pool.active_execs.fetch_sub(1, Ordering::Release) == 1 {
            self.pool.try_reclaim_retired();
        }
    }
}
