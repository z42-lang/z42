//! 内联缓存（PIC）—— `VCallIc` / `FieldIc` 的槽位布局与查找/安装协议。
//!
//! review.md C4 P2 + C5 P2（jit-polymorphic-ic）：4 槽多态内联缓存。
//! 与「token 解析」是两件事：token 解析是**每函数一次**的冷路径，PIC 是**每次派发**
//! 的热路径。父模块 `resolver` 只负责前者。

use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};
use crate::object::tokens::UNRESOLVED;
use crate::object::FieldLoc;

/// review.md C4 P2 + C5 P2 (jit-polymorphic-ic): 4-slot
/// polymorphic inline cache. `IC_SLOTS` is the lookup window per site.
/// Sites that observe ≤4 receiver types fast-path through linear scan
/// with early exit on `UNRESOLVED`. Sites with > 4 types victimize
/// via round-robin counter — the per-IC `round_robin` AtomicU32 ticks
/// on each install, modulo 4 picks the slot to overwrite.
pub const IC_SLOTS: usize = 4;

/// Single VCall PIC entry — (TypeId, callee `FnId`) packed into **one** atomic.
///
/// P1-2 PR 4: the payload is the callee's `FnId` under the site's module — entry-module
/// functions `0..n` (numerically their `module.functions` index, so merged dispatch is
/// unchanged), lazily loaded functions the ids after that. Read it back with
/// `metadata::dispatch::functions::fn_by_id` / `JitRuntime::fn_of`; it is also the JIT slot id.
///
/// fix-field-ic-publication-race : 拆成两个独立原子量会撕裂，见
/// [`pack`] 上方的说明。承载的 vtable slot 已删——它是死载荷：唯一的消费点
/// `exec::ops::vcall::vcall_ic_hit` 写的是 `let (_slot, fn_id) = …`，
/// JIT 侧共用同一个 `vcall_ic_hit`。留着它就得凑 96 位、没法单原子发布。
#[derive(Debug)]
pub struct VCallIcEntry {
    pub packed: AtomicU64,
}

impl Default for VCallIcEntry {
    fn default() -> Self {
        Self { packed: AtomicU64::new(pack(UNRESOLVED, UNRESOLVED)) }
    }
}

/// Polymorphic inline cache for `VCall` sites. Linear scan through up to
/// `IC_SLOTS` (TypeId, FnId) entries; first matching `type_id`
/// returns the cached dispatch. Sites that see < `IC_SLOTS` types skip
/// remaining slots via the `UNRESOLVED` early-exit sentinel.
///
/// Pre- this was a single (type_id, slot, fn_idx) tuple —
/// mono only; polymorphic sites bounced between the cache and
/// `vtable_index` HashMap. PIC closes that gap for sites with ≤4
/// observed receiver types. Mono fast-path is preserved at zero cost
/// (the scan hits slot 0 in one compare).
///
/// Eviction: on miss past all `IC_SLOTS` filled entries, overwrite the
/// slot indexed by `round_robin.fetch_add(1, Relaxed) % IC_SLOTS`.
/// Round-robin sacrifices recency for the simplicity of a single atomic
/// increment per miss + zero overhead per hit.
///
/// A site whose key is a template (`IFoo<@$mta:0>#Get`: its type arguments are bound from the
/// caller's activation) installs neither a receiver entry nor a field reader — the callee
/// depends on the binding too. Its cell is made with [`VCallIc::for_template_site`] and
/// remembers its dispatches separately, per (receiver type, bound arguments).
#[derive(Debug)]
#[repr(C)]
pub struct VCallIc {
    pub entries:      [VCallIcEntry; IC_SLOTS],
    // Independent of the dispatch entries: one complete (TypeId, FieldLoc) word.
    pub field_reader: FieldIcEntry,
    pub round_robin:  AtomicU32,
    template_site:    bool,
    /// Lazily allocated out-of-line cache for template-key sites (`IFoo<@$mta:0>#Get`).
    template:         AtomicPtr<parking_lot::Mutex<TemplateDispatch>>,
}

const _: () = assert!(core::mem::size_of::<VCallIc>() <= 56);

