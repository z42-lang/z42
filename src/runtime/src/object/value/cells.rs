//! Atomic cell views over heap memory (object model R1–R4).
//!
//! Every mutable cell on the heap — an object field, a struct leaf, an array element — is at most
//! 8 B and is read and written with one same-width atomic access: primitives `Relaxed` at their
//! natural width, reference words `Release` stores / `Acquire` loads. The view here is the
//! only place those accesses are spelled out; an object's field area (`ScriptObject::cells`), an array's elements
//! and heap-resident struct blobs all go through them.
//!
//! [`Cells`] is the view: loads and stores alike take `&self` (object model R4 removed the
//! per-object lock, so no access to heap cells ever needs an exclusive borrow). Bulk copies
//! ([`Cells::copy_out`] / [`Cells::copy_in`] / [`Cells::copy_prims`]) are atomic too — never a
//! plain `memcpy` over memory another thread may be writing.
//!
//! Every access is bounds-checked against the view's length, so a malformed layout cannot reach
//! memory outside the block; the compiler aligns every leaf to its own width, which the debug
//! build asserts.

use std::marker::PhantomData;
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};

use crate::object::Value;

/// Atomic view (loads and stores) of `len` bytes at an 8-aligned base.
#[derive(Clone, Copy)]
pub(crate) struct Cells<'a> {
    base: *mut u8,
    len: usize,
    _owner: PhantomData<&'a [u8]>,
}

impl<'a> Cells<'a> {
    /// # Safety
    /// `base..base + len` is valid, 8-aligned memory for `'a`, and every concurrent access to it
    /// during `'a` is an atomic access through a view like this one.
    #[inline(always)]
    pub(crate) unsafe fn from_raw(base: *mut u8, len: usize) -> Self {
        debug_assert!(len == 0 || base as usize % 8 == 0, "cell view base {base:p} is not 8-aligned");
        Self { base, len, _owner: PhantomData }
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub(crate) fn base_ptr(&self) -> *const u8 {
        self.base
    }

    #[inline(always)]
    fn at(&self, off: usize, width: usize) -> Option<*mut u8> {
        if off.checked_add(width)? > self.len {
            return None;
        }
        debug_assert_eq!(off % width, 0, "cell at {off} is not {width}-aligned");
        // SAFETY: in bounds of the view (checked above).
        Some(unsafe { self.base.add(off) })
    }

    /// Load the 8 B word at `off` (`0` when out of bounds).
    #[inline(always)]
    pub(crate) fn load_word(&self, off: usize, ord: Ordering) -> u64 {
        match self.at(off, 8) {
            // SAFETY: aligned, in bounds, only ever accessed atomically (view contract).
            Some(p) => unsafe { AtomicU64::from_ptr(p.cast()) }.load(ord),
            None => 0,
        }
    }

    /// Acquire-load the 8 B reference word at `off` (`0` = `null` when out of bounds).
    #[inline(always)]
    pub(crate) fn load_ref_word(&self, off: usize) -> u64 {
        self.load_word(off, Ordering::Acquire)
    }

    /// The tag word (acquire) and then the payload word (relaxed) of a type-parameter cell; the
    /// payload is meaningful only when the tag word says so (`tparam_cell`). `(0, 0)` = `null`
    /// when out of bounds.
    #[inline(always)]
    pub(crate) fn load_tparam(&self, w0: usize, w1: usize) -> (u64, u64) {
        match (self.at(w0, 8), self.at(w1, 8)) {
            // SAFETY: see `load_word`.
            (Some(p0), Some(p1)) => unsafe {
                let tag = AtomicU64::from_ptr(p0.cast()).load(Ordering::Acquire);
                (tag, AtomicU64::from_ptr(p1.cast()).load(Ordering::Relaxed))
            },
            _ => (0, 0),
        }
    }

    /// Relaxed-load the raw bits of the `w`-byte primitive cell at `off`.
    /// Misaligned cells (`Pack = 1/2/4` or `[FieldOffset]`) fall back to naturally aligned atomic chunks.
    #[inline(always)]
    pub(crate) fn load_bits(&self, off: usize, w: usize) -> Option<u64> {
        if !matches!(w, 1 | 2 | 4 | 8) || off.checked_add(w)? > self.len {
            return None;
        }
        if off % w != 0 {
            let mut buf = [0u8; 8];
            if !self.copy_out(off, &mut buf[low_bytes(w)]) {
                return None;
            }
            return Some(u64::from_ne_bytes(buf));
        }
        let p = self.at(off, w)?;
        // SAFETY: aligned + in bounds (`at`), view contract.
        unsafe {
            Some(match w {
                1 => AtomicU8::from_ptr(p).load(Ordering::Relaxed) as u64,
                2 => AtomicU16::from_ptr(p.cast()).load(Ordering::Relaxed) as u64,
                4 => AtomicU32::from_ptr(p.cast()).load(Ordering::Relaxed) as u64,
                8 => AtomicU64::from_ptr(p.cast()).load(Ordering::Relaxed),
                _ => return None,
            })
        }
    }

    /// Borrow 4-byte-aligned primitive cells as relaxed-atomic `AtomicU32`s (`char[]` / `int[]`).
    #[inline]
    pub(crate) fn as_atomic_u32s(&self) -> &'a [AtomicU32] {
        let count = self.len / 4;
        if count == 0 {
            return &[];
        }
        debug_assert_eq!(self.base as usize % core::mem::align_of::<AtomicU32>(), 0);
        // SAFETY: `self.base` is 8-aligned (view contract) and valid for `count * 4 <= self.len`
        // bytes for `'a`; every concurrent access to primitive cells uses relaxed atomics.
        unsafe { core::slice::from_raw_parts(self.base.cast::<AtomicU32>(), count) }
    }

