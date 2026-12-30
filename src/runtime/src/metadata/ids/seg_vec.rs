//! Append-only and sparse lock-free-read tables indexed by `u32` runtime ids.
//!
//! - [`SegVec<T>`] — dense append-only vector (`0..len`). Appends are serialized by a writer
//!   mutex; `get(i)` never blocks and never takes a lock.
//! - [`SparseSegTable<T>`] — sparse id-indexed side table (`T: Default`). Fixed 512-entry leaf
//!   pages are allocated on first touch (CAS); untouched ranges cost nothing regardless of how
//!   high process-global `TypeId`s grow across multiple VMs.
//!
//! # Segment layout (`SegVec`)
//!
//! Segment `k` holds `FIRST_SEG << k` entries (1024, 2048, 4096, …), so
//! segment `k` covers indices `[FIRST_SEG·(2^k − 1), FIRST_SEG·(2^(k+1) − 1))`.
//! The directory is a fixed `[AtomicPtr<T>; NSEG]`; **segments never move and are
//! never freed before the table is dropped**, so a `&T` handed out by `get`
//! stays valid for the table's lifetime — no reallocation, no epoch, no lock.
//! `NSEG = 21` gives `FIRST_SEG · (2^21 − 1)` entries — just under
//! `tokens::IMPORT_BASE`, so every index a table hands out is a valid
//! intra-module token value.
//!
//! # Memory ordering (`SegVec`)
//!
//! The writer, holding the mutex: allocates the segment if needed (stores the
//! directory pointer `Relaxed`), writes the element, then publishes
//! `len = i + 1` with **Release**. A reader loads `len` with **Acquire** and only
//! touches indices below it — so the element write *and* the directory pointer
//! store both happen-before the read, and the directory load can be `Relaxed`.
//!
//! # Page layout & memory ordering (`SparseSegTable`)
//!
//! Low indices (`< 512`) resolve directly through `seg0`; higher sparse indices up to
//! [`SEG_CAPACITY`] resolve through a lazily allocated 2-level radix directory (`2048 × 2048`)
//! pointing to 512-entry leaf pages. Every directory node and leaf page is fully initialized
//! before installation via **AcqRel** CAS, never moves until `Drop`, and is read with **Acquire**.

use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

/// Entries in segment 0; every later segment doubles.
pub const FIRST_SEG: usize = 1024;
const FIRST_SEG_BITS: u32 = FIRST_SEG.trailing_zeros();
/// Directory size. See the module doc for the resulting capacity.
const NSEG: usize = 21;
/// Total addressable entries: `FIRST_SEG · (2^NSEG − 1)`.
pub const SEG_CAPACITY: usize = FIRST_SEG * ((1usize << NSEG) - 1);

/// `(segment, offset)` for index `i`, or `None` past [`SEG_CAPACITY`].
#[inline]
fn locate(i: usize) -> Option<(usize, usize)> {
    if i >= SEG_CAPACITY {
        return None;
    }
    let j = i + FIRST_SEG;
    let k = (usize::BITS - 1 - j.leading_zeros() - FIRST_SEG_BITS) as usize;
    Some((k, j - (FIRST_SEG << k)))
}

#[inline]
fn seg_len(k: usize) -> usize {
    FIRST_SEG << k
}

fn empty_dir<T>() -> [AtomicPtr<T>; NSEG] {
    std::array::from_fn(|_| AtomicPtr::new(ptr::null_mut()))
}

// ── SegVec ───────────────────────────────────────────────────────────────────

/// Append-only vector with lock-free reads. See the module doc.
pub(crate) struct SegVec<T> {
    segs:  [AtomicPtr<T>; NSEG],
    len:   AtomicUsize,
    write: parking_lot::Mutex<()>,
    _own:  PhantomData<T>,
}

// SAFETY: elements are written once (under `write`) and afterwards only shared
// by `&T`; they may be dropped on whichever thread drops the table. So sharing
// the table needs `T: Send + Sync`, sending it needs `T: Send`.
unsafe impl<T: Send> Send for SegVec<T> {}
unsafe impl<T: Send + Sync> Sync for SegVec<T> {}

impl<T> Default for SegVec<T> {
    fn default() -> Self { Self::new() }
}

impl<T> SegVec<T> {
    pub fn new() -> Self {
        Self { segs: empty_dir(), len: AtomicUsize::new(0), write: parking_lot::Mutex::new(()), _own: PhantomData }
    }