impl Drop for VCallIc {
    fn drop(&mut self) {
        let ptr = *self.template.get_mut();
        if !ptr.is_null() {
            // SAFETY: allocated via `Box::into_raw` in `template_lock_or_init`; exclusive `&mut self`
            // guarantees no concurrent reader/writer.
            unsafe { drop(Box::from_raw(ptr)) };
        }
    }
}

/// Bindings remembered per template site: `(receiver type, bound arguments, callee FnId)`.
#[derive(Debug, Default)]
struct TemplateDispatch {
    entries: Vec<(u32, Box<[u8]>, usize)>,
    next: usize,
}

/// Bindings remembered per template site.
const TEMPLATE_SLOTS: usize = 8;

impl Default for VCallIc {
    fn default() -> Self {
        Self {
            entries:       std::array::from_fn(|_| VCallIcEntry::default()),
            field_reader:  FieldIcEntry::default(),
            round_robin:   AtomicU32::new(0),
            template_site: false,
            template:      AtomicPtr::new(core::ptr::null_mut()),
        }
    }
}

impl VCallIc {
    /// The cell of a site whose key is a template.
    pub(crate) fn for_template_site() -> Self {
        let mut ic = Self::default();
        ic.template_site = true;
        ic
    }

    /// Whether the site's key is a template, bound from the caller's activation on every call.
    #[inline]
    pub fn is_template_site(&self) -> bool {
        self.template_site
    }

    fn template_lock_or_init(&self) -> &parking_lot::Mutex<TemplateDispatch> {
        let ptr = self.template.load(Ordering::Acquire);
        if !ptr.is_null() {
            // SAFETY: published via Release CAS and kept alive until `VCallIc::drop`.
            return unsafe { &*ptr };
        }
        let fresh = Box::into_raw(Box::new(parking_lot::Mutex::new(TemplateDispatch::default())));
        match self.template.compare_exchange(
            core::ptr::null_mut(),
            fresh,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => unsafe { &*fresh },
            Err(existing) => {
                // SAFETY: `fresh` was never published; `existing` is live until `VCallIc::drop`.
                unsafe {
                    drop(Box::from_raw(fresh));
                    &*existing
                }
            }
        }
    }

    /// The callee remembered for a template-key site: this receiver type, these bound arguments.
    pub(crate) fn template_hit(&self, receiver: u32, bound: &str) -> Option<usize> {
        let ptr = self.template.load(Ordering::Acquire);
        if ptr.is_null() {
            return None;
        }
        // SAFETY: published via Release CAS and kept alive until `VCallIc::drop`.
        let lock = unsafe { &*ptr };
        lock.lock().entries.iter()
            .find(|(r, b, _)| *r == receiver && b.as_ref() == bound.as_bytes())
            .map(|(_, _, id)| *id)
    }

    /// Remember a template-key dispatch. A binding seen again replaces its entry; past
    /// `TEMPLATE_SLOTS` the oldest-chosen one is reused, round-robin like the receiver entries.
    pub(crate) fn template_install(&self, receiver: u32, bound: &str, fn_id: usize) {
        let mut cache = self.template_lock_or_init().lock();
        if let Some((_, _, id)) = cache.entries.iter_mut().find(|(r, b, _)| *r == receiver && b.as_ref() == bound.as_bytes()) {
            *id = fn_id;
            return;
        }
        if cache.entries.len() < TEMPLATE_SLOTS {
            cache.entries.push((receiver, bound.as_bytes().into(), fn_id));
        } else {
            let slot = cache.next;
            cache.next = (slot + 1) % TEMPLATE_SLOTS;
            let (r, key, id) = &mut cache.entries[slot];
            // Keys are only compared for equality. Reuse equal-sized storage without
            // retaining spare capacity or changing the size of a cache entry.
            if key.len() == bound.len() {
                key.copy_from_slice(bound.as_bytes());
            } else {
                *key = bound.as_bytes().into();
            }
            *r = receiver;
            *id = fn_id;
        }
    }
}