    /// Copy `dst.len()` bytes starting at `off` out of the view (whole-blob snapshots: a boxed
    /// struct, an inline struct's primitive bytes, a `byte[]` handed to FFI). `false` when out of
    /// bounds.
    ///
    /// The copy is a sequence of relaxed atomic loads, each the widest of 8 / 4 / 2 / 1 bytes that
    /// the current position's alignment and the remaining length allow ([`chunk_width`]). Every
    /// cell is naturally aligned and at most 8 B wide, so a chunk never splits a cell: each cell in
    /// the snapshot is one complete value some writer stored, never half of two. (A chunk may
    /// cover several narrower cells at once — a mixed-width access, single-copy atomic on every
    /// target the VM runs on, like the JIT's plain-width inline accesses.) 8 B chunks are
    /// `Acquire` loads: a chunk may be a reference word, and a copy that carries it on (an array
    /// clone) must see the referent's construction like any other reader of that word.
    #[inline]
    pub(crate) fn copy_out(&self, off: usize, dst: &mut [u8]) -> bool {
        if off.checked_add(dst.len()).is_none_or(|end| end > self.len) {
            return false;
        }
        let mut k = 0usize;
        while k < dst.len() {
            let w = chunk_width(self.base as usize + off + k, dst.len() - k);
            // SAFETY: in bounds (checked above), aligned to `w` (`chunk_width`); view contract.
            let bits = unsafe { load_raw(self.base.add(off + k), w, Ordering::Acquire) };
            dst[k..k + w].copy_from_slice(&bits.to_ne_bytes()[low_bytes(w)]);
            k += w;
        }
        true
    }

    /// Copy `src` into the view at `off` — **primitive bytes only** (a reference word written this
    /// way would bypass the SATB barrier). Relaxed atomic stores chunked like [`Self::copy_out`].
    /// `false` when out of bounds.
    #[inline]
    pub(crate) fn copy_in(&self, off: usize, src: &[u8]) -> bool {
        if src.len() < 32 { return self.copy_in_chunks(off, src); }
        self.copy_in_bulk(off, src)
    }

    // Keep bulk setup out of callers that only copy a small field or struct gap.
    #[inline(never)]
    fn copy_in_bulk(&self, off: usize, src: &[u8]) -> bool {
        if off.checked_add(src.len()).is_none_or(|end| end > self.len) {
            return false;
        }
        let leading = ((8 - off % 8) % 8).min(src.len());
        if !self.copy_in_chunks(off, &src[..leading]) { return false; }
        let mut k = leading;
        while src.len() - k >= 32 {
            for lane in 0..4 {
                let index = k + lane * 8;
                // SAFETY: the checked range contains all four words. The destination
                // is now 8-aligned; each store has exactly the old chunk's width and
                // ordering. Source bytes are borrowed immutable Rust memory.
                unsafe {
                    let bits = std::ptr::read_unaligned(src.as_ptr().add(index).cast::<u64>());
                    store_raw(self.base.add(off + index), 8, bits);
                }
            }
            k += 32;
        }
        self.copy_in_chunks(off + k, &src[k..])
    }