    /// Published length (Acquire). Every index below it is readable.
    #[inline]
    pub fn len(&self) -> usize {
        self.len.load(Ordering::Acquire)
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Lock-free read. `None` for an index not yet published.
    #[inline]
    pub fn get(&self, i: usize) -> Option<&T> {
        if i >= self.len.load(Ordering::Acquire) {
            return None;
        }
        // `i < len < SEG_CAPACITY`, so `locate` succeeds; the segment pointer was
        // stored before the Release that published `len` (see module doc).
        let (k, off) = locate(i)?;
        let seg = self.segs[k].load(Ordering::Relaxed);
        // SAFETY: index `i` was initialized before `len` was published past it,
        // and segments never move or free while `self` lives.
        Some(unsafe { &*seg.add(off) })
    }

    /// Append `make(index)` and return its index; `None` when full.
    ///
    /// `make` runs under the writer lock with the index it will occupy, so the
    /// element can carry its own id. It must not append to this same table.
    pub fn push_with(&self, make: impl FnOnce(usize) -> T) -> Option<usize> {
        let _g = self.write.lock();
        let i = self.len.load(Ordering::Relaxed);
        self.write_slot(i, make(i))?;
        self.len.store(i + 1, Ordering::Release);
        Some(i)
    }

    /// Append `n` elements under one lock acquisition; returns the first index.
    /// Elements are published together (one Release store). `None` (and nothing
    /// published) when `n` would not fit.
    pub fn extend_with(&self, n: usize, mut make: impl FnMut(usize) -> T) -> Option<usize> {
        let _g = self.write.lock();
        let first = self.len.load(Ordering::Relaxed);
        if first.checked_add(n)? > SEG_CAPACITY {
            return None;
        }
        for i in first..first + n {
            // Fits by the check above. On a panic in `make` the written-but-unpublished
            // prefix leaks (never dropped) — safe, merely not reclaimed.
            self.write_slot(i, make(i))?;
        }
        self.len.store(first + n, Ordering::Release);
        Some(first)
    }

    /// Write `v` at unpublished index `i` (caller holds `write`).
    fn write_slot(&self, i: usize, v: T) -> Option<()> {
        let (k, off) = locate(i)?;
        let mut seg = self.segs[k].load(Ordering::Relaxed);
        if seg.is_null() {
            seg = alloc_uninit::<T>(seg_len(k));
            self.segs[k].store(seg, Ordering::Relaxed);
        }
        // SAFETY: `off < seg_len(k)`; the slot is unpublished and we hold the
        // writer lock, so nobody else reads or writes it.
        unsafe { seg.add(off).write(v) };
        Some(())
    }
}

impl<T> Drop for SegVec<T> {
    fn drop(&mut self) {
        let len = *self.len.get_mut();
        for (k, slot) in self.segs.iter_mut().enumerate() {
            let seg = *slot.get_mut();
            if seg.is_null() {
                continue;
            }
            let start = FIRST_SEG * ((1usize << k) - 1);
            let live = len.saturating_sub(start).min(seg_len(k));
            // SAFETY: exactly `live` leading entries of this segment were written.
            unsafe {
                ptr::drop_in_place(ptr::slice_from_raw_parts_mut(seg, live));
                free_uninit(seg, seg_len(k));
            }
        }
    }
}

// ── SparseSegTable ───────────────────────────────────────────────────────────

/// Fixed leaf page size for [`SparseSegTable`]: 512 entries per touched range (4 KiB for 8-byte
/// slots) regardless of how high process-global `TypeId` has grown across VMs.
const SPARSE_LEAF_BITS: usize = 9;
const SPARSE_LEAF_LEN: usize = 1 << SPARSE_LEAF_BITS;
const SPARSE_LEAF_MASK: usize = SPARSE_LEAF_LEN - 1;
const SPARSE_MID_BITS: usize = 11;
const SPARSE_MID_LEN: usize = 1 << SPARSE_MID_BITS;
const SPARSE_MID_MASK: usize = SPARSE_MID_LEN - 1;
const SPARSE_TOP_LEN: usize = 1 << 11; // 2048 * 2048 * 512 = 2^31 >= SEG_CAPACITY

/// Id-indexed side table whose fixed-size leaf pages are allocated on first touch.
///
/// Low indices (`< 512`) resolve in a single `Acquire` load through `seg0`; higher sparse
/// indices (such as process-global `TypeId`s in long-lived multi-VM hosts) traverse a lazily
/// allocated 2-level radix directory (`top -> mid -> 512-slot leaf`) so a new VM touching high
/// IDs allocates kilobytes rather than multi-megabyte or gigabyte exponential segments.
pub struct SparseSegTable<T> {
    seg0: AtomicPtr<T>,
    top: AtomicPtr<AtomicPtr<AtomicPtr<T>>>,
    _own: PhantomData<T>,
}

// SAFETY: same reasoning as `SegVec` — entries are shared by `&T` and dropped
// on the dropping thread.
unsafe impl<T: Send> Send for SparseSegTable<T> {}
unsafe impl<T: Send + Sync> Sync for SparseSegTable<T> {}

impl<T: Default> Default for SparseSegTable<T> {
    fn default() -> Self { Self::new() }
}

impl<T: Default> SparseSegTable<T> {
    pub fn new() -> Self {
        Self {
            seg0: AtomicPtr::new(ptr::null_mut()),
            top: AtomicPtr::new(ptr::null_mut()),
            _own: PhantomData,
        }
    }

