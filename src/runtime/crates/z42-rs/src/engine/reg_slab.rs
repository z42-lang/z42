//! Shared `no_std` per-thread register-slab access and RAII frame-window lease.
//!
//! Used by both `z42-interp` and `z42-jit` so activation frames allocate and unwind
//! virtual register ranges against Core's contiguous `RegSlab` through a single
//! implementation without duplicating chunk-stacking or cursor-rewind invariants.

use alloc::{vec, vec::Vec};

use z42_abi::types::{AbiValue, ThreadHandle};

use super::layout::VmLayout;
use super::services::{AbiRegBuffer, FrameService};

/// Borrowed handle to the running thread's Core-owned contiguous virtual register slab.
#[derive(Clone, Copy)]
pub struct RegSlabAccess {
    pub slab_ptr: *mut AbiRegBuffer,
    pub thread: ThreadHandle,
    pub push_chunk: unsafe extern "C" fn(ThreadHandle, usize) -> u8,
    pub pop_chunk: unsafe extern "C" fn(ThreadHandle),
}

impl RegSlabAccess {
    /// Resolve the active thread's `RegSlab` header from `VmLayout::vm_reg_slab_offset`.
    ///
    /// # Safety
    /// `thread` must be null or a valid Core `VmContext` pointer matching `layout`.
    #[inline(always)]
    pub unsafe fn from_thread(
        layout: &VmLayout,
        frame_svc: &FrameService,
        thread: ThreadHandle,
    ) -> Option<Self> {
        if thread.is_null() || layout.vm_reg_slab_offset < 0 {
            return None;
        }
        Some(Self {
            slab_ptr: unsafe {
                thread
                    .cast::<u8>()
                    .offset(layout.vm_reg_slab_offset as isize)
                    .cast::<AbiRegBuffer>()
                    .cast_mut()
            },
            thread,
            push_chunk: frame_svc.push_reg_slab_chunk,
            pop_chunk: frame_svc.pop_reg_slab_chunk,
        })
    }
}

struct RegSlabCold {
    slab_thread: ThreadHandle,
    pop_chunk: Option<unsafe extern "C" fn(ThreadHandle)>,
    heap_regs: Vec<AbiValue>,
}

/// RAII lease releasing a thread `RegSlab` window (or standalone fallback `Vec`) on drop.
///
/// When acquired from a `RegSlab`, slots are returned **uninitialized** (except when
/// `is_heap_backed()` is `true`, where the fallback `Vec` is pre-filled with `AbiValue::NULL`);
/// callers initialize all `[0..len)` slots before exposing the frame to GC root scanning.
pub struct RegSlabLease {
    slab_ptr: *mut AbiRegBuffer,
    slab_start: usize,
    cold: Option<alloc::boxed::Box<RegSlabCold>>,
}

impl Drop for RegSlabLease {
    #[inline(always)]
    fn drop(&mut self) {
        if self.cold.is_none() {
            if !self.slab_ptr.is_null() {
                // SAFETY: owner-thread LIFO unwind restores the slab cursor to `slab_start`.
                unsafe { (*self.slab_ptr).len = self.slab_start };
            }
        } else {
            self.drop_cold();
        }
    }
}

impl RegSlabLease {
    /// Empty lease for frames borrowing an externally owned raw register slice.
    #[inline(always)]
    pub const fn unowned() -> Self {
        Self {
            slab_ptr: core::ptr::null_mut(),
            slab_start: 0,
            cold: None,
        }
    }

    /// True when the active register buffer still lives inside the thread `RegSlab`.
    #[inline(always)]
    pub fn uses_slab(&self) -> bool {
        !self.slab_ptr.is_null()
            && self
                .cold
                .as_ref()
                .is_none_or(|c| c.heap_regs.is_empty())
    }

    /// True when storage fell back to a heap `Vec` (already pre-filled with `AbiValue::NULL`).
    #[inline(always)]
    pub fn is_heap_backed(&self) -> bool {
        self.cold
            .as_ref()
            .is_some_and(|c| !c.heap_regs.is_empty())
    }