    #[inline]
    fn copy_in_chunks(&self, off: usize, src: &[u8]) -> bool {
        if off.checked_add(src.len()).is_none_or(|end| end > self.len) {
            return false;
        }
        let mut k = 0usize;
        while k < src.len() {
            let w = chunk_width(self.base as usize + off + k, src.len() - k);
            let mut buf = [0u8; 8];
            buf[low_bytes(w)].copy_from_slice(&src[k..k + w]);
            // SAFETY: in bounds (checked above), aligned to `w` (`chunk_width`); view contract.
            unsafe { store_raw(self.base.add(off + k), w, u64::from_ne_bytes(buf)) };
            k += w;
        }
        true
    }

    /// Zero primitive bytes with the same aligned atomic chunks as copy_in.
    /// The caller must clear any live reference words through the SATB barrier
    /// before covering their storage with this operation.
    #[inline]
    pub(crate) fn clear_bytes(&self, off: usize, len: usize) -> bool {
        if off.checked_add(len).is_none_or(|end| end > self.len) { return false; }
        if len == 0 { return true; }
        if off % 8 == 0 && len % 8 == 0 {
            // SAFETY: the complete primitive span is checked above. The view
            // and offset are 8-aligned, so these are exactly the chunks that
            // the general loop would select, with the same relaxed stores.
            unsafe { clear_raw::<8>(self.base.add(off), len / 8); }
            return true;
        }
        let mut k = 0;
        while k < len {
            let w = chunk_width(self.base as usize + off + k, len - k);
            // SAFETY: checked span, naturally aligned chunk, primitive bytes only.
            unsafe { store_raw(self.base.add(off + k), w, 0); }
            k += w;
        }
        true
    }

    /// Zero the same primitive gap in a checked sequence of equal-sized blobs.
    /// Width selection is shared by all rows when their gaps are word-aligned.
    pub(crate) fn clear_strided_bytes(&self, off: usize, count: usize, stride: usize, len: usize) -> bool {
        if count == 0 { return true; }
        if (count - 1).checked_mul(stride).and_then(|last| off.checked_add(last))
            .and_then(|last| last.checked_add(len)).is_none_or(|end| end > self.len)
        {
            return false;
        }
        if len == 0 { return true; }
        if stride == len && matches!(len, 1 | 2 | 4) && off % len == 0 {
            // Each row already clears as one naturally aligned cell.
            return self.clear_prims(off / len, count, len);
        }
        if off % 8 == 0 && stride % 8 == 0 && len % 8 == 0 {
            if stride == len {
                // SAFETY: adjacent rows form one checked span of aligned
                // words. Flattening retains the same relaxed stores in order.
                unsafe { clear_raw::<8>(self.base.add(off), count * (len / 8)); }
                return true;
            }
            if len == 8 {
                for row in 0..count {
                    // SAFETY: the last row's end was checked and each row is 8-aligned.
                    unsafe { store_raw(self.base.add(off + row * stride), 8, 0); }
                }
                return true;
            }
            for row in 0..count {
                // SAFETY: the last row's end was checked; every row and chunk
                // is aligned. These are the same relaxed chunks as clear_bytes.
                unsafe { clear_raw::<8>(self.base.add(off + row * stride), len / 8); }
            }
        } else if stride == len && len >= 12 && len % 8 == 4 && off % 4 == 0 {
            let mut row = off;
            for _ in 0..count {
                // SAFETY: the entire range is checked above. Each row starts at
                // an aligned 4-byte or 8-byte boundary. Clear the 4-byte fringe
                // on the same side as clear_bytes, and keep the aligned middle.
                unsafe {
                    let start = self.base.add(row);
                    if row % 8 == 0 {
                        clear_raw::<8>(start, len / 8);
                        store_raw(start.add(len - 4), 4, 0);
                    } else {
                        store_raw(start, 4, 0);
                        clear_raw::<8>(start.add(4), len / 8);
                    }
                }
                row += len;
            }
        } else {
            for row in 0..count {
                if !self.clear_bytes(off + row * stride, len) { return false; }
            }
        }
        true
    }

