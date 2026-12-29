//! Per-string character-metadata cache (perf-str-char-index).
//!
//! `Std.String.Length` (Unicode scalar count) and `CharAt(i)` are O(n) / O(i)
//! on a UTF-8 string — counting / walking chars from the start. The z42c lexer
//! scans its source with `while (pos < src.Length) { ... src.CharAt(pos) ... }`,
//! which turns lexing into **O(n²)** (a `Length` and a `CharAt` per character).
//! We can't change the (byte-identical) compiler source, so the VM must make
//! these O(1).
//!
//! Design: a small thread-local cache keyed by string **identity** (data
//! pointer). For each distinct string we compute, once:
//!   - `char_len`  — the Unicode scalar count (what `Length` returns);
//!   - `ascii`     — whether every byte is < 0x80 (then char index == byte index);
//!   - `offsets`   — built on an interior lookup in a non-ASCII string. Each offset
//!                   makes subsequent `CharAt(i)` calls O(1) instead of O(i).
//!
//! Soundness (unify-gc-heap PR-4): strings are GC blocks now, so a cache entry's
//! held `Str` clone is **not** a GC root — the block can be swept (its slot bumped
//! + reused by another string) while the entry lingers. A stale entry would share
//! the reused slot's address and falsely "hit". So a hit requires **both** the
//! identity pointer match **and** [`VarGcRef::is_live`] (the cached handle's
//! generation still matching the slot): a swept-and-reused slot fails the
//! generation check ⇒ treated as a miss ⇒ recomputed for the current string.
//! Immutable strings + generation-guarded identity ⇒ the cached metadata always
//! matches the queried string's content. (Leaked test/no-heap strings have a fixed
//! generation and are never swept, so they always pass the check.)
//!
//! Cross-heap soundness (fix-wasm-string-ops): the generation guard above only
//! distinguishes slot reuse **within one heap** (the region bumps the generation at
//! every tombstone). It does **not** cover reuse **across heaps**: this cache is a
//! plain `thread_local`, so it outlives any single [`VmContext`]/heap. When a VM is
//! torn down its [`VarRegion`] returns its chunk memory to the system allocator, and
//! the next VM on the same thread can re-allocate a block at the exact same address
//! with generation **0** (a fresh bump-allocated slot). A stale gen-0 entry from the
//! dead heap would then pass both `data_ptr == key` and `is_live` — a false hit that
//! returns the WRONG string's metadata (observed on wasm32, where linear-memory
//! addresses recycle densely and deterministically: e.g. `"".Length == 13`). The fix
//! is to scope the cache to a single heap's address space via the per-heap monotonic
//! epoch ([`crate::gc::ambient::current_heap_epoch`]): entries are computed under one
//! epoch, and the whole cache is dropped the moment execution switches to a different
//! epoch. Because the epoch is never reused, a recycled address in a *new* heap can
//! never be mistaken for a live entry from the *old* one.
//!
//! Freed-chunk soundness (D7): `is_live` reads the cached block's header, which is only
//! sound while that memory is still the region's. Blocks in bump chunks qualify — a bump
//! chunk is pooled when it empties, never handed back while the region lives. An oversized
//! block (> 64 KB, `Z42_GC_LOH_BYTES`) does not: it sits alone in a dedicated chunk that the
//! collection `dealloc`s the moment the block dies, and whatever malloc puts at that address
//! next (another oversized block, the first block of a fresh bump chunk) is born at
//! `FIRST_GEN` — the dead string's generation — so the stale entry would pass both checks and
//! return the dead string's char count and offsets (wrong `Length`, `CharAt` slicing at a
//! non-boundary). So an entry whose block may be in a dedicated chunk records that chunk's `(chunk, epoch)` stamp — the identity
//! weak references use; the epoch moves when the chunk is freed — and every lookup compares the
//! process-wide dedicated-free count (one load). Both come from the heap layer through
//! [`crate::gc::ambient::cache_scope`], the one ambient entry this cache uses. When the
//! count moved since the last lookup, each stamped entry is re-checked against its chunk under
//! the region lock and dropped if the chunk was freed — before anything reads its header.
//! Bump-chunk entries are never re-checked, and a free elsewhere costs a dedicated entry one
//! lock, not a recompute.
//!
//! The cache only changes *speed*, never the returned value — byte-identical
//! output is preserved.
//!
//! Strings marked all-ASCII when their block was written (`Str::is_known_ascii`, a
//! header bit set by the heap's string allocators) skip the cache entirely: char
//! index == byte index and the char count is the byte length. The cache is only
//! consulted for non-ASCII strings and for strings created by a path that does not
//! set the bit.

