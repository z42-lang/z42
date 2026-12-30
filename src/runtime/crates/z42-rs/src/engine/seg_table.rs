//! Lock-free sparse segmented tables shared by execution engine components.
//!
//! Reads perform zero locking (bounds check + `Acquire` load) and never touch TLS.
//! Segments are allocated lazily via CAS and remain pinned at a stable address until `Drop`.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicPtr, Ordering};

const SPARSE_SEG_SHIFT: usize = 6;
const SPARSE_SEG_LEN: usize = 1 << SPARSE_SEG_SHIFT; // 64 entries per leaf
const SPARSE_SEG_MASK: usize = SPARSE_SEG_LEN - 1;
const SPARSE_MID_SHIFT: usize = 8;
const SPARSE_MID_LEN: usize = 1 << SPARSE_MID_SHIFT; // 256 leaves per mid dir
const SPARSE_MID_MASK: usize = SPARSE_MID_LEN - 1;
const SPARSE_TOP_LEN: usize = 256; // 256 * 256 * 64 = 4,194,304 entries (2 KiB top dir)
const SPARSE_LIMIT: usize = SPARSE_TOP_LEN * SPARSE_MID_LEN * SPARSE_SEG_LEN;

type SparseLeaf<T> = [T; SPARSE_SEG_LEN];
type SparseMid<T> = [AtomicPtr<SparseLeaf<T>>; SPARSE_MID_LEN];

fn alloc_ptr_array<P, const N: usize>() -> Box<[AtomicPtr<P>; N]> {
    let mut v: Vec<AtomicPtr<P>> = Vec::with_capacity(N);
    for _ in 0..N {
        v.push(AtomicPtr::new(core::ptr::null_mut()));
    }
    match v.into_boxed_slice().try_into() {
        Ok(arr) => arr,
        Err(_) => unreachable!("Vec had exact length N"),
    }
}

const SPARSE_MID0_LIMIT: usize = SPARSE_MID_LEN * SPARSE_SEG_LEN; // 16,384 entries
type SparseTop<T> = [AtomicPtr<SparseMid<T>>; SPARSE_TOP_LEN];

/// Lock-free sparse segmented table of `Default`-initialized slots (`usize -> &T`).
///
/// Indices `< 16,384` resolve directly through `mid0` in a single directory hop; higher IDs
/// up to `4,194,304` lazily allocate `top` via CAS.
pub struct SparseSegTable<T> {
    mid0: Box<SparseMid<T>>,
    top: AtomicPtr<SparseTop<T>>,
}

unsafe impl<T: Send + Sync> Send for SparseSegTable<T> {}
unsafe impl<T: Send + Sync> Sync for SparseSegTable<T> {}

impl<T: Default> SparseSegTable<T> {
    /// Maximum exclusive index supported lock-free by this table.
    pub const LIMIT: usize = SPARSE_LIMIT;

    pub fn new() -> Self {
        Self {
            mid0: alloc_ptr_array(),
            top: AtomicPtr::new(core::ptr::null_mut()),
        }
    }

    #[inline(always)]
    pub fn get(&self, index: usize) -> Option<&T> {
        if index < SPARSE_MID0_LIMIT {
            let mid_idx = index >> SPARSE_SEG_SHIFT;
            // SAFETY: `index < SPARSE_MID0_LIMIT` guarantees `mid_idx < SPARSE_MID_LEN`.
            let leaf_ptr = unsafe { self.mid0.get_unchecked(mid_idx) }.load(Ordering::Acquire);
            if leaf_ptr.is_null() {
                return None;
            }
            return Some(&unsafe { &*leaf_ptr }[index & SPARSE_SEG_MASK]);
        }
        if index >= SPARSE_LIMIT {
            return None;
        }
        let top_ptr = self.top.load(Ordering::Acquire);
        if top_ptr.is_null() {
            return None;
        }
        let top_idx = index >> (SPARSE_SEG_SHIFT + SPARSE_MID_SHIFT);
        // SAFETY: `index < SPARSE_LIMIT` guarantees `top_idx < SPARSE_TOP_LEN`.
        let mid_ptr = unsafe { (*top_ptr).get_unchecked(top_idx) }.load(Ordering::Acquire);
        if mid_ptr.is_null() {
            return None;
        }
        let mid_idx = (index >> SPARSE_SEG_SHIFT) & SPARSE_MID_MASK;
        // SAFETY: `mid_ptr` is owned by `self` until `Drop`; `mid_idx < SPARSE_MID_LEN`.
        let leaf_ptr = unsafe { (*mid_ptr).get_unchecked(mid_idx) }.load(Ordering::Acquire);
        if leaf_ptr.is_null() {
            return None;
        }
        // SAFETY: segments are published via Release/AcqRel and live until `Drop`.
        Some(&unsafe { &*leaf_ptr }[index & SPARSE_SEG_MASK])
    }