    /// Fast raw-header bump lease that only materializes [`RegSlabAccess`] on cold chunk
    /// initialization, chunk overflow, or standalone null-slab fallback.
    ///
    /// # Safety
    /// `slab_ptr` must be null or address the running owner thread's `AbiRegBuffer` slab header.
    #[inline(always)]
    pub unsafe fn acquire_fast(
        slab_ptr: *mut AbiRegBuffer,
        len: usize,
        slow: impl FnOnce() -> Option<RegSlabAccess>,
    ) -> (AbiRegBuffer, Self) {
        if !slab_ptr.is_null() {
            let hdr = unsafe { &mut *slab_ptr };
            let start = hdr.len;
            let end = start.saturating_add(len);
            if end <= hdr.cap && (!hdr.ptr.is_null() || len == 0) {
                hdr.len = end;
                let ptr = if len == 0 {
                    core::ptr::null_mut()
                } else {
                    // SAFETY: `start + len <= hdr.cap` within the active chunk allocation.
                    unsafe { hdr.ptr.add(start) }
                };
                return (
                    AbiRegBuffer {
                        ptr,
                        len,
                        cap: len,
                    },
                    Self {
                        slab_ptr,
                        slab_start: start,
                        cold: None,
                    },
                );
            }
        }
        Self::acquire_slow(slow, len)
    }

    #[cold]
    #[inline(never)]
    fn acquire_slow(
        slow: impl FnOnce() -> Option<RegSlabAccess>,
        len: usize,
    ) -> (AbiRegBuffer, Self) {
        Self::acquire(slow(), len)
    }

    /// Lease `len` contiguous register slots from `slab` (or allocate a `NULL`-initialized
    /// heap fallback buffer if `slab` is `None` or chunk allocation fails).
    #[inline(always)]
    pub fn acquire(slab: Option<RegSlabAccess>, len: usize) -> (AbiRegBuffer, Self) {
        if let Some(s) = slab {
            // SAFETY: `s.slab_ptr` addresses the running thread's `AbiRegBuffer` slab header.
            let hdr = unsafe { &mut *s.slab_ptr };
            let start = hdr.len;
            let end = start.saturating_add(len);
            if end <= hdr.cap && (!hdr.ptr.is_null() || len == 0) {
                hdr.len = end;
                let ptr = if len == 0 {
                    core::ptr::null_mut()
                } else {
                    // SAFETY: `start + len <= hdr.cap` within the active chunk allocation.
                    unsafe { hdr.ptr.add(start) }
                };
                return (
                    AbiRegBuffer {
                        ptr,
                        len,
                        cap: len,
                    },
                    Self {
                        slab_ptr: s.slab_ptr,
                        slab_start: start,
                        cold: None,
                    },
                );
            }
            if let Some(res) = Self::acquire_cold(s, len) {
                return res;
            }
        }
        Self::alloc_heap_fallback(len)
    }

