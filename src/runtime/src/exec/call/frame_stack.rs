//! `FrameStack` — a context's chain of active script frames (`VmFrame`s),
//! accessed by its owner thread without locks.
//!
//! # Who may touch it
//!
//! - **The owner thread** — the thread running z42 code through this
//!   `VmContext` — pushes, pops, stamps the top frame's `pc` and reads frames
//!   (stack traces, the sampler, the stack-overflow report, `RefKind::Stack`
//!   deref). These are plain `Vec` operations; nothing is locked.
//! - **Any other thread** reads the frames only through
//!   [`FrameStack::scan_parked`], and only while the owner is parked (a GC
//!   stop-the-world window or handshake). That is how the GC root scanners
//!   reach other threads' frame registers.
//! - **The crash-signal handler** reads the frames of the thread it runs on
//!   (it *is* the owner), and for every other context only the
//!   [`published_depth`](FrameStack::published_depth) atomic.

use std::cell::UnsafeCell;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicUsize, Ordering};

use z42_rs::engine::services::{AbiFrameStack, AbiVmFrame};

use crate::exec::call::frames::VmFrame;
use crate::object::Value;

/// Initial frame buffer capacity on first push (64 frames = 2.5 KiB) so typical
/// call chains never hit the capacity-growth fallback.
const INITIAL_FRAME_CAP: usize = 64;

/// See the module docs.
pub(in crate::exec) struct FrameStack {
    pub(in crate::exec) head: UnsafeCell<AbiFrameStack>,
    /// [`thread_token`] of the thread that pushed the bottom frame, i.e. the
    /// owner whenever `depth > 0`. Written before the `Release` store of
    /// `depth = 1`, so a reader that sees `depth > 0` with `Acquire` sees the
    /// matching owner.
    owner: AtomicUsize,
}

// SAFETY: `head` owns its `Vec<VmFrame>`-allocated buffer and `VmFrame` is `Send`;
// `head` is written only by the owner thread, and read by another thread only through
// `scan_parked` while the owner is parked. `head.depth` and `owner` are atomics.
unsafe impl Send for FrameStack {}
unsafe impl Sync for FrameStack {}

impl Default for FrameStack {
    fn default() -> Self {
        Self {
            head: UnsafeCell::new(AbiFrameStack::EMPTY),
            owner: AtomicUsize::new(0),
        }
    }
}

impl Drop for FrameStack {
    fn drop(&mut self) {
        let h = self.head.get_mut();
        if !h.ptr.is_null() && h.cap > 0 {
            // SAFETY: `ptr`/`len`/`cap` were produced by `Vec<VmFrame>` and `VmFrame`
            // has identical layout to `AbiVmFrame` (asserted in `frames.rs`).
            unsafe {
                drop(Vec::from_raw_parts(h.ptr.cast::<VmFrame>(), h.len, h.cap));
            }
        }
    }
}

impl FrameStack {
    pub(in crate::exec) const HEAD_OFFSET: usize = core::mem::offset_of!(Self, head);

