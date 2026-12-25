//! [`VarGcRef`] — the 8-byte, type-erased tagged handle to a variable-length GC block
//! (path-A tagged pointer, same scheme as `ArrRef` in the sibling `arr_ref` module).

use std::alloc::{alloc, handle_alloc_error, Layout};
use std::ptr::NonNull;

use crate::object::header::block::{payload_ptr_of, BlockType, GcBlockHeader, BLOCK_ALIGN, FIRST_GEN};

/// Mask isolating the header address from a tagged handle.
/// On 64-bit targets, the low 48 bits hold the address and the high 16 bits hold the generation.
/// On 32-bit little-endian targets (such as `wasm32`), `VarGcRef` is `#[repr(C, align(8))]` with
/// the 32-bit pointer in the low 32 bits and the generation in the high 32 bits.
#[cfg(target_pointer_width = "64")]
pub const ADDR_BITS: u32 = 48;
#[cfg(target_pointer_width = "64")]
const ADDR_MASK: usize = (1usize << ADDR_BITS) - 1;

#[cfg(all(target_pointer_width = "32", target_endian = "little"))]
pub const ADDR_BITS: u32 = 32;

/// Mask for native/fast-path code: AND a handle's 64-bit `AbiValue` payload with it to get the
/// [`GcBlockHeader`] address.
#[cfg(target_pointer_width = "64")]
pub const HANDLE_ADDR_MASK: u64 = ADDR_MASK as u64;
#[cfg(all(target_pointer_width = "32", target_endian = "little"))]
pub const HANDLE_ADDR_MASK: u64 = 0xFFFF_FFFF;

/// An 8-byte, type-erased handle to a variable-length GC block. The low 48 bits are the
/// [`GcBlockHeader`] address, the high 16 bits the block's generation (the header's whole
/// 16-bit field — odd, the live value; path-A tagged pointer, same scheme as `ArrRef` in
/// the sibling `arr_ref` module). "Type-erased" because a `VarRegion`
/// mixes payload kinds — the block's `type_tag` (not a static `T`) discriminates.
///
/// On 32-bit targets there are no spare high bits, so the generation rides in a separate
/// `u32` field; `#[repr(C, align(8))]` keeps the handle 8 bytes with `ptr` at offset 0 and
/// `generation` at offset 4, matching `to_bits()` on little-endian targets (including `wasm32`).
#[cfg(target_pointer_width = "64")]
#[derive(Clone, Copy)]
pub struct VarGcRef(NonNull<GcBlockHeader>);

#[cfg(not(target_pointer_width = "64"))]
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct VarGcRef {
    ptr: NonNull<GcBlockHeader>,
    generation: u32,
}

// The whole point: one machine word, and `Option<VarGcRef>` stays 8 B via the NonNull niche
// (so a nullable inline reference costs no extra tag byte downstream).
const _: () = assert!(std::mem::size_of::<VarGcRef>() == 8);
const _: () = assert!(std::mem::size_of::<Option<VarGcRef>>() == 8);
#[cfg(not(target_pointer_width = "64"))]
const _: () = assert!(std::mem::offset_of!(VarGcRef, ptr) == 0);
#[cfg(not(target_pointer_width = "64"))]
const _: () = assert!(std::mem::offset_of!(VarGcRef, generation) == 4);

// SAFETY: the block memory is immutable-address + atomically ref-counted-by-GC and lives in
// a `Mutex`-guarded region; a handle is safe to send/share exactly like `ArrRef`.
unsafe impl Send for VarGcRef {}
unsafe impl Sync for VarGcRef {}

impl VarGcRef {
    /// Fold a clean header pointer + generation into the 8-byte handle.
    #[cfg(target_pointer_width = "64")]
    #[inline]
    pub(crate) fn pack(ptr: NonNull<GcBlockHeader>, generation: u16) -> Self {
        let gen16 = generation as usize;
        // strict-provenance `map_addr`: the tag lives only in never-dereferenced high bits,
        // so the result keeps `ptr`'s provenance (Miri-clean).
        let tagged = ptr
            .as_ptr()
            .map_addr(|a| (a & ADDR_MASK) | (gen16 << ADDR_BITS));
        // SAFETY: the low 48 bits come from a valid non-null header pointer → non-zero.
        Self(unsafe { NonNull::new_unchecked(tagged) })
    }