    /// Zero a checked range of uniform primitive cells. Every store retains the
    /// element's width and relaxed ordering; invalid ranges write nothing.
    #[inline]
    pub(crate) fn clear_prims(&self, index: usize, n: usize, w: usize) -> bool {
        if !matches!(w, 1 | 2 | 4 | 8)
            || index.checked_add(n).and_then(|end| end.checked_mul(w))
                .is_none_or(|end| end > self.len)
        {
            return false;
        }
        if n == 0 { return true; }
        // SAFETY: the complete range was checked, and the 8-aligned view plus
        // index*w aligns every cell to its width. Specialize before the loop.
        unsafe {
            let base = self.base.add(index * w);
            match w {
                1 => clear_raw::<1>(base, n),
                2 => clear_raw::<2>(base, n),
                4 => clear_raw::<4>(base, n),
                _ => clear_raw::<8>(base, n),
            }
        }
        true
    }

    fn word_range(&self, index: usize, n: usize) -> Option<&[AtomicU64]> {
        const WIDTH: usize = std::mem::size_of::<AtomicU64>();
        if index.checked_add(n)?.checked_mul(WIDTH)? > self.len { return None; }
        if n == 0 { return Some(&[]); }
        // SAFETY: the base is aligned, both ends are checked and the view
        // borrows these atomic words for no longer than the backing cells.
        Some(unsafe {
            std::slice::from_raw_parts(self.base.add(index * WIDTH).cast::<AtomicU64>(), n)
        })
    }

    /// Mixed rows with word-sized gaps can use one pass outside marking.
    /// Do not pass primitive bits to the reference deletion barrier, even
    /// if another heap starts marking concurrently. This loop cannot park.
    pub(crate) fn try_clear_unmarked_words(&self, index: usize, n: usize) -> bool {
        if crate::gc::satb::marking_any() { return false; }
        let Some(words) = self.word_range(index, n) else { return false };
        for word in words {
            word.store(0, Ordering::Release);
        }
        true
    }

    /// Clear a checked range of contiguous reference cells. The decoder reads the
    /// replaced words while marking and does not enter a safepoint inside the range.
    pub(crate) fn clear_ref_words(&self, index: usize, n: usize, decode: impl Fn(u64) -> Value) -> bool {
        let Some(words) = self.word_range(index, n) else { return false };
        Self::zero_ref_words(words, decode);
        true
    }

    /// Clear the reference words in element and layout order.
    ///
    /// # Safety
    /// Each `base + row * stride + offset` must be an aligned reference word
    /// fully inside this view. `decode` must not enter a safepoint.
    pub(crate) unsafe fn clear_strided_ref_words(&self, base: usize, count: usize, stride: usize,
        ref_offsets: &[u32], decode: impl Fn(u64) -> Value) {
        if count == 0 || ref_offsets.is_empty() { return; }
        let word_at = |offset| {
            // SAFETY: each slot passed to this closure is in bounds and aligned by the caller.
            unsafe { AtomicU64::from_ptr(self.base.add(offset).cast()) }
        };
        if let &[offset] = ref_offsets {
            let start = base + offset as usize;
            Self::zero_ref_words((0..count).map(|row| word_at(start + row * stride)), decode);
            return;
        }
        let words = (0..count).flat_map(|row| {
            let start = base + row * stride;
            ref_offsets.iter().map(move |&offset| word_at(start + offset as usize))
        });
        Self::zero_ref_words(words, decode);
    }