use std::cell::{Cell, RefCell};
use crate::object::Str;

/// Scalar interval between cached byte-offset checkpoints (`64` scalars per `u32` = `64×` less
/// memory than storing one `u32` per character, while keeping random access bounded to ≤ 63
/// UTF-8 lead-byte steps and sequential access O(1) via the inline cursor).
const CHECKPOINT_SHIFT: usize = 6;
const CHECKPOINT_STRIDE: usize = 1 << CHECKPOINT_SHIFT;
const CHECKPOINT_MASK: usize = CHECKPOINT_STRIDE - 1;

struct StrMeta {
    /// Non-root handle for the identity key and the bytes used by `CharAt`.
    s:           Str,
    char_len:    usize,
    ascii:       bool,
    /// `Some` for non-ASCII strings that have needed interior indexing: stores the byte offset of
    /// every 64th Unicode scalar (`k * 64 -> checkpoints[k]`). ASCII strings index bytes directly.
    offsets:     Option<Box<[u32]>>,
    /// Inline 1-entry sequential cursor `(scalar_index, byte_offset)` accelerating forward scans
    /// (`while (pos < s.Length) s.CharAt(pos++)`) without touching the checkpoint slice.
    cursor_char: usize,
    cursor_byte: usize,
    /// D7: `Some((chunk, epoch))` when `s` may sit in a dedicated chunk, whose memory goes back
    /// to the allocator when `s` dies — see the module's freed-chunk note. `None` for a block in
    /// a bump chunk (or in no chunk at all), whose header stays readable.
    chunk:       Option<(u32, u32)>,
}

// Small N-way cache. The lexer hammers a single source string (→ ~100% hit on
// one slot); a handful of slots covers brief interleaving with other strings
// (identifiers, etc.) without unbounded memory. LRU via move-to-front.
const CACHE_CAP: usize = 8;

