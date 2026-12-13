//! `RegPool` — a context's free-list of register-file `Vec`s, shared by the
//! interpreter (`interp::frame::Frame`) and the JIT (`JitFrame`).
//!
//! # Invariant
//!
//! Every pooled file has length zero. Call arguments and the Null-filled
//! tail must be fully initialized before publishing the frame as a GC root.
//! Storage beyond the length is never read. Only popped files can be recycled.
//!
//! # Who may touch it
//!
//! The thread running z42 code through this `VmContext`, like the frame stack
//! (`frame_stack.rs`): no lock, no thread-local. Engine entries on one context
//! never overlap across threads (a VM thread has its own context; a host drives
//! a context from one thread at a time).

use std::cell::UnsafeCell;

use crate::object::Value;
use super::args::CallArgs;

/// Max `Vec`s retained per class. Caps idle memory after a deep-then-shallow recursion;
/// excess `Vec`s are freed.
const CAP: usize = 512;
const MAX_IDLE: usize = 2 * 1024 * 1024 / std::mem::size_of::<Value>();
const MAX_FILE: usize = MAX_IDLE / 8;
const SMALL: usize = 64;
const LARGE_BUDGET: usize = MAX_IDLE - CAP * SMALL;

#[derive(Default)]
struct Idle {
    // Small files need only a count check to bound their total capacity.
    small: Vec<Vec<Value>>,
    files: Vec<Vec<Value>>,
    // Capacity in Value slots, including unused spare capacity.
    slots: usize,
}

/// See the module docs.
#[derive(Default)]
pub(in crate::exec) struct RegPool {
    free: UnsafeCell<Idle>,
}

// SAFETY: only the thread currently running z42 code on the owning context
// touches `free` (module docs); there is no cross-thread reader.
unsafe impl Sync for RegPool {}

impl RegPool {
    /// Owner only. A register file of `need` `Null` slots.
    #[inline]
    pub(crate) fn take(&self, need: usize) -> Vec<Value> {
        let mut regs = self.checkout(need);
        regs.resize(need, Value::Null);
        regs
    }

    #[inline(always)]
    fn checkout(&self, need: usize) -> Vec<Value> {
        // SAFETY: owner-thread access; the borrow ends here.
        let free = unsafe { &mut *self.free.get() };
        let mut regs = if need <= SMALL {
            free.small.pop().unwrap_or_default()
        } else if need <= MAX_FILE {
            free.take_large()
        } else {
            // An unpoolable request must not drain the wide-file cache.
            return Vec::new();
        };
        debug_assert!(regs.is_empty(), "pooled register file not cleared");
        if need > regs.capacity() {
            Self::grow(&mut regs, need);
        }
        regs
    }

    // Vec's usual doubling can move a small file into the wide pool or
    // make a reusable wide file too large to retain. Cap only that last
    // growth step so incremental increases still grow geometrically.
    #[cold]
    fn grow(regs: &mut Vec<Value>, need: usize) {
        let limit = if need <= SMALL { SMALL } else { MAX_FILE };
        if regs.capacity() > limit / 2 {
            regs.reserve_exact(limit);
        } else {
            regs.reserve(need);
        }
    }

    /// Both backends supply their final register count. The interpreter
    /// includes every argument, while the JIT may truncate at its OSR width.
    #[inline(always)]
    pub(crate) fn prepare(&self, need: usize, args: CallArgs<'_>) -> anyhow::Result<Vec<Value>> {
        let mut file = self.checkout(need);
        match args {
            CallArgs::Values(values) => {
                file.reserve(need);
                file.extend_from_slice(&values[..need.min(values.len())]);
                file.resize(need, Value::Null);
            }
            CallArgs::Registers { regs, indices } | CallArgs::Receiver { regs, indices, .. } => {
                file.resize(need, Value::Null);
                let mut destinations = file.iter_mut();
                if let CallArgs::Receiver { receiver, .. } = args {
                    if let Some(first) = destinations.next() { *first = receiver; }
                }
                for (dst, &r) in destinations.zip(indices) {
                    let Some(&value) = regs.get(r as usize) else {
                        anyhow::bail!("undefined register %{r}");
                    };
                    *dst = value;
                }
            }
        };
        Ok(file)
    }

    /// Owner only. Return a register file once no frame points at it any more.
    #[inline(always)]
    pub(crate) fn give(&self, regs: Vec<Value>) {
        self.give_with_large_budget(regs, LARGE_BUDGET);
    }

    // The owner uses one fixed budget for the entire lifetime of the pool.
    #[inline(always)]
    fn give_with_large_budget(&self, mut regs: Vec<Value>, large_budget: usize) {
        regs.clear();
        // SAFETY: owner-thread access; the borrow ends here.
        let free = unsafe { &mut *self.free.get() };
        if (1..=SMALL).contains(&regs.capacity()) {
            if free.small.len() < CAP {
                free.small.push(regs);
            }
        } else if regs.capacity() > SMALL {
            free.give_large(regs, large_budget);
        }
    }
}

impl Idle {
    // Keep capacity accounting off the small-frame call path.
    #[inline]
    fn take_large(&mut self) -> Vec<Value> {
        let regs = self.files.pop().unwrap_or_default();
        self.slots -= regs.capacity();
        regs
    }

    #[inline]
    fn give_large(&mut self, regs: Vec<Value>, large_budget: usize) {
        if regs.capacity() <= MAX_FILE && self.files.len() < CAP
            && regs.capacity() <= large_budget - self.slots {
            self.slots += regs.capacity();
            self.files.push(regs);
        }
    }
}

#[cfg(all(test, z42_test_facade))]
#[path = "reg_pool_tests.rs"]
mod reg_pool_tests;