    #[cfg(not(target_pointer_width = "64"))]
    #[inline]
    pub(crate) fn pack(ptr: NonNull<GcBlockHeader>, generation: u16) -> Self {
        Self { ptr, generation: generation as u32 }
    }

    /// The backing header pointer with the tag masked off.
    #[cfg(target_pointer_width = "64")]
    #[inline]
    pub(crate) fn header_ptr(&self) -> NonNull<GcBlockHeader> {
        let clean = self.0.as_ptr().map_addr(|a| a & ADDR_MASK);
        // SAFETY: masking the tag off a valid tagged pointer yields the original non-null
        // header address.
        unsafe { NonNull::new_unchecked(clean) }
    }

    #[cfg(not(target_pointer_width = "64"))]
    #[inline]
    pub(crate) fn header_ptr(&self) -> NonNull<GcBlockHeader> {
        self.ptr
    }

    /// The 16-bit generation snapshot (matches the header's generation while the block lives).
    #[cfg(target_pointer_width = "64")]
    #[inline]
    pub(crate) fn gen16(&self) -> u16 {
        (self.0.as_ptr().addr() >> ADDR_BITS) as u16
    }

    #[cfg(not(target_pointer_width = "64"))]
    #[inline]
    pub(crate) fn gen16(&self) -> u16 {
        self.generation as u16
    }

    /// The block header as a raw pointer (tag masked off, provenance kept) — for keys that must
    /// stay pointers rather than integers (strict provenance).
    #[inline]
    pub(crate) fn header_raw(&self) -> NonNull<u8> {
        self.header_ptr().cast()
    }

    /// The block's stable header address as a `usize` — a heap-identity key (e.g. for the
    /// retention reverse-reference graph or `ptr_eq`-style identity). Masks off the generation
    /// tag; unique per live block for its lifetime.
    #[inline]
    pub fn addr(&self) -> usize {
        self.header_ptr().as_ptr() as usize
    }

    /// 对非移动堆块的稳定地址做 fmix64 混合，让字典选桶的低位也包含地址信息。
    pub(crate) fn identity_hash(&self) -> i64 {
        let mut x = self.addr() as u64;
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^= x >> 33;
        x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        x ^= x >> 33;
        (x & 0x7fff_ffff) as i64
    }

    /// True iff the block is still alive and its generation matches this handle (not
    /// tombstoned/reused): the snapshot is a live (odd) generation, so equality says both. Reads
    /// only the 16-byte header (always chunk-mapped), so it's safe even when the payload was
    /// reused. unify-gc-heap PR-3 safety guard for array/string/closure block access.
    #[inline]
    pub fn is_live(&self) -> bool {
        let ptr = self.header_ptr();
        // SAFETY: header address is chunk-owned + mapped for the region's lifetime.
        let h = unsafe { ptr.as_ref() };
        h.generation() == self.gen16()
    }

    /// Whether the block still carries this handle's generation — the strong-reference guard
    /// (`ObjRef::borrow`). Every tombstone bumps the generation (to an even, dead value), and a
    /// reused slot / re-bumped chunk never hands out an old one again within its epoch (a reused
    /// slot takes the next value, a pooled chunk restarts past every generation it reached), so a
    /// mismatch is exactly "this handle outlived its block". One relaxed load: it is a
    /// use-after-free tripwire, not a synchronization point. Reads only the 16-byte header.
    #[inline(always)]
    pub fn generation_matches(&self) -> bool {
        let ptr = self.header_ptr();
        // SAFETY: header address is chunk-owned + mapped while a strong handle exists.
        let h = unsafe { ptr.as_ref() };
        h.generation.load(std::sync::atomic::Ordering::Relaxed) == self.gen16()
    }

    /// The block's requested payload byte length (from its header). unify-gc-heap PR-3:
    /// used to bounds-check typed slice views against the actual block size (`slice_of`).
    #[inline]
    pub fn payload_size(&self) -> usize {
        // SAFETY: header address is chunk-owned + mapped for the region's lifetime.
        unsafe { self.header_ptr().as_ref() }.size()
    }