thread_local! {
    static CACHE: RefCell<Vec<StrMeta>> = const { RefCell::new(Vec::new()) };
    /// **fix-wasm-string-ops**: the heap epoch under which `CACHE`'s entries were computed. On
    /// a mismatch with the current epoch (a heap switch — a new VM on this thread), the whole
    /// cache is dropped, because a torn-down heap's block addresses get recycled and a fresh
    /// gen-0 block at a recycled address would otherwise false-hit a stale gen-0 entry.
    /// Paired with **D7**'s dedicated-chunk free count (`CacheScope::dedicated_frees`) at
    /// the last lookup: when that moves, every entry stamped with a chunk is re-checked before
    /// reuse. One cell, so the lookup pays one TLS access for both.
    static LAST_EPOCH: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

#[inline]
fn data_ptr(s: &Str) -> *const u8 {
    s.as_ptr()
}

const EDGE: usize = 4;

/// Build a 64-bit mask whose bit `k` is `1` iff `chunk[k]` is a UTF-8 scalar lead byte (`(b as i8) >= -0x40`).
#[cfg(target_arch = "x86_64")]
#[inline]
fn utf8_lead_mask_64(chunk: &[u8; 64]) -> u64 {
    use core::arch::x86_64::{
        __m128i, _mm_cmpgt_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
    };
    // SAFETY: SSE2 is guaranteed by the x86_64 baseline ABI; `_mm_loadu_si128` supports unaligned
    // loads across the 64 initialized bytes of `chunk`.
    unsafe {
        let thresh = _mm_set1_epi8(-64);
        let p = chunk.as_ptr().cast::<__m128i>();
        let m0 = (_mm_movemask_epi8(_mm_cmpgt_epi8(thresh, _mm_loadu_si128(p))) as u32) as u64;
        let m1 =
            (_mm_movemask_epi8(_mm_cmpgt_epi8(thresh, _mm_loadu_si128(p.add(1)))) as u32) as u64;
        let m2 =
            (_mm_movemask_epi8(_mm_cmpgt_epi8(thresh, _mm_loadu_si128(p.add(2)))) as u32) as u64;
        let m3 =
            (_mm_movemask_epi8(_mm_cmpgt_epi8(thresh, _mm_loadu_si128(p.add(3)))) as u32) as u64;
        !(m0 | (m1 << 16) | (m2 << 32) | (m3 << 48))
    }
}

/// Portable SWAR 64-byte UTF-8 lead-byte bitmask (`8 × u64`, carry-free bit gather, zero branches).
#[cfg(any(test, not(target_arch = "x86_64")))]
#[inline]
fn utf8_lead_mask_64_swar(chunk: &[u8; 64]) -> u64 {
    #[inline(always)]
    fn word_mask(bytes: &[u8]) -> u64 {
        let mut arr = [0u8; 8];
        arr.copy_from_slice(bytes);
        let w = u64::from_le_bytes(arr);
        let leads = ((!w | (w << 1)) & 0x8080_8080_8080_8080) >> 7;
        leads.wrapping_mul(0x0102_0408_1020_4080) >> 56
    }
    word_mask(&chunk[0..8])
        | (word_mask(&chunk[8..16]) << 8)
        | (word_mask(&chunk[16..24]) << 16)
        | (word_mask(&chunk[24..32]) << 24)
        | (word_mask(&chunk[32..40]) << 32)
        | (word_mask(&chunk[40..48]) << 40)
        | (word_mask(&chunk[48..56]) << 48)
        | (word_mask(&chunk[56..64]) << 56)
}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
fn utf8_lead_mask_64(chunk: &[u8; 64]) -> u64 {
    utf8_lead_mask_64_swar(chunk)
}

/// Return the bit index (`0..64`) of the 0-indexed `k`-th set bit in `mask` (`k < mask.count_ones()`).
#[inline]
fn select_nth_set_bit(mask: u64, mut k: u32) -> usize {
    let mut pos = 0usize;
    let mut m = mask;
    let c32 = (m as u32).count_ones();
    if k >= c32 {
        k -= c32;
        pos += 32;
        m >>= 32;
    }
    let c16 = (m as u16).count_ones();
    if k >= c16 {
        k -= c16;
        pos += 16;
        m >>= 16;
    }
    let c8 = (m as u8).count_ones();
    if k >= c8 {
        k -= c8;
        pos += 8;
        m >>= 8;
    }
    while k > 0 {
        m &= m - 1;
        k -= 1;
    }
    pos + (m.trailing_zeros() as usize)
}

/// Advance `steps` UTF-8 scalar values forward in `bytes` starting at valid scalar boundary `byte_pos`.
#[inline]
fn advance_utf8_scalars(bytes: &[u8], mut byte_pos: usize, mut steps: usize) -> usize {
    let len = bytes.len();
    if steps == 0 || byte_pos >= len {
        return byte_pos.min(len);
    }
    if steps < 4 {
        while steps > 0 && byte_pos < len {
            let b = bytes[byte_pos];
            let width = 1 + usize::from(b >= 0xC0) + usize::from(b >= 0xE0) + usize::from(b >= 0xF0);
            byte_pos += width;
            steps -= 1;
        }
        return byte_pos.min(len);
    }
    let mut rest = &bytes[byte_pos..];
    while let Some((chunk, next)) = rest.split_first_chunk::<64>() {
        let mask = utf8_lead_mask_64(chunk);
        let count = mask.count_ones() as usize;
        if count > steps {
            return byte_pos + select_nth_set_bit(mask, steps as u32);
        }
        steps -= count;
        byte_pos += 64;
        rest = next;
    }
    for (off, &b) in rest.iter().enumerate() {
        if (b as i8) >= -0x40 {
            if steps == 0 {
                return byte_pos + off;
            }
            steps -= 1;
        }
    }
    len
}

/// Build the 64-scalar byte-offset checkpoint table for a non-empty UTF-8 slice in 64-byte chunks.
fn build_checkpoints(bytes: &[u8], char_len: usize) -> Box<[u32]> {
    let cp_count = char_len.div_ceil(CHECKPOINT_STRIDE);
    let mut checkpoints = Vec::with_capacity(cp_count);
    if char_len == 0 {
        return checkpoints.into_boxed_slice();
    }
    checkpoints.push(0);
    let mut to_skip = CHECKPOINT_STRIDE;
    let mut base = 0usize;
    let mut rest = bytes;
    while let Some((chunk, next)) = rest.split_first_chunk::<64>() {
        let mask = utf8_lead_mask_64(chunk);
        let count = mask.count_ones() as usize;
        if count > to_skip {
            let bit = select_nth_set_bit(mask, to_skip as u32);
            checkpoints.push((base + bit) as u32);
            to_skip = CHECKPOINT_STRIDE - (count - to_skip);
        } else {
            to_skip -= count;
        }
        base += 64;
        rest = next;
    }
    for (off, &b) in rest.iter().enumerate() {
        if (b as i8) >= -0x40 {
            if to_skip == 0 {
                checkpoints.push((base + off) as u32);
                to_skip = CHECKPOINT_STRIDE;
            }
            to_skip -= 1;
        }
    }
    checkpoints.into_boxed_slice()
}

/// Count UTF-8 scalars (and optionally build 64-scalar checkpoints in the same single pass).
fn scan_meta(s: &Str, interior_hint: Option<usize>) -> (usize, bool, Option<Box<[u32]>>) {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return (0, true, None);
    }
    if let Some(target) = interior_hint.filter(|&idx| idx >= EDGE && bytes.len() > EDGE * 2) {
        let mut checkpoints = Vec::with_capacity(bytes.len().div_ceil(CHECKPOINT_STRIDE));
        checkpoints.push(0);
        let mut char_len = 0usize;
        let mut to_skip = CHECKPOINT_STRIDE;
        let mut base = 0usize;
        let mut rest = bytes;
        while let Some((chunk, next)) = rest.split_first_chunk::<64>() {
            let mask = utf8_lead_mask_64(chunk);
            let count = mask.count_ones() as usize;
            char_len += count;
            if count > to_skip {
                let bit = select_nth_set_bit(mask, to_skip as u32);
                checkpoints.push((base + bit) as u32);
                to_skip = CHECKPOINT_STRIDE - (count - to_skip);
            } else {
                to_skip -= count;
            }
            base += 64;
            rest = next;
        }
        for (off, &b) in rest.iter().enumerate() {
            if (b as i8) >= -0x40 {
                char_len += 1;
                if to_skip == 0 {
                    checkpoints.push((base + off) as u32);
                    to_skip = CHECKPOINT_STRIDE;
                }
                to_skip -= 1;
            }
        }
        let ascii = char_len == bytes.len();
        let keep = !ascii && target < char_len && (char_len - 1 - target) >= EDGE;
        return (
            char_len,
            ascii,
            keep.then(|| checkpoints.into_boxed_slice()),
        );
    }

    let ascii = bytes.is_ascii();
    let char_len = if ascii { bytes.len() } else { s.chars().count() };
    (char_len, ascii, None)
}

