//! Lock-free sparse segmented table for per-`FnId` JIT slots.
//!
//! Reads perform zero locking (bounds check + 1 `Acquire` pointer load).
//! Segments are allocated lazily on first touch and never move until `Drop`.

use std::sync::atomic::{AtomicPtr, Ordering};

const SEG_SHIFT: usize = 6;
const SEG_LEN: usize = 1 << SEG_SHIFT; // 64 entries per segment
const SEG_MASK: usize = SEG_LEN - 1;
const MAX_SEGMENTS: usize = 4096; // supports up to 262,144 functions

pub(crate) struct SparseSegTable<T> {
    segments: Box<[AtomicPtr<[T; SEG_LEN]>]>,
}

unsafe impl<T: Send + Sync> Send for SparseSegTable<T> {}
unsafe impl<T: Send + Sync> Sync for SparseSegTable<T> {}

impl<T: Default> SparseSegTable<T> {
    pub(crate) fn new() -> Self {
        let mut v = Vec::with_capacity(MAX_SEGMENTS);
        for _ in 0..MAX_SEGMENTS {
            v.push(AtomicPtr::new(core::ptr::null_mut()));
        }
        Self {
            segments: v.into_boxed_slice(),
        }
    }

    #[inline]
    pub(crate) fn get(&self, index: usize) -> Option<&T> {
        let seg_idx = index >> SEG_SHIFT;
        let ptr = self.segments.get(seg_idx)?.load(Ordering::Acquire);
        if ptr.is_null() {
            return None;
        }
        // SAFETY: segments are installed via Release store and live until `Drop`.
        Some(&unsafe { &*ptr }[index & SEG_MASK])
    }

    pub(crate) fn get_or_init(&self, index: usize) -> Option<&T> {
        let seg_idx = index >> SEG_SHIFT;
        let slot = self.segments.get(seg_idx)?;
        let ptr = slot.load(Ordering::Acquire);
        let seg = if !ptr.is_null() {
            ptr
        } else {
            let fresh: Box<[T; SEG_LEN]> = Box::new(core::array::from_fn(|_| T::default()));
            let fresh_ptr = Box::into_raw(fresh);
            match slot.compare_exchange(
                core::ptr::null_mut(),
                fresh_ptr,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => fresh_ptr,
                Err(existing) => {
                    // Another thread won the race; drop our unused segment.
                    unsafe { drop(Box::from_raw(fresh_ptr)) };
                    existing
                }
            }
        };
        Some(&unsafe { &*seg }[index & SEG_MASK])
    }
}

impl<T> Drop for SparseSegTable<T> {
    fn drop(&mut self) {
        for slot in self.segments.iter_mut() {
            let ptr = *slot.get_mut();
            if !ptr.is_null() {
                unsafe { drop(Box::from_raw(ptr)) };
            }
        }
    }
}