/// Single Field PIC entry — (TypeId, [`FieldLoc`]) packed into **one** atomic
/// （理由同 [`VCallIcEntry`]）：高 32 位 TypeId，低 32 位 `offset:16 | width:8 | kind:8`
/// （`FieldLoc::to_bits`）。命中即知单元的字节偏移与种类，不查名字、不走布局。
///
/// JIT 生成码直接读 `entries[0]`（单态内联 IC，`jit::translate::field_ic`）：按
/// [`FIELD_IC_GUARD_MASK`] 取 (TypeId, kind) 与期望值一次比较。空 entry 的 kind 字节是
/// `FieldLoc::KIND_NONE`，与任何真实种类都不等，所以 TypeId 为 `UNRESOLVED` 的接收者也不会误中。
#[derive(Debug)]
#[repr(transparent)]
pub struct FieldIcEntry {
    pub packed: AtomicU64,
}

/// The bits of a packed [`FieldIcEntry`] an inline guard compares: the TypeId and the kind byte.
pub const FIELD_IC_GUARD_MASK: u64 = 0xFFFF_FFFF_0000_00FF;

impl Default for FieldIcEntry {
    fn default() -> Self {
        Self { packed: AtomicU64::new(pack(UNRESOLVED, UNRESOLVED)) }
    }
}

/// Polymorphic inline cache for `FieldGet` / `FieldSet` sites. Mirrors
/// `VCallIc` PIC layout but caches (TypeId, [`FieldLoc`]). See
/// [`VCallIc`] for the linear-scan + round-robin-eviction protocol.
/// `#[repr(C)]`: `entries[0]` sits at offset 0 — the address the JIT's inline guard loads.
#[derive(Debug)]
#[repr(C)]
pub struct FieldIc {
    pub entries:     [FieldIcEntry; IC_SLOTS],
    pub round_robin: AtomicU32,
}

impl Default for FieldIc {
    fn default() -> Self {
        Self {
            entries:     std::array::from_fn(|_| FieldIcEntry::default()),
            round_robin: AtomicU32::new(0),
        }
    }
}

// ── PIC lookup + install helpers (shared interp + JIT) ──────────────────────
//
// **发布协议（fix-field-ic-publication-race）**：每条 entry 是**一个**
// `AtomicU64` —— 高 32 位 TypeId、低 32 位载荷（field slot / FnId）。安装写一次、
// 查找读一次，(TypeId, 载荷) 永远配对，**撕裂在结构上不可能**，因此 `Relaxed` 足够：
// 我们要的不是跨线程的先后顺序，而是"这一对不许拆开"。
//
// 此前是两个独立的 `AtomicU32` + 两次 `Relaxed` 存储，install 注释写着 "write
// type_id LAST"。**这在 ARM 上不构成发布顺序**：读者可以看到新 TypeId 配上还没写入的
// slot（`UNRESOLVED` = `u32::MAX`），`field_value(u32::MAX)` 越界后**静默返回 Null**。
// 旧注释断言这个撕裂"无害、会收敛"——对 `VCallIc` 碰巧成立（`vcall_ic_hit` 有
// `fn_idx == UNRESOLVED` 哨兵回落），对 `FieldIc` 不成立：它把错槽位直接交给调用方，
// 于是多线程首次走到同一字段访问点时静默读错字段。实测 2400 次进程冷启动命中 67 次
// （关掉 PIC 则 0 次），debug 断言 `assert_field_ic_slot` 抓到的形态 100% 是
// `cached at slot 4294967295`。驱逐方向同样会撕裂（先覆盖 slot 再改 TypeId，找旧
// TypeId 的读者会配到新 slot），所以只把 `Relaxed` 换成 `Release`/`Acquire` 不够。

/// (TypeId, 载荷) → 单个 u64。空 entry 是 `pack(UNRESOLVED, UNRESOLVED)`。
#[inline(always)]
const fn pack(type_id: u32, payload: u32) -> u64 {
    ((type_id as u64) << 32) | payload as u64
}