impl StrMeta {
    /// The caller checks the scalar boundary against `char_len`. When a string
    /// is read only near its ends, avoid allocating checkpoints altogether.
    #[inline]
    fn byte_offset(&mut self, i: usize) -> usize {
        if i == self.char_len { return self.s.len(); }
        if self.ascii { return i; }
        if let Some(checkpoints) = &self.offsets {
            if i == self.cursor_char {
                return self.cursor_byte;
            }
            let cp_idx = i >> CHECKPOINT_SHIFT;
            let cp_char = cp_idx << CHECKPOINT_SHIFT;
            let (start_char, start_byte) =
                if i > self.cursor_char && self.cursor_char >= cp_char {
                    (self.cursor_char, self.cursor_byte)
                } else {
                    (cp_char, checkpoints[cp_idx] as usize)
                };
            let byte = advance_utf8_scalars(self.s.as_bytes(), start_byte, i - start_char);
            self.cursor_char = i;
            self.cursor_byte = byte;
            return byte;
        }
        self.uncached_offset(i)
    }

    fn uncached_offset(&mut self, i: usize) -> usize {
        if i < EDGE {
            return advance_utf8_scalars(self.s.as_bytes(), 0, i);
        }
        let from_back = self.char_len - 1 - i;
        if from_back < EDGE {
            return self
                .s
                .char_indices()
                .nth_back(from_back)
                .map_or(self.s.len(), |(b, _)| b);
        }
        let bytes = self.s.as_bytes();
        let checkpoints = build_checkpoints(bytes, self.char_len);
        let cp_idx = i >> CHECKPOINT_SHIFT;
        let byte = advance_utf8_scalars(bytes, checkpoints[cp_idx] as usize, i & CHECKPOINT_MASK);
        self.offsets = Some(checkpoints);
        self.cursor_char = i;
        self.cursor_byte = byte;
        byte
    }
}