    fn zero_ref_words<'w>(words: impl IntoIterator<Item = &'w AtomicU64>, decode: impl Fn(u64) -> Value) {
        // The owning heap starts marking only at a safepoint pause. The loop
        // cannot park, so a mark cannot begin for these cells partway through it.
        if crate::gc::satb::marking_any() {
            Self::clear_during_mark(words, decode);
        } else {
            for word in words {
                word.store(0, Ordering::Release);
            }
        }
    }

    /// Keep the scratch space off the unmarked path. The decoder receives
    /// only the reference words returned by the swaps, never primitive gaps.
    #[cold]
    #[inline(never)]
    fn clear_during_mark<'w>(words: impl IntoIterator<Item = &'w AtomicU64>, decode: impl Fn(u64) -> Value) {
        let mut batch = [Value::Null; 32];
        let mut used = 0;
        for word in words {
            // A null cell is already clear at this acquire load. A later
            // concurrent store may win, just as it could after a swap. Never
            // decode the probe: only the swap tells us which edge we removed.
            if word.load(Ordering::Acquire) == 0 { continue; }
            let old = word.swap(0, Ordering::AcqRel);
            if old == 0 { continue; }
            batch[used] = decode(old);
            used += 1;
            if used == batch.len() {
                crate::gc::satb::record_overwrite_all(&batch);
                used = 0;
            }
        }
        if used != 0 { crate::gc::satb::record_overwrite_all(&batch[..used]); }
    }

    /// Element-wise move of `n` packed `w`-byte primitives from `src` (element `si` on) into this
    /// view (element `di` on): one relaxed load and one relaxed store of exactly the element width
    /// per element, so no element is ever torn. `src` may be this very view (overlapping ranges
    /// copy in the direction that reads every source element before overwriting it — `memmove`).
    /// `false` (nothing copied) when either range is out of bounds or `w` is not a cell width.
    pub(crate) fn copy_prims(&self, di: usize, src: &Cells, si: usize, n: usize, w: usize) -> bool {
        if !matches!(w, 1 | 2 | 4 | 8) {
            return false;
        }
        let fits = |c: &Cells, i: usize| i.checked_add(n).and_then(|e| e.checked_mul(w)).is_some_and(|end| end <= c.len);
        if !fits(self, di) || !fits(src, si) {
            return false;
        }
        if n == 0 { return true; }
        let backwards = std::ptr::eq(self.base, src.base) && di > si;
        // SAFETY: both complete ranges were checked. Each view is 8-aligned,
        // and the starting offsets are multiples of the selected cell width.
        unsafe {
            let dst = self.base.add(di * w);
            let from = src.base.add(si * w);
            let total_bytes = n * w;
            if w < 8 && total_bytes >= 8 && (((dst as usize) | (from as usize)) & 7) == 0 {
                let words = total_bytes >> 3;
                let word_bytes = words << 3;
                let tail_elems = (total_bytes & 7) / w;
                if backwards {
                    if tail_elems != 0 {
                        let td = dst.add(word_bytes);
                        let tf = from.add(word_bytes);
                        match w {
                            1 => copy_raw::<1>(td, tf, tail_elems, true),
                            2 => copy_raw::<2>(td, tf, tail_elems, true),
                            _ => copy_raw::<4>(td, tf, tail_elems, true),
                        }
                    }
                    copy_raw::<8>(dst, from, words, true);
                } else {
                    copy_raw::<8>(dst, from, words, false);
                    if tail_elems != 0 {
                        let td = dst.add(word_bytes);
                        let tf = from.add(word_bytes);
                        match w {
                            1 => copy_raw::<1>(td, tf, tail_elems, false),
                            2 => copy_raw::<2>(td, tf, tail_elems, false),
                            _ => copy_raw::<4>(td, tf, tail_elems, false),
                        }
                    }
                }
            } else {
                match w {
                    1 => copy_raw::<1>(dst, from, n, backwards),
                    2 => copy_raw::<2>(dst, from, n, backwards),
                    4 => copy_raw::<4>(dst, from, n, backwards),
                    _ => copy_raw::<8>(dst, from, n, backwards),
                }
            }
        }
        true
    }

    /// Relaxed-load the primitive leaf at `off` (width `w`, `ty::TAG_*` `kind`).
    #[inline(always)]
    pub(crate) fn load_prim(&self, off: usize, w: usize, kind: u8) -> anyhow::Result<Value> {
        match self.load_bits(off, w) {
            Some(bits) => Ok(crate::object::prim_from_bits(kind, bits)),
            None => anyhow::bail!("cell read out of bounds (off={off}, w={w}, len={})", self.len),
        }
    }
}

/// Stores (relaxed for primitives, release / swap for reference words, CAS for type-parameter
/// tag words). All `&self`: concurrent writers race cell by cell, never tear a cell.
impl<'a> Cells<'a> {
    /// Store the 8 B word at `off` (no-op when out of bounds).
    #[inline(always)]
    pub(crate) fn store_word(&self, off: usize, w: u64, ord: Ordering) {
        if let Some(p) = self.at(off, 8) {
            // SAFETY: see `Cells::load_word`.
            unsafe { AtomicU64::from_ptr(p.cast()) }.store(w, ord);
        }
    }