#[inline(always)]
const fn unpack(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

/// PIC lookup for `FieldIc`. Returns the cached cell on hit; `None` on miss
/// (caller resolves through `field_index` + the layout, then `field_ic_install`).
#[inline]
pub(crate) fn field_ic_lookup(ic: &FieldIc, recv_type: u32) -> Option<FieldLoc> {
    use std::sync::atomic::Ordering::Relaxed;
    if recv_type == UNRESOLVED { return None; }
    for entry in &ic.entries {
        let (tid, loc) = unpack(entry.packed.load(Relaxed));
        if tid == recv_type { return Some(FieldLoc::from_bits(loc)); }
        if tid == UNRESOLVED { return None; }  // early exit: rest are empty
    }
    None
}

impl FieldIcEntry {
    /// The scalar coordinate, but only for the receiver type published with it.
    #[inline]
    pub fn reader_location(&self, recv_type: u32) -> Option<FieldLoc> {
        let (type_id, loc) = unpack(self.packed.load(std::sync::atomic::Ordering::Relaxed));
        (type_id != UNRESOLVED && type_id == recv_type).then(|| FieldLoc::from_bits(loc))
    }

    /// Copy a scalar or reference field coordinate from a getter's ordinary FieldGet cache.
    /// The first valid receiver stays the native path. Other types keep using the VCall PIC.
    pub(crate) fn remember_reader(&self, recv_type: u32, getter_ic: &FieldIc) {
        use std::sync::atomic::Ordering::Relaxed;
        let empty = pack(UNRESOLVED, UNRESOLVED);
        if self.packed.load(Relaxed) != empty { return; }
        let Some(loc) = field_ic_lookup(getter_ic, recv_type) else { return };
        if crate::object::prim_cell_width(loc.kind).is_none() && loc.kind != FieldLoc::KIND_REF {
            return;
        }
        let _ = self.packed.compare_exchange(empty, pack(recv_type, loc.to_bits()), Relaxed, Relaxed);
    }
}

/// PIC install for `FieldIc`. Finds the first `UNRESOLVED` slot; if all
/// filled, picks the round-robin victim. Idempotent for the same
/// `(recv_type, loc)` pair (just re-writes the same data).
#[inline]
pub(crate) fn field_ic_install(ic: &FieldIc, recv_type: u32, loc: FieldLoc) {
    use std::sync::atomic::Ordering::Relaxed;
    if recv_type == UNRESOLVED { return; }
    let packed = pack(recv_type, loc.to_bits());
    // First-empty-slot install.
    for entry in &ic.entries {
        let (tid, _) = unpack(entry.packed.load(Relaxed));
        if tid == UNRESOLVED || tid == recv_type {
            entry.packed.store(packed, Relaxed);
            return;
        }
    }
    // All filled — round-robin victim.
    let victim = (ic.round_robin.fetch_add(1, Relaxed) as usize) % IC_SLOTS;
    ic.entries[victim].packed.store(packed, Relaxed);
}

/// PIC lookup for `VCallIc`. Returns `Some(fn_id)` on hit.
///
/// P1-2 PR 4: `Relaxed` is enough for a lazily loaded `FnId` too. The id is only ever
/// dereferenced through `FuncTable::get`, whose Acquire loads (published length, slot
/// pointer) pair with the registration's Release — that is what orders the slot's
/// contents. A reader that sees the id before the registration is visible gets `None`
/// from the table and takes the slow path. Keep `FuncTable::get` Acquire.
#[inline]
pub(crate) fn vcall_ic_lookup(ic: &VCallIc, recv_type: u32) -> Option<u32> {
    use std::sync::atomic::Ordering::Relaxed;
    if recv_type == UNRESOLVED { return None; }
    for entry in &ic.entries {
        let (tid, fn_id) = unpack(entry.packed.load(Relaxed));
        if tid == recv_type { return Some(fn_id); }
        if tid == UNRESOLVED { return None; }
    }
    None
}

/// PIC install for `VCallIc`. Same protocol as [`field_ic_install`].
#[inline]
pub(crate) fn vcall_ic_install(ic: &VCallIc, recv_type: u32, fn_id: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    if recv_type == UNRESOLVED { return; }
    for entry in &ic.entries {
        let (tid, _) = unpack(entry.packed.load(Relaxed));
        if tid == UNRESOLVED || tid == recv_type {
            entry.packed.store(pack(recv_type, fn_id), Relaxed);
            return;
        }
    }
    let victim = (ic.round_robin.fetch_add(1, Relaxed) as usize) % IC_SLOTS;
    ic.entries[victim].packed.store(pack(recv_type, fn_id), Relaxed);
}
// ── ObjNew 站点缓存（P1-2 PR 5）────────────────────────────────────────────

/// One `ObjNew` site's cache: the class descriptor and the constructor, resolved once.
///
/// Both halves are only installed — and only read — when the function runs against the
/// VM's entry module (`FuncTable::is_entry`, every production run; see
/// `exec::ops::obj_new`). That is what lets a lazily loaded class and its ctor cache
/// exactly like an entry-module one: `ctor` holds a `FnId` (same id space as
/// `ResolvedTokens::method_tokens`), not a `module.functions` index.
///
/// - `class`: set after the first resolution that produced a **complete** descriptor
///   (from the module registry or the lazy loader, inheritance merged). Never a fallback
///   descriptor, never one with `base_unmerged` — the loader may still replace those, and
///   holding a clone would block its in-place fixup. `OnceLock::get` is a lock-free
///   Acquire load; racing first resolutions are first-wins and agree.
/// - `ctor`: the constructor's `FnId`, or `UNRESOLVED`. Stored only after the arity check
///   passed (`symres::wrong_arity_exception`), like a `Call` token. Read `Relaxed`; a lazily
///   loaded id is only dereferenced through `FuncTable::get` (Acquire, see [`vcall_ic_lookup`]).
/// - `ctorless`: cache-ctorless-objnew's "no ctor anywhere" mark (see [`ctorless_hit`]).
///
/// Per-allocation work that stays on the hit path on purpose: the ambiguous-type check
/// (one relaxed load while no collision was ever seen), the package / type initializer
/// barriers (relaxed loads once initialised), allocation and generic type arguments.
#[derive(Debug)]
pub struct ObjNewSite {
    pub class:            std::sync::OnceLock<std::sync::Arc<crate::object::TypeDesc>>,
    pub ctor:             AtomicU32,
    pub ctorless:         std::sync::atomic::AtomicUsize,
    /// Barrier epoch at which module + type static initialization was proved settled for this site.
    pub init_ready:       AtomicU32,
    /// Precomputed `(payload: u32, footprint: u24, size_class: u8)` for plain non-generic
    /// heap allocation (`0` = uncached or ineligible, e.g. oversized / generic / inherited zeros).
    pub plain_alloc_meta: AtomicU64,
}

impl ObjNewSite {
    /// Pack `(payload, footprint, size_class)` into a non-zero `u64` (returns `0` if out of range).
    /// Encodes `size_class + 1` in bits 56..64 so a zero-payload class still produces a non-zero word.
    #[inline]
    pub const fn pack_plain_alloc_meta(payload: usize, footprint: usize, size_class: u8) -> u64 {
        if payload > u32::MAX as usize || footprint > 0x00FF_FFFF || size_class == u8::MAX {
            return 0;
        }
        (payload as u64) | ((footprint as u64) << 32) | (((size_class as u64) + 1) << 56)
    }

    /// Unpack a non-zero `plain_alloc_meta` word into `(payload, footprint, size_class)`.
    #[inline]
    pub const fn unpack_plain_alloc_meta(word: u64) -> Option<(usize, usize, u8)> {
        if word == 0 {
            return None;
        }
        let payload = (word & 0xFFFF_FFFF) as usize;
        let footprint = ((word >> 32) & 0x00FF_FFFF) as usize;
        let size_class = ((word >> 56) as u8).wrapping_sub(1);
        Some((payload, footprint, size_class))
    }
}

impl Default for ObjNewSite {
    fn default() -> Self {
        Self {
            class:            std::sync::OnceLock::new(),
            ctor:             AtomicU32::new(UNRESOLVED),
            ctorless:         std::sync::atomic::AtomicUsize::new(0),
            init_ready:       AtomicU32::new(0),
            plain_alloc_meta: AtomicU64::new(0),
        }
    }
}

/// Monotonic count of functions ever registered into a lazy loader's
/// function registry, plus loader install/uninstall. **Process-global on
/// purpose**: it is only ever compared for equality against a value a site
/// recorded earlier, so sharing it across `VmContext`s can only make a cached
/// answer look stale (→ re-resolve), never make a stale answer look fresh.
/// Keeping it out of `LazyLoader` / `VmCore` also keeps their layouts untouched
/// — see the "布局彩票" note in `docs/book/src/dev/benchmarking.md`.
/// Starts at 1 so `0` stays the "never proved" sentinel.
static FN_REGISTRATIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(1);

/// The current registration mark. A site that proved "no constructor" at value
/// `n` may reuse that answer while this still reads `n`.
#[inline]
pub(crate) fn fn_registration_mark() -> usize {
    FN_REGISTRATIONS.load(std::sync::atomic::Ordering::Acquire)
}

/// Bump the mark — every insert into a loader's function registry, and every loader
/// install/uninstall, calls this. An absent ctor can only become present through
/// one of those, so equality of the mark proves the negative answer still holds.
#[inline]
pub(crate) fn note_fn_registration() {
    FN_REGISTRATIONS.fetch_add(1, std::sync::atomic::Ordering::Release);
}

/// `true` when this `ObjNew` site already proved its class has **no constructor**
/// and nothing has been registered into the loader's function registry since.
///
/// `live` is `fn_registration_mark()`. `0` is the never-proved
/// sentinel (the live counter starts at 1), so a fresh slot never hits.
#[inline]
pub(crate) fn ctorless_hit(mark: Option<&std::sync::atomic::AtomicUsize>, live: usize) -> bool {
    match mark {
        Some(slot) => {
            let seen = slot.load(std::sync::atomic::Ordering::Acquire);
            seen != 0 && seen == live
        }
        None => false,
    }
}

/// Record that `ctor_name` resolved nowhere, as of the mark read **before** the
/// resolve. Using the earlier value is deliberate: if a registration raced in
/// during the resolve, the stored mark is already stale and the next visit
/// re-resolves — conservative, never the other way round.
#[inline]
pub(crate) fn ctorless_note(mark: Option<&std::sync::atomic::AtomicUsize>, mark_before: usize) {
    if let Some(slot) = mark {
        slot.store(mark_before, std::sync::atomic::Ordering::Release);
    }
}

// ── PIC correctness tripwires (fix-crosspkg-typeid-collision) ───
//
// Both PICs identify a receiver by a bare `u32` `TypeId`, so they are only sound
// while that id is globally unique (see `tokens::alloc_type_id_block`). It was
// not: `TypeId`s used to restart at 0 per module, nothing renumbered a
// `TypeDesc` crossing a zpkg boundary, and a site that saw two same-id classes
// ran the wrong method / read the wrong field slot — silently, with the damage
// surfacing arbitrarily far from the call site.
//
// These checks make any future regression of that invariant panic *at* the
// mis-dispatch. Debug builds only (`cargo test` carries them); compiled out of
// release, so the hot path is byte-identical to before.

/// Assert a `FieldIc` hit resolved to the cell this receiver really holds under
/// `field_name` (`expected` = what `field_index` + the layout resolve to now).
///
/// 两种已知成因：① 两个不同类型共用一个 `TypeId`（#535 已把 `TypeId` 全局唯一化）；
/// ② **发布竞态**——entry 曾是两个独立的 `Relaxed` 原子量，读者看到新 TypeId 配旧/未写入
/// 的载荷（典型形态 kind `0xff`，即 `UNRESOLVED`）。② 已由 fix-field-ic-publication-race
/// 用单原子打包修掉；这条断言留着守这两条不变量。
#[cfg(debug_assertions)]
pub(crate) fn assert_field_ic_loc(
    td: &crate::object::TypeDesc, field_name: &str, cached: FieldLoc, expected: Option<FieldLoc>,
) {
    if expected == Some(cached) {
        return;
    }
    panic!(
        "FieldIc mis-hit: receiver `{}` (TypeId {}) field `{}` cached as {:?}, \
         but its layout says {:?}. 要么两个类型共用了 TypeId（见 \
         tokens::alloc_type_id_block），要么 PIC entry 的 (TypeId, 载荷) 被拆开发布了 \
         （kind 为 0xff = UNRESOLVED 即是后者）。",
        td.name, td.id.0, field_name, cached, expected
    );
}

#[cfg(not(debug_assertions))]
#[inline(always)]
pub(crate) fn assert_field_ic_loc(
    _td: &crate::object::TypeDesc, _field_name: &str, _cached: FieldLoc, _expected: Option<FieldLoc>,
) {}