    pub fn get_or_init(&self, index: usize) -> Option<&T> {
        if index >= SPARSE_LIMIT {
            return None;
        }
        let leaf_slot = if index < SPARSE_MID0_LIMIT {
            &self.mid0[index >> SPARSE_SEG_SHIFT]
        } else {
            let mut top_ptr = self.top.load(Ordering::Acquire);
            if top_ptr.is_null() {
                let fresh_top = Box::into_raw(alloc_ptr_array::<SparseMid<T>, SPARSE_TOP_LEN>());
                match self.top.compare_exchange(
                    core::ptr::null_mut(),
                    fresh_top,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => top_ptr = fresh_top,
                    Err(existing) => {
                        unsafe { drop(Box::from_raw(fresh_top)) };
                        top_ptr = existing;
                    }
                }
            }
            let top_idx = index >> (SPARSE_SEG_SHIFT + SPARSE_MID_SHIFT);
            let top_slot = unsafe { &(*top_ptr)[top_idx] };
            let mut mid_ptr = top_slot.load(Ordering::Acquire);
            if mid_ptr.is_null() {
                let fresh_mid = Box::into_raw(alloc_ptr_array::<SparseLeaf<T>, SPARSE_MID_LEN>());
                match top_slot.compare_exchange(
                    core::ptr::null_mut(),
                    fresh_mid,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => mid_ptr = fresh_mid,
                    Err(existing) => {
                        // SAFETY: `fresh_mid` was never published.
                        unsafe { drop(Box::from_raw(fresh_mid)) };
                        mid_ptr = existing;
                    }
                }
            }
            let mid_idx = (index >> SPARSE_SEG_SHIFT) & SPARSE_MID_MASK;
            // SAFETY: `mid_ptr` is non-null and owned by `self` until `Drop`.
            unsafe { &(*mid_ptr)[mid_idx] }
        };
        let ptr = leaf_slot.load(Ordering::Acquire);
        let seg = if !ptr.is_null() {
            ptr
        } else {
            let mut v = Vec::with_capacity(SPARSE_SEG_LEN);
            for _ in 0..SPARSE_SEG_LEN {
                v.push(T::default());
            }
            let fresh: Box<SparseLeaf<T>> = match v.into_boxed_slice().try_into() {
                Ok(arr) => arr,
                Err(_) => unreachable!("Vec had exact length SPARSE_SEG_LEN"),
            };
            let fresh_ptr = Box::into_raw(fresh);
            match leaf_slot.compare_exchange(
                core::ptr::null_mut(),
                fresh_ptr,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => fresh_ptr,
                Err(existing) => {
                    // SAFETY: `fresh_ptr` was never published; drop the losing allocation.
                    unsafe { drop(Box::from_raw(fresh_ptr)) };
                    existing
                }
            }
        };
        // SAFETY: `seg` is non-null and owned by `self` until `Drop`.
        Some(&unsafe { &*seg }[index & SPARSE_SEG_MASK])
    }
}

impl<T: Default> Default for SparseSegTable<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for SparseSegTable<T> {
    fn drop(&mut self) {
        for leaf_slot in self.mid0.iter_mut() {
            let leaf_ptr = *leaf_slot.get_mut();
            if !leaf_ptr.is_null() {
                unsafe { drop(Box::from_raw(leaf_ptr)) };
            }
        }
        let top_ptr = *self.top.get_mut();
        if !top_ptr.is_null() {
            let mut top_box = unsafe { Box::from_raw(top_ptr) };
            for top_slot in top_box.iter_mut() {
                let mid_ptr = *top_slot.get_mut();
                if mid_ptr.is_null() {
                    continue;
                }
                // SAFETY: each non-null top slot holds a `Box<SparseMid<T>>`.
                let mut mid_box = unsafe { Box::from_raw(mid_ptr) };
                for leaf_slot in mid_box.iter_mut() {
                    let leaf_ptr = *leaf_slot.get_mut();
                    if !leaf_ptr.is_null() {
                        // SAFETY: each non-null leaf slot holds a `Box<SparseLeaf<T>>`.
                        unsafe { drop(Box::from_raw(leaf_ptr)) };
                    }
                }
            }
        }
    }
}