    /// Swap the 8 B word at `off` (`AcqRel`), returning the word it replaced (`0` when out of
    /// bounds).
    #[inline(always)]
    pub(crate) fn swap_word(&self, off: usize, w: u64) -> u64 {
        self.swap_word_ordered(off, w, Ordering::AcqRel)
    }

    /// Swap the 8 B word at `off` with explicit `ord`, returning the word it replaced.
    #[inline(always)]
    pub(crate) fn swap_word_ordered(&self, off: usize, w: u64, ord: Ordering) -> u64 {
        match self.at(off, 8) {
            // SAFETY: see `Cells::load_word`.
            Some(p) => unsafe { AtomicU64::from_ptr(p.cast()) }.swap(w, ord),
            None => 0,
        }
    }

    /// Compare-and-swap the 8 B word at `off` from `cur` to `new` (`AcqRel` / `Acquire`):
    /// `Err(actual)` when the word was not `cur`. Out of bounds it is a no-op that reports
    /// success, so a caller's retry loop always terminates.
    #[inline(always)]
    pub(crate) fn cas_word(&self, off: usize, cur: u64, new: u64) -> Result<u64, u64> {
        self.cas_word_ordered(off, cur, new, Ordering::AcqRel, Ordering::Acquire)
    }

    /// Compare-and-swap the 8 B word at `off` with explicit `(success, failure)` orderings.
    #[inline(always)]
    pub(crate) fn cas_word_ordered(
        &self,
        off: usize,
        cur: u64,
        new: u64,
        success: Ordering,
        failure: Ordering,
    ) -> Result<u64, u64> {
        let Some(p) = self.at(off, 8) else { return Ok(cur) };
        // SAFETY: see `Cells::load_word`.
        unsafe { AtomicU64::from_ptr(p.cast()) }.compare_exchange(cur, new, success, failure)
    }

    /// Release-store the 8 B reference word at `off`. While a major mark is running the store is
    /// a `swap` and returns the word it replaced (the SATB barrier must record the true old value
    /// even under racing writers); otherwise it is a plain release store and returns `0` — there
    /// is nothing to record.
    #[inline(always)]
    pub(crate) fn store_ref_word(&self, off: usize, w: u64) -> u64 {
        if crate::gc::satb::marking_any() {
            return self.swap_word(off, w);
        }
        self.store_word(off, w, Ordering::Release);
        0
    }

    /// Fast-path store into a type-parameter cell: when the tag word is `tag`, relaxed-store
    /// `bits` into the payload word and return `true`; otherwise touch nothing.
    #[inline(always)]
    pub(crate) fn store_tparam_payload_if(&self, w0: usize, w1: usize, tag: u64, bits: u64) -> bool {
        if self.load_word(w0, Ordering::Relaxed) != tag || self.at(w1, 8).is_none() {
            return false;
        }
        self.store_word(w1, bits, Ordering::Relaxed);
        true
    }

    /// Relaxed-store raw `bits` into the `w`-byte primitive cell at `off`; `false` when out of
    /// bounds or `w` is not a cell width. Misaligned cells use naturally aligned atomic chunks.
    #[inline(always)]
    pub(crate) fn store_bits(&self, off: usize, w: usize, bits: u64) -> bool {
        if !matches!(w, 1 | 2 | 4 | 8) || off.checked_add(w).is_none_or(|end| end > self.len) {
            return false;
        }
        if off % w != 0 {
            let buf = bits.to_ne_bytes();
            return self.copy_in_chunks(off, &buf[low_bytes(w)]);
        }
        let Some(p) = self.at(off, w) else { return false };
        // SAFETY: aligned + in bounds (`at`), view contract.
        unsafe {
            match w {
                1 => AtomicU8::from_ptr(p).store(bits as u8, Ordering::Relaxed),
                2 => AtomicU16::from_ptr(p.cast()).store(bits as u16, Ordering::Relaxed),
                4 => AtomicU32::from_ptr(p.cast()).store(bits as u32, Ordering::Relaxed),
                8 => AtomicU64::from_ptr(p.cast()).store(bits, Ordering::Relaxed),
                _ => return false,
            }
        }
        true
    }