fn compute(s: &Str, chunk: Option<(u32, u32)>, interior_hint: Option<usize>) -> StrMeta {
    let (char_len, ascii, offsets) = scan_meta(s, interior_hint);
    StrMeta {
        s: s.clone(),
        char_len,
        ascii,
        offsets,
        cursor_char: 0,
        cursor_byte: 0,
        chunk,
    }
}

/// D7: drop every entry whose dedicated chunk was freed since it was stamped — its header
/// address may now be unmapped, or hold a different block at the same generation. Called only
/// when the dedicated-free count moved; reads no header.
fn drop_entries_in_freed_chunks(cache: &mut Vec<StrMeta>, unchanged: impl Fn(u32, u32) -> bool) {
    cache.retain(|e| e.chunk.is_none_or(|(chunk, epoch)| unchanged(chunk, epoch)));
}

/// Run `f` against `s`'s cached metadata, computing + caching on first sight.
fn with_meta_hint<R>(s: &Str, interior_hint: Option<usize>, f: impl FnOnce(&mut StrMeta) -> R) -> R {
    let scope = crate::gc::ambient::cache_scope();
    let (epoch, frees) = (scope.epoch, scope.dedicated_frees);
    CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let (last_epoch, last_frees) = LAST_EPOCH.with(|le| le.replace((epoch, frees)));
        if last_epoch != epoch {
            cache.clear();
        } else if last_frees != frees {
            drop_entries_in_freed_chunks(&mut cache, |chunk, ep| scope.chunk_unchanged(chunk, ep));
        }
        let key = data_ptr(s);
        if let Some(pos) = cache.iter().position(|e| data_ptr(&e.s) == key && e.s.var_ref().is_live()) {
            if pos != 0 {
                cache[..=pos].rotate_right(1);
            }
            return f(&mut cache[0]);
        }
        let meta = compute(s, scope.dedicated_chunk_stamp(s), interior_hint);
        if cache.len() == CACHE_CAP {
            cache.pop();
        }
        cache.insert(0, meta);
        f(&mut cache[0])
    })
}

#[cfg(test)]
fn with_meta<R>(s: &Str, f: impl FnOnce(&mut StrMeta) -> R) -> R {
    with_meta_hint(s, None, f)
}

/// O(1) (amortised) Unicode scalar count — backs `Std.String.Length`.
pub fn char_len(s: &Str) -> usize {
    if s.is_known_ascii() { return s.len(); }
    with_meta_hint(s, None, |m| m.char_len)
}

/// Byte range `[b0, b1)` of the character range `[start, start+len)`; `None` when the
/// range is out of bounds. ASCII strings map 1:1; non-ASCII use the cached offsets table.
/// perf-stdlib-hot-paths: backs `Std.String.Substring` (one slice copy instead of a
/// per-character `CharAt` loop).
pub fn byte_range(s: &Str, start: usize, len: usize) -> Option<(usize, usize)> {
    if s.is_known_ascii() {
        let end = start.checked_add(len)?;
        return (end <= s.len()).then_some((start, end));
    }
    let hint = (start >= EDGE).then_some(start);
    with_meta_hint(s, hint, |m| {
        let end = start.checked_add(len)?;
        if end > m.char_len { return None; }
        let b0 = m.byte_offset(start);
        Some((b0, if len == 0 { b0 } else { m.byte_offset(end) }))
    })
}

/// O(1) (amortised) char at scalar index `i` — backs `Std.String.CharAt`.
/// Returns `None` when `i >= char_len`.
pub fn char_at(s: &Str, i: usize) -> Option<char> {
    if s.is_known_ascii() { return s.as_bytes().get(i).map(|&b| b as char); }
    with_meta_hint(s, (i >= EDGE).then_some(i), |m| {
        if i >= m.char_len { return None; }
        let start = m.byte_offset(i);
        m.s[start..].chars().next()
    })
}

#[cfg(test)]
#[path = "str_meta_tests.rs"]
mod str_meta_tests;