    /// Lock-free read; `None` when the covering leaf page was never touched (or
    /// `i` is past [`SEG_CAPACITY`]). An untouched entry is semantically `T::default()`.
    #[inline]
    pub fn get(&self, i: usize) -> Option<&T> {
        if i < SPARSE_LEAF_LEN {
            let leaf = self.seg0.load(Ordering::Acquire);
            if leaf.is_null() {
                return None;
            }
            // SAFETY: installed leaf has `SPARSE_LEAF_LEN` initialized entries living until `Drop`.
            return Some(unsafe { &*leaf.add(i) });
        }
        if i >= SEG_CAPACITY {
            return None;
        }
        let top = self.top.load(Ordering::Acquire);
        if top.is_null() {
            return None;
        }
        let top_idx = i >> (SPARSE_LEAF_BITS + SPARSE_MID_BITS);
        // SAFETY: `i < SEG_CAPACITY < 2^31`, so `top_idx < SPARSE_TOP_LEN`.
        let mid = unsafe { (*top.add(top_idx)).load(Ordering::Acquire) };
        if mid.is_null() {
            return None;
        }
        let mid_idx = (i >> SPARSE_LEAF_BITS) & SPARSE_MID_MASK;
        // SAFETY: `mid_idx < SPARSE_MID_LEN`.
        let leaf = unsafe { (*mid.add(mid_idx)).load(Ordering::Acquire) };
        if leaf.is_null() {
            return None;
        }
        // SAFETY: installed leaf has `SPARSE_LEAF_LEN` initialized entries living until `Drop`.
        Some(unsafe { &*leaf.add(i & SPARSE_LEAF_MASK) })
    }

    /// The entry at `i`, allocating its 512-entry leaf page (filled with `T::default()`) on
    /// first touch. `None` only past [`SEG_CAPACITY`].
    pub fn get_or_init(&self, i: usize) -> Option<&T> {
        if i < SPARSE_LEAF_LEN {
            let mut leaf = self.seg0.load(Ordering::Acquire);
            if leaf.is_null() {
                leaf = Self::install_leaf(&self.seg0);
            }
            // SAFETY: installed leaf has `SPARSE_LEAF_LEN` initialized entries living until `Drop`.
            return Some(unsafe { &*leaf.add(i) });
        }
        if i >= SEG_CAPACITY {
            return None;
        }
        let mut top = self.top.load(Ordering::Acquire);
        if top.is_null() {
            top = install_dir(&self.top, SPARSE_TOP_LEN);
        }
        let top_idx = i >> (SPARSE_LEAF_BITS + SPARSE_MID_BITS);
        // SAFETY: `top_idx < SPARSE_TOP_LEN`.
        let mid_slot = unsafe { &*top.add(top_idx) };
        let mut mid = mid_slot.load(Ordering::Acquire);
        if mid.is_null() {
            mid = install_dir(mid_slot, SPARSE_MID_LEN);
        }
        let mid_idx = (i >> SPARSE_LEAF_BITS) & SPARSE_MID_MASK;
        // SAFETY: `mid_idx < SPARSE_MID_LEN`.
        let leaf_slot = unsafe { &*mid.add(mid_idx) };
        let mut leaf = leaf_slot.load(Ordering::Acquire);
        if leaf.is_null() {
            leaf = Self::install_leaf(leaf_slot);
        }
        // SAFETY: installed leaf has `SPARSE_LEAF_LEN` initialized entries living until `Drop`.
        Some(unsafe { &*leaf.add(i & SPARSE_LEAF_MASK) })
    }