    /// M12: make a freshly allocated block visible — its allocation funnel calls this once the
    /// payload is written. A block filled into a reused slot (`holes::fill_hole`) is born with
    /// its dead (even) generation still in the header, because its chunk is already published
    /// and a heap walk on another thread must not see it half-built; storing the handle's live
    /// generation with release ordering pairs with the walkers' acquire load (`is_alive`).
    /// Bump-filled and locked-path blocks are born alive, so for them this is one load.
    #[inline]
    pub fn publish(&self) {
        // SAFETY: the caller just allocated this block and holds its only handle.
        let h = unsafe { self.header_ptr().as_ref() };
        if h.generation.load(std::sync::atomic::Ordering::Relaxed) != self.gen16() {
            h.generation.store(self.gen16(), std::sync::atomic::Ordering::Release);
        }
    }

    /// Mark the pointed-to block (mark phase). Returns `true` if this call won the CAS.
    ///
    /// # Safety
    /// The handle must be live (from a region that still outlives it). Callers in the mark
    /// phase hold the region alive, so this is the mark-phase fast path (no generation check —
    /// a marked-but-stale block is harmless: it'll be swept anyway).
    #[inline]
    pub(crate) fn mark(&self, kind: crate::object::header::marks::MarkKind) -> bool {
        // SAFETY: mark phase holds the region; the header address is valid.
        unsafe { self.header_ptr().as_ref().mark(kind) }
    }

