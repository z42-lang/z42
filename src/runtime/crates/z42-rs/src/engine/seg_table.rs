//! Lock-free sparse segmented tables shared by execution engine components.
//!
//! Reads perform zero locking (bounds check + `Acquire` load) and never touch TLS.
//! Segments are allocated lazily via CAS and remain pinned at a stable address until `Drop`.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicPtr, Ordering};

const SPARSE_SEG_SHIFT: usize = 6;
const SPARSE_SEG_LEN: usize = 1 << SPARSE_SEG_SHIFT; // 64 entries per segment
const SPARSE_SEG_MASK: usize = SPARSE_SEG_LEN - 1;
const SPARSE_MAX_SEGMENTS: usize = 4096; // supports up to 262,144 entries

/// Lock-free sparse segmented table of `Default`-initialized slots (`usize -> &T`).
pub struct SparseSegTable<T> {
    segments: Box<[AtomicPtr<[T; SPARSE_SEG_LEN]>]>,
}

unsafe impl<T: Send + Sync> Send for SparseSegTable<T> {}
unsafe impl<T: Send + Sync> Sync for SparseSegTable<T> {}

impl<T: Default> SparseSegTable<T> {
    pub fn new() -> Self {
        let mut v = Vec::with_capacity(SPARSE_MAX_SEGMENTS);
        for _ in 0..SPARSE_MAX_SEGMENTS {
            v.push(AtomicPtr::new(core::ptr::null_mut()));
        }
        Self {
            segments: v.into_boxed_slice(),
        }
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<&T> {
        let seg_idx = index >> SPARSE_SEG_SHIFT;
        let ptr = self.segments.get(seg_idx)?.load(Ordering::Acquire);
        if ptr.is_null() {
            return None;
        }
        // SAFETY: segments are published via Release/AcqRel and live until `Drop`.
        Some(&unsafe { &*ptr }[index & SPARSE_SEG_MASK])
    }

    pub fn get_or_init(&self, index: usize) -> Option<&T> {
        let seg_idx = index >> SPARSE_SEG_SHIFT;
        let slot = self.segments.get(seg_idx)?;
        let ptr = slot.load(Ordering::Acquire);
        let seg = if !ptr.is_null() {
            ptr
        } else {
            let fresh: Box<[T; SPARSE_SEG_LEN]> = Box::new(core::array::from_fn(|_| T::default()));
            let fresh_ptr = Box::into_raw(fresh);
            match slot.compare_exchange(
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
        for slot in self.segments.iter_mut() {
            let ptr = *slot.get_mut();
            if !ptr.is_null() {
                // SAFETY: each non-null slot holds a `Box<[T; SPARSE_SEG_LEN]>` from `Box::into_raw`.
                unsafe { drop(Box::from_raw(ptr)) };
            }
        }
    }
}

const PTR_SEG_SHIFT: u32 = 8;
const PTR_SEG_LEN: usize = 1 << PTR_SEG_SHIFT;
const PTR_SEG_MASK: usize = PTR_SEG_LEN - 1;
/// 256 segments × 256 slots = 65,536 ids covered lock-free with a pre-allocated first segment.
const PTR_EXTRA_SEGS: usize = 255;
const PTR_LIMIT: usize = (PTR_EXTRA_SEGS + 1) * PTR_SEG_LEN;

type PtrSeg<T> = [AtomicPtr<T>; PTR_SEG_LEN];

fn alloc_empty_ptr_seg<T>() -> Box<PtrSeg<T>> {
    let mut v: Vec<AtomicPtr<T>> = Vec::with_capacity(PTR_SEG_LEN);
    for _ in 0..PTR_SEG_LEN {
        v.push(AtomicPtr::new(core::ptr::null_mut()));
    }
    match v.into_boxed_slice().try_into() {
        Ok(arr) => arr,
        Err(_) => unreachable!("Vec had exact length PTR_SEG_LEN"),
    }
}

/// Lock-free `usize -> *const T` segmented table with an eagerly allocated segment 0
/// so lookups for low IDs (`< 256`) avoid an extra segment-table indirection.
pub struct SegPtrTable<T> {
    seg0: Box<PtrSeg<T>>,
    extra: Box<[AtomicPtr<PtrSeg<T>>; PTR_EXTRA_SEGS]>,
}

unsafe impl<T: Send + Sync> Send for SegPtrTable<T> {}
unsafe impl<T: Send + Sync> Sync for SegPtrTable<T> {}

impl<T> SegPtrTable<T> {
    /// Maximum exclusive index supported lock-free by this table.
    pub const LIMIT: usize = PTR_LIMIT;

    pub fn new() -> Self {
        let mut extra_vec: Vec<AtomicPtr<PtrSeg<T>>> = Vec::with_capacity(PTR_EXTRA_SEGS);
        for _ in 0..PTR_EXTRA_SEGS {
            extra_vec.push(AtomicPtr::new(core::ptr::null_mut()));
        }
        let extra = match extra_vec.into_boxed_slice().try_into() {
            Ok(arr) => arr,
            Err(_) => unreachable!("Vec had exact length PTR_EXTRA_SEGS"),
        };
        Self {
            seg0: alloc_empty_ptr_seg(),
            extra,
        }
    }

    #[inline(always)]
    pub fn get(&self, idx: usize) -> Option<*const T> {
        if idx < PTR_SEG_LEN {
            // SAFETY: `idx < PTR_SEG_LEN`.
            let p = unsafe { self.seg0.get_unchecked(idx) }.load(Ordering::Acquire);
            return (!p.is_null()).then_some(p as *const T);
        }
        if idx < PTR_LIMIT {
            let seg_idx = (idx >> PTR_SEG_SHIFT) - 1;
            // SAFETY: `idx < PTR_LIMIT` guarantees `seg_idx < PTR_EXTRA_SEGS`.
            let seg = unsafe { self.extra.get_unchecked(seg_idx) }.load(Ordering::Acquire);
            if !seg.is_null() {
                // SAFETY: `seg` is a live `Box<PtrSeg<T>>` owned by `self` until `Drop`.
                let p = unsafe { (*seg).get_unchecked(idx & PTR_SEG_MASK) }.load(Ordering::Acquire);
                return (!p.is_null()).then_some(p as *const T);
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
        let seg_idx = (idx >> PTR_SEG_SHIFT) - 1;
        let slot = &self.extra[seg_idx];
        let mut seg = slot.load(Ordering::Acquire);
        if seg.is_null() {
            let fresh = Box::into_raw(alloc_empty_ptr_seg::<T>());
            match slot.compare_exchange(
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
        for slot in self.extra.iter_mut() {
            let p = *slot.get_mut();
            if !p.is_null() {
                // SAFETY: each non-null slot holds a `Box<PtrSeg<T>>` from `Box::into_raw`.
                unsafe { drop(Box::from_raw(p)) };
            }
        }
    }
}

#[cfg(test)]
#[path = "seg_table_tests.rs"]
mod seg_table_tests;