    #[cold]
    fn install_leaf(slot: &AtomicPtr<T>) -> *mut T {
        let fresh = alloc_uninit::<T>(SPARSE_LEAF_LEN);
        for off in 0..SPARSE_LEAF_LEN {
            // SAFETY: `off < SPARSE_LEAF_LEN`; `fresh` is private to this thread.
            unsafe { fresh.add(off).write(T::default()) };
        }
        match slot.compare_exchange(ptr::null_mut(), fresh, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => fresh,
            Err(winner) => {
                // SAFETY: lost the race — `fresh` was never shared; all entries are initialized.
                unsafe {
                    ptr::drop_in_place(ptr::slice_from_raw_parts_mut(fresh, SPARSE_LEAF_LEN));
                    free_uninit(fresh, SPARSE_LEAF_LEN);
                }
                winner
            }
        }
    }
}

#[cold]
fn install_dir<P>(slot: &AtomicPtr<AtomicPtr<P>>, len: usize) -> *mut AtomicPtr<P> {
    let mut vec: Vec<AtomicPtr<P>> = Vec::with_capacity(len);
    vec.resize_with(len, || AtomicPtr::new(ptr::null_mut()));
    let fresh = Box::into_raw(vec.into_boxed_slice()) as *mut AtomicPtr<P>;
    match slot.compare_exchange(ptr::null_mut(), fresh, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => fresh,
        Err(winner) => {
            // SAFETY: `fresh` was allocated from a `Box<[AtomicPtr<P>]>` of length `len` and never shared.
            unsafe { drop(Box::from_raw(ptr::slice_from_raw_parts_mut(fresh, len))) };
            winner
        }
    }
}

impl<T> Drop for SparseSegTable<T> {
    fn drop(&mut self) {
        let seg0 = *self.seg0.get_mut();
        if !seg0.is_null() {
            // SAFETY: an installed leaf has all `SPARSE_LEAF_LEN` entries initialized.
            unsafe {
                ptr::drop_in_place(ptr::slice_from_raw_parts_mut(seg0, SPARSE_LEAF_LEN));
                free_uninit(seg0, SPARSE_LEAF_LEN);
            }
        }
        let top = *self.top.get_mut();
        if !top.is_null() {
            for t_idx in 0..SPARSE_TOP_LEN {
                // SAFETY: `top` has length `SPARSE_TOP_LEN` and we have `&mut self`.
                let mid = unsafe { *(*top.add(t_idx)).get_mut() };
                if mid.is_null() {
                    continue;
                }
                for m_idx in 0..SPARSE_MID_LEN {
                    // SAFETY: `mid` has length `SPARSE_MID_LEN` and we have `&mut self`.
                    let leaf = unsafe { *(*mid.add(m_idx)).get_mut() };
                    if leaf.is_null() {
                        continue;
                    }
                    // SAFETY: an installed leaf has all `SPARSE_LEAF_LEN` entries initialized.
                    unsafe {
                        ptr::drop_in_place(ptr::slice_from_raw_parts_mut(leaf, SPARSE_LEAF_LEN));
                        free_uninit(leaf, SPARSE_LEAF_LEN);
                    }
                }
                // SAFETY: `mid` was allocated via `install_dir(_, SPARSE_MID_LEN)`.
                unsafe { drop(Box::from_raw(ptr::slice_from_raw_parts_mut(mid, SPARSE_MID_LEN))) };
            }
            // SAFETY: `top` was allocated via `install_dir(_, SPARSE_TOP_LEN)`.
            unsafe { drop(Box::from_raw(ptr::slice_from_raw_parts_mut(top, SPARSE_TOP_LEN))) };
        }
    }
}

// ── raw segment allocation ───────────────────────────────────────────────────

fn alloc_uninit<T>(n: usize) -> *mut T {
    let boxed: Box<[MaybeUninit<T>]> = Box::new_uninit_slice(n);
    Box::into_raw(boxed) as *mut MaybeUninit<T> as *mut T
}

/// Free a segment from [`alloc_uninit`] **without** dropping its entries.
///
/// # Safety
/// `seg` came from `alloc_uninit::<T>(n)` with this same `n`, and is not used again.
unsafe fn free_uninit<T>(seg: *mut T, n: usize) {
    drop(Box::from_raw(ptr::slice_from_raw_parts_mut(seg as *mut MaybeUninit<T>, n)));
}

#[cfg(test)]
#[path = "seg_vec_tests.rs"]
mod seg_vec_tests;