const PTR_SEG_SHIFT: u32 = 8;
const PTR_SEG_LEN: usize = 1 << PTR_SEG_SHIFT;
const PTR_SEG_MASK: usize = PTR_SEG_LEN - 1;
const PTR_MID_SHIFT: u32 = 8;
const PTR_MID_LEN: usize = 1 << PTR_MID_SHIFT;
const PTR_MID_MASK: usize = PTR_MID_LEN - 1;
const PTR_MID0_LIMIT: usize = PTR_MID_LEN * PTR_SEG_LEN; // 65,536 entries
const PTR_TOP_LEN: usize = 256;
/// 256 × 256 × 256 = 16,777,216 ids covered lock-free with eager `seg0` (< 256) and `mid0` (< 65,536).
const PTR_LIMIT: usize = PTR_TOP_LEN * PTR_MID_LEN * PTR_SEG_LEN;

type PtrSeg<T> = [AtomicPtr<T>; PTR_SEG_LEN];
type PtrMid<T> = [AtomicPtr<PtrSeg<T>>; PTR_MID_LEN];
type PtrTop<T> = [AtomicPtr<PtrMid<T>>; PTR_TOP_LEN];

/// Lock-free `usize -> *const T` segmented table with eagerly allocated `seg0` (`< 256`, 1 load)
/// and `mid0` (`< 65,536`, 2 loads), plus a lazy `top` directory covering up to `16,777,216` IDs.
pub struct SegPtrTable<T> {
    seg0: Box<PtrSeg<T>>,
    mid0: Box<PtrMid<T>>,
    top: AtomicPtr<PtrTop<T>>,
}

unsafe impl<T: Send + Sync> Send for SegPtrTable<T> {}
unsafe impl<T: Send + Sync> Sync for SegPtrTable<T> {}

impl<T> SegPtrTable<T> {
    /// Maximum exclusive index supported lock-free by this table.
    pub const LIMIT: usize = PTR_LIMIT;

    pub fn new() -> Self {
        Self {
            seg0: alloc_ptr_array(),
            mid0: alloc_ptr_array(),
            top: AtomicPtr::new(core::ptr::null_mut()),
        }
    }

    #[inline(always)]
    pub fn get(&self, idx: usize) -> Option<*const T> {
        if idx < PTR_SEG_LEN {
            // SAFETY: `idx < PTR_SEG_LEN`.
            let p = unsafe { self.seg0.get_unchecked(idx) }.load(Ordering::Acquire);
            return (!p.is_null()).then_some(p as *const T);
        }
        if idx < PTR_MID0_LIMIT {
            let mid_idx = idx >> PTR_SEG_SHIFT;
            // SAFETY: `idx < PTR_MID0_LIMIT` guarantees `mid_idx < PTR_MID_LEN`.
            let seg = unsafe { self.mid0.get_unchecked(mid_idx) }.load(Ordering::Acquire);
            if !seg.is_null() {
                let p =
                    unsafe { (*seg).get_unchecked(idx & PTR_SEG_MASK) }.load(Ordering::Acquire);
                return (!p.is_null()).then_some(p as *const T);
            }
            return None;
        }
        if idx < PTR_LIMIT {
            let top = self.top.load(Ordering::Acquire);
            if !top.is_null() {
                let top_idx = idx >> (PTR_SEG_SHIFT + PTR_MID_SHIFT);
                // SAFETY: `idx < PTR_LIMIT` guarantees `top_idx < PTR_TOP_LEN`.
                let mid = unsafe { (*top).get_unchecked(top_idx) }.load(Ordering::Acquire);
                if !mid.is_null() {
                    let mid_idx = (idx >> PTR_SEG_SHIFT) & PTR_MID_MASK;
                    // SAFETY: `mid` is owned by `self` until `Drop`; `mid_idx < PTR_MID_LEN`.
                    let seg = unsafe { (*mid).get_unchecked(mid_idx) }.load(Ordering::Acquire);
                    if !seg.is_null() {
                        // SAFETY: `seg` is a live `Box<PtrSeg<T>>` owned by `self` until `Drop`.
                        let p = unsafe { (*seg).get_unchecked(idx & PTR_SEG_MASK) }
                            .load(Ordering::Acquire);
                        return (!p.is_null()).then_some(p as *const T);
                    }
                }
            }
        }
        None
    }