    /// Whether the pointed-to block carries `kind`'s mark (the SATB barrier's filter).
    #[inline]
    pub(crate) fn is_marked(&self, kind: crate::object::header::marks::MarkKind) -> bool {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref().is_marked(kind) }
    }

    /// **fix-primitives-count-as-young **: raise the block's `gen_age` to at least
    /// `age` (never lowers). STW only. See `GcBlockHeader::raise_gen_age_to`.
    #[inline]
    pub fn raise_gen_age_to(&self, age: u8) {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref() }.raise_gen_age_to(age);
    }

    /// **fix-minor-gc-skips-var-region **: generation age of the block behind
    /// this handle. `< PROMOTION_THRESHOLD` = young. Read by `Heap::gen_age_of` so the
    /// minor mark phase can skip old blocks instead of treating every one as young.
    #[inline]
    pub fn gen_age(&self) -> u8 {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref().gen_age() }
    }

    /// Object model R6: set the block's remembered-set bit; `true` iff this call set it (see
    /// `GcBlockHeader::try_set_remembered`).
    #[inline]
    pub(crate) fn try_set_remembered(&self) -> bool {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref() }.try_set_remembered()
    }

    /// Object model R6: clear the block's remembered-set bit (collector, STW).
    #[inline]
    pub(crate) fn clear_remembered(&self) {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref() }.clear_remembered()
    }

    /// Object model R6: whether the block's remembered-set bit is set.
    #[inline]
    pub fn is_remembered(&self) -> bool {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref() }.is_remembered()
    }

    /// Mark this large array block as tracked by the segmented card table.
    #[inline]
    pub(crate) fn set_array_carded(&self) {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref() }.set_array_carded()
    }

    /// Clear this array block's card-table bit (collector, STW).
    #[inline]
    pub(crate) fn clear_array_carded(&self) {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref() }.clear_array_carded()
    }

    /// Whether this array block is tracked by the segmented card table.
    #[inline]
    pub(crate) fn is_array_carded(&self) -> bool {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref() }.is_array_carded()
    }

    /// Object model R6: flag that the heap keeps side-table entries keyed by this block.
    #[inline]
    pub(crate) fn set_side(&self) {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref() }.set_side()
    }

    /// Object model R8: record that this (unpublished) object block's payload ends in a meta
    /// word (`block::OBJ_META_BIT`).
    #[inline]
    pub(crate) fn set_obj_meta(&self) {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref() }.set_obj_meta()
    }

    /// The block's payload kind.
    #[inline]
    pub(crate) fn block_type(&self) -> BlockType {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref() }.block_type()
    }

    /// Mark this (freshly written, not yet shared) string block as all-ASCII.
    #[inline]
    pub(crate) fn set_ascii_str(&self) {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref().set_ascii_str() }
    }

    /// The memoized `GetHashCode` of this string block, if computed before
    /// (`block.rs`'s string hash memo).
    #[inline]
    pub(crate) fn str_hash_memo(&self) -> Option<i64> {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref().str_hash_memo() }
    }

    /// Memoize this string block's `GetHashCode` (`h != 0`).
    #[inline]
    pub(crate) fn memo_str_hash(&self, h: u32) {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref().memo_str_hash(h) }
    }

    /// Whether this string block was marked all-ASCII at creation.
    #[inline]
    pub(crate) fn is_ascii_str(&self) -> bool {
        // SAFETY: the caller holds a live handle; the header address is valid.
        unsafe { self.header_ptr().as_ref().is_ascii_str() }
    }

    /// Identity equality: two handles are equal iff they name the same block *and* generation
    /// (the tagged word covers both on 64-bit).
    #[cfg(target_pointer_width = "64")]
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }

    #[cfg(not(target_pointer_width = "64"))]
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr && self.generation == other.generation
    }

    /// Serialize to raw bits for storing in an object's 8 B reference cell
    /// (`object::value::ref_word`). Exposes provenance, like `ArrRef::to_tagged_bits`.
    /// Never zero, and the low 3 bits are always clear (the header is 8-aligned).
    #[cfg(target_pointer_width = "64")]
    #[inline]
    pub fn to_bits(&self) -> u64 {
        self.0.as_ptr().expose_provenance() as u64
    }

    #[cfg(not(target_pointer_width = "64"))]
    #[inline]
    pub fn to_bits(&self) -> u64 {
        (self.ptr.as_ptr().expose_provenance() as u64) | ((self.generation as u64) << 32)
    }

    /// Reconstruct from [`to_bits`](Self::to_bits). `0` → `None`.
    ///
    /// # Safety
    /// `bits` is `0` or came from `to_bits` on a handle whose region still outlives the result.
    #[cfg(target_pointer_width = "64")]
    #[inline]
    pub unsafe fn from_bits(bits: u64) -> Option<Self> {
        let ptr = std::ptr::with_exposed_provenance_mut::<GcBlockHeader>(bits as usize);
        NonNull::new(ptr).map(Self)
    }

    #[cfg(not(target_pointer_width = "64"))]
    #[inline]
    pub unsafe fn from_bits(bits: u64) -> Option<Self> {
        let ptr = std::ptr::with_exposed_provenance_mut::<GcBlockHeader>((bits & 0xFFFF_FFFF) as usize);
        NonNull::new(ptr).map(|ptr| Self { ptr, generation: (bits >> 32) as u32 })
    }

    /// Raw payload bytes (shared). Returns `None` if the handle is stale/dead.
    ///
    /// # Safety
    /// The backing region must outlive the returned slice; the caller holds the region
    /// (typically via the heap mutex) for the borrow's duration.
    pub unsafe fn payload(&self) -> Option<&[u8]> {
        let ptr = self.header_ptr();
        // Read the guard metadata through a short-lived shared ref over the header only.
        // SAFETY: caller guarantees the region outlives the borrow.
        let (len, gen) = {
            let header = unsafe { ptr.as_ref() };
            (header.size(), header.generation())
        };
        if gen != self.gen16() {
            return None;
        }
        // Derive the payload pointer from the raw header pointer (whole-allocation provenance).
        // SAFETY: `len` initialized bytes at DATA_OFFSET, immutable for the borrow.
        let data = unsafe { payload_ptr_of(ptr) };
        unsafe { Some(std::slice::from_raw_parts(data, len)) }
    }

    /// Raw payload bytes (exclusive). Returns `None` if stale/dead.
    ///
    /// # Safety
    /// Same as [`payload`](Self::payload); additionally the caller must hold exclusive access
    /// to the region (the heap mutex) so no other handle aliases these bytes.
    pub unsafe fn payload_mut(&self) -> Option<&mut [u8]> {
        let ptr = self.header_ptr();
        // SAFETY: caller guarantees exclusive region access for the borrow.
        let (len, gen) = {
            let header = unsafe { ptr.as_ref() };
            (header.size(), header.generation())
        };
        if gen != self.gen16() {
            return None;
        }
        // Derive the payload pointer from the raw header pointer (whole-allocation provenance),
        // NOT through the shared ref above (which is dropped) — that would be OOB under SB.
        // SAFETY: exclusive access + valid `len`-byte payload region.
        let data = unsafe { payload_ptr_of(ptr) };
        unsafe { Some(std::slice::from_raw_parts_mut(data, len)) }
    }

    /// Typed payload pointer `*mut T`, derived from the raw header pointer (whole-allocation
    /// provenance, D8). Does **not** check the generation guard — callers that already hold a
    /// live handle (mark/trace/access under the heap lock) use this for `T`-typed access when
    /// the block payload stores exactly one `T` (e.g. `ClosureData`). The payload was allocated
    /// with `size >= size_of::<T>()` and 8-aligned (`DATA_OFFSET = 16`, T's align ≤ 8).
    ///
    /// # Safety
    /// The block must be live and store a valid `T` at its payload; the region must outlive the
    /// pointer's use. For construction, write through this pointer *before* any typed read.
    #[inline]
    pub unsafe fn payload_as_ptr<T>(&self) -> *mut T {
        // SAFETY: whole-allocation provenance from the raw header; T fits the block payload.
        unsafe { payload_ptr_of(self.header_ptr()).cast::<T>() }
    }

    /// Test-only: allocate a **standalone, leaked** block holding one `T` (never in any
    /// `VarRegion`, never swept/freed). For unit tests that need a `Value::Closure`-style handle
    /// without wiring a heap. The intentional leak is fine for the tests that use it (they never
    /// run under Miri's leak checker — the Miri gate is `gc::var_region`).
    /// Test-only: allocate a **standalone, leaked**, zero-initialized block of `payload`
    /// bytes (never in any `VarRegion`, never swept/freed). For unit tests that need an
    /// array block without wiring a heap. Callers write
    /// the payload through `payload_as_ptr` before reading. Same intentional-leak contract as
    /// [`leak_for_test`](Self::leak_for_test) (never run under Miri's leak checker).
    /// Allocate a **standalone, leaked** block of `payload` zero-initialized bytes,
    /// owned by no `VarRegion` (never marked/swept/freed). Backs the ambient-heap-less
    /// fallback of `Str::new` (unify-gc-heap PR-4): unit tests without a VM and any
    /// mock heap with no variable-length region. The leak is acceptable there — such
    /// contexts are process-scoped or short-lived (a test binary) and allocate a
    /// bounded set. **Production execution always has an active ambient heap**, so
    /// this path is never taken on a hot path. Callers write the payload through
    /// [`payload_as_ptr`](Self::payload_as_ptr) before reading it back.
    fn standalone_layout(payload: usize) -> Layout {
        let total = GcBlockHeader::DATA_OFFSET.saturating_add(payload).max(BLOCK_ALIGN);
        let size = (total + BLOCK_ALIGN - 1) & !(BLOCK_ALIGN - 1);
        Layout::from_size_align(size, BLOCK_ALIGN).expect("leak block layout")
    }

    pub(crate) fn alloc_leaked(payload: usize, block_type: BlockType) -> Self {
        let layout = Self::standalone_layout(payload);
        // SAFETY: non-zero layout (size >= BLOCK_ALIGN); leaked (never freed).
        let raw = unsafe { alloc(layout) };
        let header = NonNull::new(raw as *mut GcBlockHeader).unwrap_or_else(|| handle_alloc_error(layout));
        // SAFETY: fresh 8-aligned allocation large enough for the header + `payload` bytes.
        unsafe {
            header.as_ptr().write(GcBlockHeader::fresh(FIRST_GEN, payload, block_type));
            std::ptr::write_bytes(payload_ptr_of(header), 0, payload);
        }
        VarGcRef::pack(header, FIRST_GEN)
    }

    #[cfg(test)]
    pub(crate) fn leak_block_for_test(payload: usize, block_type: BlockType) -> Self {
        Self::alloc_leaked(payload, block_type)
    }

    #[cfg(test)]
    pub(crate) fn leak_for_test<T>(value: T, block_type: BlockType) -> Self {
        let payload = std::mem::size_of::<T>();
        let layout = Self::standalone_layout(payload);
        // SAFETY: non-zero layout; leaked (never freed) — acceptable for test fixtures.
        let raw = unsafe { alloc(layout) };
        let header = NonNull::new(raw as *mut GcBlockHeader).unwrap_or_else(|| handle_alloc_error(layout));
        // SAFETY: fresh 8-aligned allocation large enough for the header + one `T`.
        unsafe {
            header.as_ptr().write(GcBlockHeader::fresh(FIRST_GEN, payload, block_type));
            payload_ptr_of(header).cast::<T>().write(value);
        }
        VarGcRef::pack(header, FIRST_GEN)
    }
}

impl std::fmt::Debug for VarGcRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VarGcRef")
            .field("addr", &self.header_ptr().as_ptr())
            .field("gen16", &self.gen16())
            .finish()
    }
}