    /// Grow an active frame's register window to `new_len`, filling newly exposed slots
    /// `[regs.len..new_len)` with `AbiValue::NULL`. Extends in-place inside `RegSlab` when
    /// this frame is at the top of the active chunk and capacity permits; otherwise spills
    /// to `heap_regs` while retaining any slab cursor for LIFO `Drop` cleanup.
    #[cold]
    #[inline(never)]
    pub fn grow_to(&mut self, regs: &mut AbiRegBuffer, new_len: usize) {
        if new_len <= regs.len {
            return;
        }
        if self.uses_slab() {
            let old_len = regs.len;
            // SAFETY: `self.slab_ptr` is non-null when `uses_slab()` holds.
            let hdr = unsafe { &mut *self.slab_ptr };
            let old_end = self.slab_start + old_len;
            let new_end = self.slab_start + new_len;
            if hdr.len == old_end && new_end <= hdr.cap && !hdr.ptr.is_null() {
                hdr.len = new_end;
                let base = unsafe { hdr.ptr.add(self.slab_start) };
                unsafe {
                    core::slice::from_raw_parts_mut(base.add(old_len), new_len - old_len)
                        .fill(AbiValue::NULL);
                }
                *regs = AbiRegBuffer {
                    ptr: base,
                    len: new_len,
                    cap: new_len,
                };
                return;
            }
            let mut v = Vec::with_capacity(new_len);
            if old_len > 0 && !regs.ptr.is_null() {
                let live = unsafe { core::slice::from_raw_parts(regs.ptr, old_len) };
                v.extend_from_slice(live);
            }
            v.resize(new_len, AbiValue::NULL);
            let cold = self.cold.get_or_insert_with(|| {
                alloc::boxed::Box::new(RegSlabCold {
                    slab_thread: core::ptr::null(),
                    pop_chunk: None,
                    heap_regs: Vec::new(),
                })
            });
            cold.heap_regs = v;
        } else {
            let cold = self.cold.get_or_insert_with(|| {
                alloc::boxed::Box::new(RegSlabCold {
                    slab_thread: core::ptr::null(),
                    pop_chunk: None,
                    heap_regs: Vec::new(),
                })
            });
            if cold.heap_regs.is_empty() && regs.len > 0 && !regs.ptr.is_null() {
                let live = unsafe { core::slice::from_raw_parts(regs.ptr, regs.len) };
                cold.heap_regs.extend_from_slice(live);
            }
            cold.heap_regs.resize(new_len, AbiValue::NULL);
        }
        if let Some(cold) = self.cold.as_mut() {
            *regs = AbiRegBuffer {
                ptr: cold.heap_regs.as_mut_ptr(),
                len: cold.heap_regs.len(),
                cap: cold.heap_regs.capacity(),
            };
        }
    }

    #[cold]
    #[inline(never)]
    fn drop_cold(&mut self) {
        if let Some(mut cold) = self.cold.take() {
            if !self.slab_ptr.is_null() {
                if let Some(pop_fn) = cold.pop_chunk.take() {
                    unsafe { pop_fn(cold.slab_thread) };
                } else {
                    unsafe { (*self.slab_ptr).len = self.slab_start };
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn acquire_cold(s: RegSlabAccess, len: usize) -> Option<(AbiRegBuffer, Self)> {
        let rc = unsafe { (s.push_chunk)(s.thread, len) };
        if rc > 1 {
            return None;
        }
        let hdr = unsafe { &mut *s.slab_ptr };
        debug_assert!(hdr.cap >= len && !hdr.ptr.is_null());
        hdr.len = len;
        let cold = if rc == 1 {
            Some(alloc::boxed::Box::new(RegSlabCold {
                slab_thread: s.thread,
                pop_chunk: Some(s.pop_chunk),
                heap_regs: Vec::new(),
            }))
        } else {
            None
        };
        Some((
            AbiRegBuffer {
                ptr: hdr.ptr,
                len,
                cap: len,
            },
            Self {
                slab_ptr: s.slab_ptr,
                slab_start: 0,
                cold,
            },
        ))
    }

    #[cold]
    #[inline(never)]
    fn alloc_heap_fallback(len: usize) -> (AbiRegBuffer, Self) {
        let mut regs = vec![AbiValue::NULL; len];
        let buf = AbiRegBuffer {
            ptr: if len == 0 {
                core::ptr::null_mut()
            } else {
                regs.as_mut_ptr()
            },
            len: regs.len(),
            cap: regs.capacity(),
        };
        (
            buf,
            Self {
                slab_ptr: core::ptr::null_mut(),
                slab_start: 0,
                cold: Some(alloc::boxed::Box::new(RegSlabCold {
                    slab_thread: core::ptr::null(),
                    pop_chunk: None,
                    heap_regs: regs,
                })),
            },
        )
    }
}

#[cfg(test)]
#[path = "reg_slab_tests.rs"]
mod tests;