    #[inline(always)]
    unsafe fn as_slice_unchecked(&self) -> &[VmFrame] {
        let h = unsafe { &*self.head.get() };
        if h.len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(h.ptr.cast::<VmFrame>(), h.len) }
        }
    }

    #[cold]
    #[inline(never)]
    fn grow(&self) {
        let h = unsafe { &mut *self.head.get() };
        let mut vec = if h.ptr.is_null() {
            Vec::<VmFrame>::with_capacity(INITIAL_FRAME_CAP)
        } else {
            // SAFETY: `ptr`/`len`/`cap` came from a `Vec<VmFrame>`.
            let mut v = unsafe { Vec::from_raw_parts(h.ptr.cast::<VmFrame>(), h.len, h.cap) };
            v.reserve(1);
            v
        };
        let ptr = vec.as_mut_ptr().cast::<AbiVmFrame>();
        let len = vec.len();
        let cap = vec.capacity();
        let _ = ManuallyDrop::new(vec);
        h.ptr = ptr;
        h.len = len;
        h.cap = cap;
    }

    /// Owner only. Stamp the current arena bases/seq onto `frame` and push it;
    /// returns `true` when it is the bottom frame (the stack was empty).
    #[inline]
    pub(crate) fn push(&self, mut frame: VmFrame) -> bool {
        crate::threads::safepoint::debug_assert_frame_change_not_parked();
        // SAFETY: owner-thread access (module docs); no reference into
        // `head` outlives this call.
        let h = unsafe { &mut *self.head.get() };
        frame.arena_seq = h.arena_seq;
        frame.stack_obj_base = h.stack_obj_base;
        frame.stack_arr_base = h.stack_arr_base;
        frame.struct_base = h.struct_base;
        frame.transient_base = h.transient_base;
        if h.len == h.cap {
            self.grow();
        }
        let h = unsafe { &mut *self.head.get() };
        let idx = h.len;
        unsafe { h.ptr.cast::<VmFrame>().add(idx).write(frame) };
        let len = idx + 1;
        h.len = len;
        if len == 1 {
            // A new activation chain starts here: this thread owns the stack
            // until it is empty again.
            self.owner.store(thread_token(), Ordering::Relaxed);
            h.depth.store(len, Ordering::Release);
            true
        } else {
            self.debug_assert_owner();
            h.depth.store(len, Ordering::Relaxed);
            false
        }
    }

    /// Owner only. Pop the top frame (`None` when empty).
    #[inline]
    pub(crate) fn pop(&self) -> Option<VmFrame> {
        crate::threads::safepoint::debug_assert_frame_change_not_parked();
        self.debug_assert_owner();
        // SAFETY: owner-thread access.
        let h = unsafe { &mut *self.head.get() };
        if h.len == 0 {
            return None;
        }
        let new_len = h.len - 1;
        let f = unsafe { h.ptr.cast::<VmFrame>().add(new_len).read() };
        h.len = new_len;
        h.depth.store(new_len, Ordering::Relaxed);
        Some(f)
    }

    /// Owner only. Update cached stack-arena lengths and advance `arena_seq`
    /// so inline pops detect that this frame grew a stack arena.
    #[inline]
    pub(crate) fn record_stack_arena_bases(&self, obj: u32, arr: u32) {
        let h = unsafe { &mut *self.head.get() };
        h.stack_obj_base = obj;
        h.stack_arr_base = arr;
        h.arena_seq = h.arena_seq.wrapping_add(1);
    }

    /// Owner only. Update cached struct-arena length and advance `arena_seq`.
    #[inline]
    pub(crate) fn record_struct_arena_base(&self, base: u32) {
        let h = unsafe { &mut *self.head.get() };
        h.struct_base = base;
        h.arena_seq = h.arena_seq.wrapping_add(1);
    }

    /// Owner only. Update cached transient-arena length and advance `arena_seq`.
    #[inline]
    pub(crate) fn record_transient_arena_base(&self, base: u32) {
        let h = unsafe { &mut *self.head.get() };
        h.transient_base = base;
        h.arena_seq = h.arena_seq.wrapping_add(1);
    }

    /// Owner only. Restore cached arena lengths and `arena_seq` after `pop_frame`
    /// truncates all four arenas back to the popped frame's saved bases.
    #[inline]
    pub(crate) fn restore_arena_state(
        &self,
        obj: u32,
        arr: u32,
        struct_base: u32,
        transient_base: u32,
        seq: u32,
    ) {
        let h = unsafe { &mut *self.head.get() };
        h.stack_obj_base = obj;
        h.stack_arr_base = arr;
        h.struct_base = struct_base;
        h.transient_base = transient_base;
        h.arena_seq = seq;
    }

    /// Owner only. Stamp the top frame's code offset (no-op when empty).
    #[inline]
    pub(crate) fn set_top_pc(&self, pc: u32) {
        // SAFETY: owner-thread access.
        if let Some(top) = unsafe { self.as_slice_unchecked() }.last() {
            top.pc.set(pc);
        }
    }

    /// Owner only. Number of frames.
    #[inline]
    pub(crate) fn depth(&self) -> usize {
        // SAFETY: owner-thread access.
        unsafe { &*self.head.get() }.len
    }

    /// Owner only. The register file of frame `idx` (0 = outermost).
    #[cfg(test)]
    #[inline]
    pub(crate) fn regs_at(&self, idx: usize) -> Option<*const Vec<Value>> {
        // SAFETY: owner-thread access; the pointer is copied out.
        unsafe { self.as_slice_unchecked() }
            .get(idx)
            .map(VmFrame::regs_vec_ptr)
    }

    /// Owner only. Raw `(ptr, len)` to the register buffer of frame `idx` (0 = outermost),
    /// supporting both Core `Vec<Value>` and C-ABI `AbiRegBuffer` frames.
    #[inline]
    pub(crate) fn regs_slice_at(&self, idx: usize) -> Option<(*mut Value, usize)> {
        // SAFETY: owner-thread access; the target frame is alive on the call stack.
        unsafe { self.as_slice_unchecked() }
            .get(idx)
            .map(|f| unsafe { f.regs_ptr_len() })
    }

    /// Owner only. Run `f` over the frames, outermost first. `f` must not
    /// push or pop frames on this context (it would move the slice it reads).
    #[inline]
    pub(crate) fn with_frames<R>(&self, f: impl FnOnce(&[VmFrame]) -> R) -> R {
        self.debug_assert_owner();
        // SAFETY: owner-thread access; the borrow ends when `f` returns.
        f(unsafe { self.as_slice_unchecked() })
    }

    /// Read the frames from a thread that may not be the owner.
    ///
    /// # Safety
    ///
    /// The caller is the owner thread, or the owner is parked for the whole
    /// call — the GC root scanners, which run while the collector holds the
    /// stop-the-world pause. The park protocol orders the owner's last push /
    /// pop before the scan and the scan before its next one:
    ///
    /// - a mutator parks with `parked_count.fetch_add(AcqRel)` and only then
    ///   takes the `gc_phase` lock (`park_until_idle`, `native_park_incr` in
    ///   `threads/safepoint.rs`); it never pushes / pops while counted as parked
    ///   (debug-asserted for the native park);
    /// - the collector reads `parked_count` with `Acquire` and switches to
    ///   `Marking` only once every other context is counted (`request_gc_pause`).
    ///   `parked_count` only changes by RMW, so that load synchronizes with
    ///   every park increment before it;
    /// - a parked mutator resumes only after the collector set `Idle` under the
    ///   `gc_phase` lock, and decrements under that lock (`park_until_idle`,
    ///   `native_park_decr`);
    /// - a context cannot register while the phase is `Marking`
    ///   (`VmContext::new_with_core`), so the scanner never meets an unparked
    ///   newcomer.
    ///
    /// `f` must not keep the slice or anything borrowed from it.
    #[inline]
    pub(crate) unsafe fn scan_parked<R>(&self, f: impl FnOnce(&[VmFrame]) -> R) -> R {
        // SAFETY: the caller's contract above.
        f(unsafe { self.as_slice_unchecked() })
    }

    /// Frame count as last published by the owner. Readable from any thread
    /// (including a signal handler); from a non-owner it may be stale.
    #[inline]
    pub(crate) fn published_depth(&self) -> usize {
        unsafe { &*self.head.get() }.depth.load(Ordering::Acquire)
    }

    /// Whether the calling thread owns a non-empty stack. Async-signal-safe.
    #[inline]
    pub(crate) fn owned_by_current_thread(&self) -> bool {
        self.published_depth() > 0 && self.owner.load(Ordering::Relaxed) == thread_token()
    }

    #[inline]
    fn debug_assert_owner(&self) {
        #[cfg(debug_assertions)]
        {
            let depth = unsafe { &*self.head.get() }.depth.load(Ordering::Relaxed);
            let owner = self.owner.load(Ordering::Relaxed);
            debug_assert!(
                depth == 0 || owner == thread_token(),
                "VmContext frame stack touched by a thread other than its owner"
            );
        }
    }
}

/// A process-unique id of the calling thread (see [`crate::pal::thread::current_token`]).
#[inline]
pub(crate) fn thread_token() -> usize {
    crate::pal::thread::current_token()
}

#[cfg(test)]
#[path = "frame_stack_tests.rs"]
mod frame_stack_tests;