    /// Relaxed-store `v` into the primitive leaf at `off`. Rejects a value that does not fit the
    /// leaf's kind (e.g. `null` into an `int`), like `encode_prim`.
    #[inline(always)]
    pub(crate) fn store_prim(&self, off: usize, w: usize, kind: u8, v: &Value) -> anyhow::Result<()> {
        let bits = crate::object::prim_to_bits(kind, v)?;
        if !self.store_bits(off, w, bits) {
            anyhow::bail!("cell write out of bounds (off={off}, w={w}, len={})", self.len);
        }
        Ok(())
    }
}

/// The widest cell width (8 / 4 / 2 / 1) that address `addr` is aligned to and that fits in
/// `remaining` bytes — the chunk a bulk copy moves in one atomic access without splitting a
/// naturally aligned cell.
#[inline(always)]
fn chunk_width(addr: usize, remaining: usize) -> usize {
    let mut w = 8usize;
    while w > 1 && (addr % w != 0 || w > remaining) {
        w /= 2;
    }
    w
}

/// Where the low `w` bytes of a `u64` sit in its native-endian byte image.
#[inline(always)]
fn low_bytes(w: usize) -> std::ops::Range<usize> {
    if cfg!(target_endian = "big") { 8 - w..8 } else { 0..w }
}

/// Load the `w`-byte cell at `p` (zero-extended): relaxed below 8 B, `wide` (relaxed or acquire)
/// for an 8 B cell.
///
/// # Safety
/// `p` is valid for `w` bytes, aligned to `w`, and only ever accessed atomically.
#[inline(always)]
unsafe fn load_raw(p: *mut u8, w: usize, wide: Ordering) -> u64 {
    // SAFETY: forwarded contract.
    unsafe {
        match w {
            1 => AtomicU8::from_ptr(p).load(Ordering::Relaxed) as u64,
            2 => AtomicU16::from_ptr(p.cast()).load(Ordering::Relaxed) as u64,
            4 => AtomicU32::from_ptr(p.cast()).load(Ordering::Relaxed) as u64,
            _ => AtomicU64::from_ptr(p.cast()).load(wide),
        }
    }
}

/// Relaxed-store the low `w` bytes of `bits` into the `w`-byte cell at `p`.
///
/// # Safety
/// As [`load_raw`].
#[inline(always)]
unsafe fn store_raw(p: *mut u8, w: usize, bits: u64) {
    // SAFETY: forwarded contract.
    unsafe {
        match w {
            1 => AtomicU8::from_ptr(p).store(bits as u8, Ordering::Relaxed),
            2 => AtomicU16::from_ptr(p.cast()).store(bits as u16, Ordering::Relaxed),
            4 => AtomicU32::from_ptr(p.cast()).store(bits as u32, Ordering::Relaxed),
            _ => AtomicU64::from_ptr(p.cast()).store(bits, Ordering::Relaxed),
        }
    }
}

/// # Safety
/// base covers n initialized, WIDTH-aligned primitive cells; WIDTH is a supported
/// cell width. All concurrent access obeys the Cells atomic contract.
#[inline(always)]
unsafe fn clear_raw<const WIDTH: usize>(base: *mut u8, n: usize) {
    for index in 0..n {
        // SAFETY: the caller validated the entire span and its alignment.
        unsafe { store_raw(base.add(index * WIDTH), WIDTH, 0); }
    }
}

/// # Safety
/// Both pointers cover n initialized, WIDTH-aligned primitive cells. WIDTH is
/// supported; concurrent access obeys the Cells contract. For an overlapping
/// range in the same view, backwards selects the memmove direction.
#[inline(always)]
unsafe fn copy_raw<const WIDTH: usize>(dst: *mut u8, src: *mut u8, n: usize, backwards: bool) {
    let copy = |index| unsafe {
        let bits = load_raw(src.add(index * WIDTH), WIDTH, Ordering::Relaxed);
        store_raw(dst.add(index * WIDTH), WIDTH, bits);
    };
    if backwards {
        for index in (0..n).rev() { copy(index); }
    } else {
        for index in 0..n { copy(index); }
    }
}

#[cfg(test)]
#[path = "cells_tests.rs"]
mod cells_tests;