    pub fn insert(&self, idx: usize, ptr: *const T) {
        if idx < PTR_SEG_LEN {
            self.seg0[idx].store(ptr as *mut T, Ordering::Release);
            return;
        }
        if idx >= PTR_LIMIT {
            return;
        }
        let seg_slot = if idx < PTR_MID0_LIMIT {
            &self.mid0[idx >> PTR_SEG_SHIFT]
        } else {
            let mut top = self.top.load(Ordering::Acquire);
            if top.is_null() {
                let fresh_top = Box::into_raw(alloc_ptr_array::<PtrMid<T>, PTR_TOP_LEN>());
                match self.top.compare_exchange(
                    core::ptr::null_mut(),
                    fresh_top,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => top = fresh_top,
                    Err(existing) => {
                        unsafe { drop(Box::from_raw(fresh_top)) };
                        top = existing;
                    }
                }
            }
            let top_idx = idx >> (PTR_SEG_SHIFT + PTR_MID_SHIFT);
            let top_slot = unsafe { &(*top)[top_idx] };
            let mut mid = top_slot.load(Ordering::Acquire);
            if mid.is_null() {
                let fresh_mid = Box::into_raw(alloc_ptr_array::<PtrSeg<T>, PTR_MID_LEN>());
                match top_slot.compare_exchange(
                    core::ptr::null_mut(),
                    fresh_mid,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => mid = fresh_mid,
                    Err(existing) => {
                        // SAFETY: `fresh_mid` was never published.
                        unsafe { drop(Box::from_raw(fresh_mid)) };
                        mid = existing;
                    }
                }
            }
            let mid_idx = (idx >> PTR_SEG_SHIFT) & PTR_MID_MASK;
            // SAFETY: `mid` is non-null and owned by `self` until `Drop`.
            unsafe { &(*mid)[mid_idx] }
        };
        let mut seg = seg_slot.load(Ordering::Acquire);
        if seg.is_null() {
            let fresh = Box::into_raw(alloc_ptr_array::<T, PTR_SEG_LEN>());
            match seg_slot.compare_exchange(
                core::ptr::null_mut(),
                fresh,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => seg = fresh,
                Err(existing) => {
                    // SAFETY: `fresh` was never published; drop the losing allocation.
                    unsafe { drop(Box::from_raw(fresh)) };
                    seg = existing;
                }
            }
        }
        // SAFETY: `seg` is non-null and owned by `self` until `Drop`.
        unsafe { (*seg)[idx & PTR_SEG_MASK].store(ptr as *mut T, Ordering::Release) };
    }
}

impl<T> Default for SegPtrTable<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for SegPtrTable<T> {
    fn drop(&mut self) {
        for seg_slot in self.mid0.iter_mut() {
            let p = *seg_slot.get_mut();
            if !p.is_null() {
                unsafe { drop(Box::from_raw(p)) };
            }
        }
        let top_ptr = *self.top.get_mut();
        if !top_ptr.is_null() {
            let mut top_box = unsafe { Box::from_raw(top_ptr) };
            for top_slot in top_box.iter_mut() {
                let mid_ptr = *top_slot.get_mut();
                if mid_ptr.is_null() {
                    continue;
                }
                // SAFETY: each non-null top slot holds a `Box<PtrMid<T>>`.
                let mut mid_box = unsafe { Box::from_raw(mid_ptr) };
                for seg_slot in mid_box.iter_mut() {
                    let p = *seg_slot.get_mut();
                    if !p.is_null() {
                        // SAFETY: each non-null slot holds a `Box<PtrSeg<T>>`.
                        unsafe { drop(Box::from_raw(p)) };
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "seg_table_tests.rs"]
mod seg_table_tests;
