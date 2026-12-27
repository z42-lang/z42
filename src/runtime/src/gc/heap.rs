//! Concrete heap state, identity and GC concern modules.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

use crate::object::{ArrRef, ArrayObject, ObjRef, ScriptObject, Value, VarGcRef, WeakArrRef, WeakObjRef};
use crate::object::header::BlockType;
use super::var_region::VarRegion;
use super::side_bits;
use super::types::{
    AllocSamplerFn, GcHandleKind, GcObserver, HeapStats, ObserverId, RootHandle,
};

// ── Handle table（reorganize-gc-stdlib）─────────────────────────

/// One slot in [`HandleSlab`]. Strong slots store cloneable references that
/// anchor their target across collection; weak slots store a `Weak<...>` that
/// silently nulls out when the target drops elsewhere.
///
/// `Strong(Atomic)` covers `AllocStrong` for atomic values (`I64` / `Str` / ...)
/// — not Rc-backed, so we just hold the cloned `Value`. `AllocWeak` rejects
/// atomic values at the `handle_alloc` layer (returns slot 0).
#[derive(Clone)]
enum HandleEntry {
    StrongObject(ObjRef),
    StrongArray(ArrRef),
    /// Atomic Value clone (I64 / F64 / Str / Bool / Char / FuncRef / ...).
    /// Strong-only — AllocWeak on atomics rejects at the alloc layer.
    StrongAtomic(Value),
    /// Object model R6 / R9: upgraded by the heap (`Heap::upgrade_weak_object` /
    /// `upgrade_weak_array`), which reads the chunk epoch the reference recorded.
    WeakObject(WeakObjRef),
    WeakArray(WeakArrRef),
}

impl HandleEntry {
    fn kind(&self) -> GcHandleKind {
        match self {
            HandleEntry::StrongObject(_)
            | HandleEntry::StrongArray(_)
            | HandleEntry::StrongAtomic(_) => GcHandleKind::Strong,
            HandleEntry::WeakObject(_) | HandleEntry::WeakArray(_) => GcHandleKind::Weak,
        }
    }

    /// Read the slot's current target; weak slots return None once collected. `heap` upgrades
    /// a weak object reference (it needs the variable-length region — call without `inner`
    /// held).
    fn target(&self, heap: &Heap) -> Option<Value> {
        match self {
            HandleEntry::StrongObject(g) => Some(Value::Object(*g)),
            HandleEntry::StrongArray(g)  => Some(Value::Array(*g)),
            HandleEntry::StrongAtomic(v) => Some(v.clone()),
            HandleEntry::WeakObject(w)   => heap.upgrade_weak_object(w).map(Value::Object),
            HandleEntry::WeakArray(w)    => heap.upgrade_weak_array(w).map(Value::Array),
        }
    }
}

/// Reusable handle slots. Slot zero is the unallocated sentinel.
#[derive(Default)]
struct HandleSlab {
    entries:      Vec<Option<HandleEntry>>,
    free_list:    Vec<u64>,
    strong_slots: Vec<u64>,
    // One bit per nonempty slot word beyond word zero. Small slabs only
    // need the first slot word and allocate no summary.
    strong_words: Vec<u64>,
    strong_count: usize,
}

impl HandleSlab {
    fn alloc(&mut self, entry: HandleEntry) -> u64 {
        // Lazy-init: reserve index 0 as the unallocated sentinel on first use.
        if self.entries.is_empty() {
            self.entries.push(None);
        }
        let strong = matches!(entry.kind(), GcHandleKind::Strong);
        let slot = if let Some(slot) = self.free_list.pop() {
            self.entries[slot as usize] = Some(entry);
            slot
        } else {
            let slot = self.entries.len() as u64;
            self.entries.push(Some(entry));
            slot
        };
        if strong {
            self.strong_count += 1;
            let index = slot as usize;
            let words = (index >> 6) + 1;
            if self.strong_slots.len() < words {
                self.strong_slots.resize(words, 0);
            }
            let word = index >> 6;
            if word != 0 && self.strong_slots[word] == 0 {
                let required = (word >> 6) + 1;
                if self.strong_words.len() < required {
                    self.strong_words.resize(required, 0);
                }
                side_bits::set(&mut self.strong_words, word);
            }
            side_bits::set(&mut self.strong_slots, index);
        }
        slot
    }

    /// Visit mark roots in slot order. Only occupied strong slots have a bit.
    fn for_each_strong_target(&self, mut visit: impl FnMut(&Value)) {
        if self.strong_count == 0 { return; }
        let mut target = |index: usize| match &self.entries[index] {
            Some(HandleEntry::StrongObject(g)) => visit(&Value::Object(*g)),
            Some(HandleEntry::StrongArray(g)) => visit(&Value::Array(*g)),
            Some(HandleEntry::StrongAtomic(v)) => visit(v),
            _ => unreachable!("strong handle bitmap contains a non-strong slot"),
        };
        // When there is at least one handle per word on average, a second
        // lookup per occupied word is unlikely to pay for itself.
        if self.strong_count >= self.strong_slots.len() {
            side_bits::for_each(&self.strong_slots, target);
            return;
        }
        side_bits::for_each(&self.strong_slots[..1], &mut target);
        side_bits::for_each(&self.strong_words, |word| {
            side_bits::for_each(&self.strong_slots[word..=word], |bit| target(word * 64 + bit));
        });
    }

    fn get(&self, slot: u64) -> Option<&HandleEntry> {
        self.entries.get(slot as usize).and_then(|e| e.as_ref())
    }

    fn free(&mut self, slot: u64) {
        if slot == 0 { return; }
        let idx = slot as usize;
        if idx >= self.entries.len() { return; }
        if let Some(entry) = self.entries[idx].take() {
            if matches!(entry.kind(), GcHandleKind::Strong) {
                self.strong_count -= 1;
                side_bits::clear(&mut self.strong_slots, idx);
                let word = idx >> 6;
                if word != 0 && self.strong_slots[word] == 0 {
                    side_bits::clear(&mut self.strong_words, word);
                }
            }
            self.free_list.push(slot);
        }
    }
}

// ── Internal state ───────────────────────────────────────────────────────────

/// Per-buffer retention limit for empty root snapshots and grey stacks, in Value slots.
const MAX_IDLE_VALUE_SLOTS: usize = 256 * 1024 / std::mem::size_of::<Value>();

#[derive(Default)]
struct RcHeapInner {
    stats:             HeapStats,
    roots:             HashMap<RootHandle, Value>,
    root_scratch: Vec<Value>,
    /// 每个 frame 的 pin 列表，用于 leave_frame 时整批 unpin。
    frame_pins:        Vec<Vec<RootHandle>>,
    observers:         Vec<(ObserverId, Arc<dyn GcObserver>)>,
    alloc_sampler:     Option<AllocSamplerFn>,
    pause_count:       u32,
    next_root_id:      u64,
    next_observer_id:  u64,
    /// 防止 NearHeapLimit 事件刷屏（Phase 3d 后 collect_cycles 完成且使用降到
    /// 阈值以下时会自动 reset，下次跨阈值能再发事件）。
    near_limit_warned: bool,
    /// The authoritative liveness store is `Heap.region_var` (every object, array, string
    /// and closure is one of its blocks); sweep and iteration walk it directly.
    /// **Phase 3d**: 上次 auto-collect 触发时的 `used_bytes`，用于 throttle
    /// 自动 collect —— 仅当当前 used 距上次增长 >= 10% limit 才再次自动触发。
    last_auto_collect_used: u64,
    /// add-gc-runtime-knobs : `stats.reclaimed_bytes` as of the last
    /// auto-collect trip. The delta since tells `maybe_auto_collect` whether the
    /// previous collection actually bought room — see `auto_collect.rs`.
    last_auto_collect_reclaimed: u64,
    /// Multiplier on the auto-collect growth gate. Doubles on each unproductive
    /// collection (capped), resets to 1 on a productive one, so an over-budget
    /// live set stops re-collecting forever.
    auto_collect_backoff: u32,
    /// The occupied footprint (`gc::footprint`) at the last auto-collect trip, and whether that
    /// trip was the soft cap's (near-limit). A collection the cap asked for is judged by whether
    /// it held the footprint, not by the live bytes it reclaimed — see `auto_collect.rs`.
    last_auto_collect_occupied: u64,
    last_trip_for_cap: bool,
    /// **Phase 3-OOM**: strict OOM 模式开关。true 时 alloc 越界返回 Value::Null
    /// 不入 registry / 不 bump used_bytes（撤销分配）；false（默认）兼容历史
    /// 行为：alloc 仍成功，只 fire 事件。
    strict_oom: bool,
    /// **reorganize-gc-stdlib **: GCHandle slab。Slot 0 reserved
    /// 作"未分配" sentinel；其他 slot 由 `Std.GCHandle._slot: long` 引用。
    handle_slab: HandleSlab,
    // **Phase 3e**: finalizers 不再集中存 HashMap；改存到每个 GcAllocation 的
    // finalizer Cell 上。Drop 时自动 take + fire（含 cycle 断环后 alive_vec
    // drop 链）。register_finalizer / cancel_finalizer 走 ArrRef 方法。
    // finalizers_pending 由 stats() 即时遍历 registry 重算。

    /// **add-gc-softref **: registry of all active soft
    /// references. Populated by `register_soft_ref`; entries are removed
    /// on `unregister_soft_ref`. The revive pass (between mark + sweep)
    /// iterates this to re-mark alive targets when heap pressure is below
    /// the soft threshold.
    soft_registry: super::soft_registry::SoftRegistry,
}

impl std::fmt::Debug for RcHeapInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RcHeapInner")
            .field("stats",             &self.stats)
            .field("roots_count",       &self.roots.len())
            .field("frame_count",       &self.frame_pins.len())
            .field("observers_count",   &self.observers.len())
            .field("alloc_sampler",     &self.alloc_sampler.is_some())
            .field("pause_count",       &self.pause_count)
            .field("near_limit_warned", &self.near_limit_warned)
            .field("last_auto_collect_used", &self.last_auto_collect_used)
            .field("auto_collect_backoff", &self.auto_collect_backoff)
            .finish()
    }
}

// ── Heap ─────────────────────────────────────────────────────────────────

use super::to_vm::{ContextReclaimHook, ExternalRootScanner};

/// The payload finalizer injected into the variable-length region (which stays a pure byte
/// allocator with no `object` dependency), dispatched by block type, and the mask of the
/// block types it runs for (`drop_type_bit`) — the region checks the mask before the indirect call,
/// so a reclaimed POD block costs one branch:
///
/// - `Object` — the header owns an `Arc<TypeDesc>` and, for a native-backed object, the extras box
///   (object model R6 / R8);
/// - `ArrayStruct` — a value-struct array owns its element layout (`Arc<StructTypeLayout>`, the
///   payload's first word; object model R9);
/// - `ArrayValue` — `Value`s, which own nothing while `Value: Copy` (`needs_drop` keeps the arm
///   out of the mask; it comes back on its own the day a droppable variant joins `Value`);
/// - every other block (strings, closures, packed / REF / MIXED arrays) is POD.
fn var_payload_drop_glue() -> Option<(crate::object::header::PayloadDropGlue, u8)> {
    use crate::object::header::drop_type_bit;
    let mut types = drop_type_bit(BlockType::Object) | drop_type_bit(BlockType::ArrayStruct);
    if std::mem::needs_drop::<Value>() {
        types |= drop_type_bit(BlockType::ArrayValue);
    }
    Some((var_drop_glue as crate::object::header::PayloadDropGlue, types))
}

/// # Safety
/// Called once per block reclaim with this block's header (whole-block provenance) and its
/// initialized `size`-byte payload (upheld by `VarRegion`).
unsafe fn var_drop_glue(bt: BlockType, header: std::ptr::NonNull<crate::object::header::GcBlockHeader>, size: usize) -> u64 {
    match bt {
        BlockType::Object => {
            // Plain objects (`!has_obj_meta()`) are pure POD and filtered out before `glue` runs.
            // Objects with `OBJ_META_BIT` only release their out-of-line `ObjExtras` box here;
            // `TypeDesc` is borrowed from `TypeTable` / `Heap::retained_type_descs`.
            // SAFETY: `header` is this block's header (whole-block provenance, from the region).
            if unsafe { header.as_ref() }.kind_word().is_null() {
                return 0;
            }
            let obj = unsafe { ScriptObject::from_block(header.cast(), size) };
            unsafe {
                let freed = ScriptObject::destroy_heap(obj);
                header.as_ref().clear_kind_word();
                freed
            }
        }
        BlockType::ArrayStruct => {
            // SAFETY: as above; a STRUCT array's layout word is null until installed.
            unsafe {
                if header.as_ref().kind_word().is_null() {
                    return 0;
                }
                ArrayObject::destroy_struct(ArrayObject::from_block(header.cast(), size));
                header.as_ref().clear_kind_word();
            }
            0
        }
        BlockType::ArrayValue | BlockType::Str | BlockType::ArrayPrim | BlockType::Closure
        | BlockType::ArrayRef | BlockType::ArrayCell => {
            const _: () = assert!(!std::mem::needs_drop::<Value>());
            0
        }
    }
}

const PERSISTENT_ROOT_BIT: u64 = 1u64 << 63;
pub(super) const PERSISTENT_ROOT_SHARDS: usize = 16;

struct PersistentRootShardState {
    next_seq: u64,
    map: rustc_hash::FxHashMap<u64, Value>,
}

#[repr(align(64))]
struct PersistentRootShard {
    state: Mutex<PersistentRootShardState>,
    len: std::sync::atomic::AtomicUsize,
}

impl PersistentRootShard {
    fn new() -> Self {
        Self {
            state: Mutex::new(PersistentRootShardState {
                next_seq: 1,
                map: rustc_hash::FxHashMap::default(),
            }),
            len: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

thread_local! {
    static TLS_ROOT_SHARD: std::cell::Cell<usize> = std::cell::Cell::new({
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        std::thread::current().id().hash(&mut h);
        (h.finish() as usize) & (PERSISTENT_ROOT_SHARDS - 1)
    });
}

/// Sharded table for persistent roots (`TaskRuntime` handles/continuations) and
/// scope-pinned [`PinnedRoots`] guards, keeping high-frequency root churn off `Heap.inner`
/// without cross-core atomic sequence or counter contention.
pub(super) struct PersistentRootTable {
    shards: [PersistentRootShard; PERSISTENT_ROOT_SHARDS],
}

impl PersistentRootTable {
    pub(super) fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| PersistentRootShard::new()),
        }
    }

    #[inline]
    pub(super) fn is_persistent(handle: RootHandle) -> bool {
        (handle.0 & PERSISTENT_ROOT_BIT) != 0
    }

    #[inline]
    fn shard_idx(id: u64) -> usize {
        (id as usize) & (PERSISTENT_ROOT_SHARDS - 1)
    }

    #[inline]
    pub(super) fn insert(&self, value: Value) -> RootHandle {
        let shard = TLS_ROOT_SHARD.with(|cell| {
            let cur = cell.get();
            cell.set((cur + 1) & (PERSISTENT_ROOT_SHARDS - 1));
            cur
        });
        self.insert_in_shard(shard, value)
    }

    #[inline]
    pub(super) fn insert_in_shard(&self, shard: usize, value: Value) -> RootHandle {
        let shard = shard & (PERSISTENT_ROOT_SHARDS - 1);
        let entry = &self.shards[shard];
        let mut st = entry.state.lock();
        let seq = st.next_seq;
        st.next_seq = seq + 1;
        let id = PERSISTENT_ROOT_BIT | (seq << 4) | (shard as u64);
        st.map.insert(id, value);
        entry.len.store(st.map.len(), std::sync::atomic::Ordering::Relaxed);
        RootHandle(id)
    }

    pub(super) fn insert_batch_in_shard(
        &self,
        shard: usize,
        values: impl IntoIterator<Item = Value>,
        out: &mut smallvec::SmallVec<[RootHandle; 8]>,
    ) {
        let shard = shard & (PERSISTENT_ROOT_SHARDS - 1);
        let mut iter = values.into_iter().filter(Value::is_heap_ref).peekable();
        if iter.peek().is_none() {
            return;
        }
        let entry = &self.shards[shard];
        let mut st = entry.state.lock();
        for value in iter {
            let seq = st.next_seq;
            st.next_seq = seq + 1;
            let id = PERSISTENT_ROOT_BIT | (seq << 4) | (shard as u64);
            st.map.insert(id, value);
            out.push(RootHandle(id));
        }
        entry.len.store(st.map.len(), std::sync::atomic::Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn get(&self, handle: RootHandle) -> Option<Value> {
        self.shards[Self::shard_idx(handle.0)].state.lock().map.get(&handle.0).copied()
    }

    #[inline]
    pub(super) fn replace(&self, handle: RootHandle, value: Value) {
        if let Some(slot) = self.shards[Self::shard_idx(handle.0)].state.lock().map.get_mut(&handle.0) {
            *slot = value;
        }
    }

    #[inline]
    pub(super) fn remove(&self, handle: RootHandle) -> bool {
        let entry = &self.shards[Self::shard_idx(handle.0)];
        let mut st = entry.state.lock();
        if st.map.remove(&handle.0).is_some() {
            entry.len.store(st.map.len(), std::sync::atomic::Ordering::Relaxed);
            true
        } else {
            false
        }
    }

    pub(super) fn remove_batch_in_shard(&self, shard: usize, handles: &[RootHandle]) {
        if handles.is_empty() {
            return;
        }
        let shard = shard & (PERSISTENT_ROOT_SHARDS - 1);
        let entry = &self.shards[shard];
        let mut st = entry.state.lock();
        let mut removed = false;
        for h in handles {
            if st.map.remove(&h.0).is_some() {
                removed = true;
            }
        }
        if removed {
            entry.len.store(st.map.len(), std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[inline]
    pub(super) fn count(&self) -> u64 {
        self.shards
            .iter()
            .map(|s| s.len.load(std::sync::atomic::Ordering::Relaxed) as u64)
            .sum()
    }

    pub(super) fn visit_all(&self, visit: &mut dyn FnMut(&Value)) {
        for shard in &self.shards {
            let st = shard.state.lock();
            for value in st.map.values() {
                visit(value);
            }
        }
    }

    pub(super) fn copy_all(&self, out: &mut Vec<Value>) {
        let approx = self.count() as usize;
        if approx == 0 {
            return;
        }
        out.reserve(approx);
        for shard in &self.shards {
            let st = shard.state.lock();
            for value in st.map.values() {
                out.push(*value);
            }
        }
    }
}

const FINALIZER_SHARDS: usize = 16;

#[repr(align(64))]
struct FinalizerShard {
    map: Mutex<rustc_hash::FxHashMap<usize, super::types::FinalizerFn>>,
}

/// Cache-line-padded sharded table for block finalizers (`Task` / `Cancellation` handles
/// and native object finalizers), avoiding `Heap.inner` contention on spawn and sweep.
pub(super) struct FinalizerTable {
    count: std::sync::atomic::AtomicUsize,
    shards: [FinalizerShard; FINALIZER_SHARDS],
}

impl FinalizerTable {
    pub(super) fn new() -> Self {
        Self {
            count: std::sync::atomic::AtomicUsize::new(0),
            shards: std::array::from_fn(|_| FinalizerShard {
                map: Mutex::new(rustc_hash::FxHashMap::default()),
            }),
        }
    }

    #[inline]
    fn shard_idx(addr: usize) -> usize {
        (((addr as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 60) as usize
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.count.load(std::sync::atomic::Ordering::Acquire) == 0
    }

    #[inline]
    pub(super) fn insert(&self, addr: usize, fin: super::types::FinalizerFn) {
        let mut g = self.shards[Self::shard_idx(addr)].map.lock();
        if g.insert(addr, fin).is_none() {
            self.count.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
    }

    #[inline]
    pub(super) fn remove(&self, addr: usize) -> Option<super::types::FinalizerFn> {
        if self.is_empty() {
            return None;
        }
        let mut g = self.shards[Self::shard_idx(addr)].map.lock();
        let res = g.remove(&addr);
        if res.is_some() {
            self.count.fetch_sub(1, std::sync::atomic::Ordering::Release);
        }
        res
    }

    pub(super) fn snapshot_keys(&self) -> rustc_hash::FxHashSet<usize> {
        if self.is_empty() {
            return rustc_hash::FxHashSet::default();
        }
        let mut out = rustc_hash::FxHashSet::default();
        for shard in &self.shards {
            out.extend(shard.map.lock().keys().copied());
        }
        out
    }
}

pub struct Heap {
    config: crate::gc::GcConfig,
    /// Resolved once at construction for variable-sized allocation and string cache misses.
    loh_bytes: usize,
    inner: Mutex<RcHeapInner>,
    persistent_roots: PersistentRootTable,
    obj_finalizers: FinalizerTable,
    has_soft_refs: std::sync::atomic::AtomicBool,
    /// Monotonic. An instance may outlive its context's Unload request.
    has_private_instances: std::sync::atomic::AtomicBool,
    frame_pin_depth: std::sync::atomic::AtomicU32,
    external_root_scanner: Mutex<Option<ExternalRootScanner>>,
    /// **add-lazy-context-unload**: collectible-context reclaimer hook. `None`
    /// until wired by `VmCore` (tests leave it None → no context reclamation).
    context_reclaimer: Mutex<Option<ContextReclaimHook>>,
    /// Selectable GC algorithm.
    /// Encoded as `u8` (`GcMode::from_u8` for round-trip). Read on the
    /// barrier-override hot path and at the entrance of
    /// `run_cycle_collection`. `Relaxed` ordering is sufficient — mode
    /// changes don't synchronize with collect; in-progress collect
    /// completes with its original mode, next collect picks up new
    /// mode (per spec scenario "Mode switch is observable but cannot
    /// interrupt a running collect"). Initialized from the caller-supplied
    /// `GcConfig`; the facade resolves `Z42_GC_MODE`.
    mode: std::sync::atomic::AtomicU8,
    /// STW writes bypass the generational barrier. Rescan old owners on the next minor pause.
    rebuild_remembered: std::sync::atomic::AtomicBool,
    /// The heap: one variable-length GC block region holding every managed value — objects
    /// (`Value::Object` / `Value::BoxedStruct`, object model R6), arrays (`Value::Array`, R9),
    /// strings and closures, each one block (16 B header + payload). Constructed with
    /// `var_drop_glue` (only objects with `OBJ_META_BIT` and value-struct arrays run drop glue;
    /// plain objects borrow their `TypeDesc` and are pure POD).
    region_var: Mutex<VarRegion>,
    /// Strong references keeping non-`TypeTable` `TypeDesc`s (standalone tests, fallback
    /// descriptors, corelib native singletons) alive while borrowed. Only collectible
    /// pins with no surviving borrowers are removed during a post-sweep pause.
    /// Declared strictly after `region_var` so drop order frees blocks first.
    retained_type_descs: parking_lot::RwLock<rustc_hash::FxHashMap<usize, Arc<crate::object::TypeDesc>>>,
    /// **Object model R6 / R9**: the remembered set — old objects and arrays that may hold a young
    /// reference, each with `REMEMBERED_BIT` set on its block (the bit makes a push happen once
    /// per block). The region has no card table; this list is what the minor re-roots the old
    /// generation from (`seed_from_remembered`). Pushed by the write barrier (mutators, only when
    /// the bit was clear) and by promotion; trimmed by every minor and when a remembered block
    /// dies.
    remembered: Mutex<Vec<VarGcRef>>,
    /// 512 B segmented dirty-card bitsets for remembered large old-gen arrays (`> 2 KiB`),
    /// keyed by block address. Entries exist only while a large array has `ARRAY_CARDED_BIT`
    /// set and are dropped when all cards become clean or when the array dies.
    array_cards: parking_lot::RwLock<rustc_hash::FxHashMap<usize, Box<barrier::ArrayCards>>>,
    /// Single-slot lock-free cache of the most recently dirtied carded array's `Box<ArrayCards>`.
    /// Mutators only insert `Box` entries (never remove/move); STW GC clears this before removals.
    last_carded: std::sync::atomic::AtomicPtr<barrier::ArrayCards>,
    /// **adaptive-promotion **: whether a survivor one tier short of promotion
    /// should be promoted now rather than spend another collection being re-marked. Decided
    /// per minor from the survival rate of the tier it would skip — see
    /// [`promotion_policy`](super::heap::promotion_policy) for the measurements.
    promotion_policy: promotion_policy::PromotionPolicy,
    /// Gray-object queue of a major mark. Populated by the root snapshot
    /// (`snapshot_roots_into_mark_queue`), by the SATB hand-over in
    /// `close_major_marking`, and by tracing when children turn out to be
    /// newly reachable; drained by `drain_mark_queue` / the incremental mark
    /// slices. Only the collector touches it, always inside a pause, so it is
    /// empty outside a cycle.
    mark_queue: Mutex<Vec<Value>>,
    /// Marking-period allocate-black. True for exactly the span of an
    /// incremental major cycle in which mutators can run between slices; every
    /// allocation made while it is set is born with the cycle's mark. See
    /// [`super::heap::alloc_black`] for why this exists and what it costs.
    alloc_black: std::sync::atomic::AtomicBool,
    /// **add-incremental-major-gc M1 **: this heap's current major mark epoch
    /// (1..=127; starts at 1, so the first major opens 2). Per heap, not per process: another heap advancing a
    /// shared counter could wrap it onto this heap's last epoch and make stale marks read as
    /// current. See [`crate::object::header::MarkKind`].
    mark_epoch: std::sync::atomic::AtomicU8,
    /// **add-incremental-major-gc M2a**: old values recorded by the SATB barrier (`gc::satb`) and
    /// handed over by mutator threads when they retire their TLAB. Drained into the mark before a
    /// cycle's marking is declared complete, and treated as extra roots by a minor.
    satb_queue: parking_lot::Mutex<Vec<Value>>,
    /// **add-gc-pause-histogram **: aggregate pause-time
    /// histogram. Recorded into at the end of every `collect_cycles` /
    /// `collect_cycles_with_vm` / `force_collect` path, right
    /// before the `AfterCollect` event fires. Surfaced via
    /// `stats().pause_histogram` and the `Std.GC.PauseHistogram()` /
    /// `Std.GC.PauseStatsRaw()` z42 builtins. Single histogram per
    /// heap (per-mode split is a deferred perf spec).
    pause_histogram: Mutex<super::types::PauseHistogram>,
    /// **add-gc-safepoint-auto-threshold **: external flag the
    /// `maybe_auto_collect` path sets (instead of running collect inline)
    /// when allocation pressure trips the threshold. Drained by the next
    /// `check_safepoint(ctx)` which runs a stop-the-world collect.
    ///
    /// `None` when not wired (e.g. GC unit tests that construct
    /// `Heap::default()` standalone without a VmCore) — `maybe_auto_collect`
    /// then falls back to the legacy inline `collect_cycles()` call,
    /// preserving the pre- single-threaded behaviour.
    external_needs_collect: Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    /// Sends every mutator's next safepoint check to the slow path; run whenever
    /// `external_needs_collect` is raised (`request_collect_at_safepoint`). `None` when unwired.
    safepoint_poke: Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>,
    /// **add-write-barriers **: test-only sink for barrier
    /// dispatch events. Production builds (no `cfg(test)`) compile this
    /// field out entirely, so the override on `write_barrier_field` /
    /// `write_barrier_array_elem` collapses to a true no-op.
    #[cfg(test)]
    barrier_observer: Mutex<Option<std::sync::Arc<BarrierObserver>>>,
    /// **fix-wasm-string-ops**: process-unique, monotonically-increasing epoch for this heap's
    /// address space (see [`Heap::heap_epoch`]). Assigned once at construction from
    /// [`NEXT_HEAP_EPOCH`] and never reused, so an address-keyed cache outliving a torn-down
    /// heap (`object::string::str_meta`) can detect a heap switch and drop entries that would otherwise
    /// false-hit a recycled address (the wasm32 cross-VM string-corruption bug).
    epoch: u64,
    /// **add-gc-tlab (option B)**: live allocation counters moved OUT of the
    /// `inner`-locked `HeapStats` onto lock-free atomics, so the per-alloc hot path
    /// (`record_alloc`) no longer takes the `inner` Mutex (removes 2 of the 4–5 inner locks
    /// per `new`). `stats()` reads these to fill the returned `HeapStats` snapshot; collect
    /// paths `sub_used_bytes` the reclaimed bytes. `Relaxed` suffices — these are monotone
    /// counters / heuristic pressure thresholds, not synchronization for other heap state.
    used_bytes: std::sync::atomic::AtomicU64,
    /// What the heap really holds (`gc::footprint`), shared with the three regions — the
    /// figure `HeapStats::committed_bytes` reports and the soft cap is judged against.
    footprint: std::sync::Arc<crate::gc::footprint::Footprint>,
    allocations: std::sync::atomic::AtomicU64,
    /// **add-gc-tlab (stage 2)**: lock-free mirrors of three
    /// `inner`-locked config fields, read on the TLAB allocation fast path so it
    /// takes **no** `inner` lock per object (the whole point of the TLAB):
    /// - `strict_oom_atomic`: mirrors `inner.strict_oom`. When `true` the fast
    ///   path is bypassed entirely (D6 — strict OOM needs per-object precise
    ///   refund, so it stays on the locked path).
    /// - `max_bytes_atomic`: mirrors `inner.stats.max_bytes` (`u64::MAX` =
    ///   `None`). Lets `check_pressure` short-circuit lock-free when no heap
    ///   limit is set (the common case).
    /// - `sampler_active`: `true` iff `inner.alloc_sampler.is_some()`. Lets the
    ///   fast path skip the sampler `inner.lock()` unless sampling is on.
    ///
    /// All `Relaxed` — heuristics / rarely-flipped config, not synchronization.
    strict_oom_atomic: std::sync::atomic::AtomicBool,
    max_bytes_atomic: std::sync::atomic::AtomicU64,
    sampler_active: std::sync::atomic::AtomicBool,
    /// **add-bounded-nursery **: bytes that have been **promoted into the old
    /// generation** since the last major collection. This is the only signal in the heap that
    /// tracks old-generation growth, and therefore the only sound trigger for a major.
    ///
    /// `used_bytes` cannot do that job: it counts **live** bytes, and a minor keeps it low by
    /// reclaiming young garbage — so a budget gate reading it is satisfied forever while dead
    /// *old* objects (which only a major sweeps) pile up unseen. Measured on
    /// `z42c.semantics --release --no-incremental` at a 128M budget before this change:
    /// `used` ≈ 90 MB, 18 minors, **0 majors**, peak RSS 1031 MB — against 607 MB for plain
    /// STW. Old-gen garbage is bounded by what flowed into it, which is exactly this counter.
    ///
    /// Maintained in the minor sweep (where the promoted set is already being computed) and
    /// reset by [`Self::run_cycle_collection_major`] — **zero cost on the allocation path**.
    promoted_bytes_since_major: std::sync::atomic::AtomicU64,
    /// **add-bounded-nursery **: set by `maybe_auto_collect` when the promoted-byte
    /// gate trips, consumed (and cleared) by the generational arm of
    /// `collect_cycles_with_vm`. The auto-collect policy decides *which kind* of
    /// collection it wants; the deferred safepoint path only knows "collect".
    pending_major: std::sync::atomic::AtomicBool,
    /// **add-promotion-age-knob **: minor GCs an entry must survive before it is
    /// promoted. Seeded from `Z42_GC_PROMOTION_AGE` at construction (see `construct.rs`).
    ///
    /// **adaptive-promotion **: no longer fixed — the minor sweep lowers it when
    /// the tier it would drop is measured to reclaim nothing, and restores it otherwise (see
    /// [`promotion_policy`](heap::promotion_policy)). Still a field rather than a config
    /// lookup, so the write barrier's cross-gen check stays one relaxed load; and it only
    /// ever changes inside a STW sweep, so no mutator can observe it mid-write.
    promotion_age: std::sync::atomic::AtomicU8,
    /// The age [`promotion_age`](Self::promotion_age) was configured with, kept because the
    /// adaptive policy needs a fixed line to reason against — it lowers *by one tier from
    /// the configured age*, never by one tier from wherever it drifted to last.
    configured_promotion_age: u8,
    /// **arm-gc-by-default **: the `used_bytes` reading at which the auto-collect
    /// policy wants to be consulted again — Mono SGen's `major_collection_trigger_size`.
    ///
    /// This is what makes arming-by-default affordable. `maybe_auto_collect` takes the heap's
    /// `inner` mutex to read its watermarks, so calling it on every allocation would put a
    /// lock acquire on the hottest path in the VM; before this, the only thing keeping that
    /// off the path was "no budget set ⇒ never collect". Now every allocation instead does
    /// **one relaxed load and a compare** against this, and the slow path runs at most once
    /// per growth gate.
    ///
    /// Maintained by `maybe_auto_collect` on every exit (so a declined trip cannot re-enter
    /// on the next allocation) and by `rearm_auto_collect` after every collection.
    /// `0` — the initial value — means "consult on the first allocation", which arms it.
    next_collect_at: std::sync::atomic::AtomicU64,
    /// **arm-gc-by-default **: bytes that may be allocated before a **minor**
    /// trips, and the unit the major allowance is floored in. `Z42_GC_NURSERY_BYTES` when
    /// set, else [`auto_collect::DEFAULT_NURSERY_BYTES`] — read once at construction, like
    /// `promotion_age`, so the policy never does a `runtime_config()` lookup.
    ///
    /// An `AtomicU64` rather than a plain field only so tests can size it: the policy is all
    /// about ratios between this and the live set, and a test that has to allocate 16 MB to
    /// see one collection is not a test of the policy.
    nursery_bytes: std::sync::atomic::AtomicU64,
    /// **add-incremental-major-gc M2b**: the incremental major's phase, cursor and the policy's
    /// request flags — see `heap/incremental.rs`.
    incremental: incremental::IncrementalState,
    /// **add-pause-budget-nursery**: sizes the nursery from the measured cost of a minor, so the
    /// minor pause has a bound the way the major's slices do. Disabled (and left at the constant
    /// nursery) when `Z42_GC_PAUSE_TARGET_MS=0` or `Z42_GC_NURSERY_BYTES` is set explicitly.
    pause_budget: pause_budget::PauseBudget,
    /// **M9**: judges each minor by its yield and schedules tenures when minors stop paying —
    /// see `heap/young_policy.rs`.
    young_policy: young_policy::YoungPolicy,
    /// **add-pause-budget-nursery**: the configured nursery, kept fixed while `nursery_bytes`
    /// adapts — the old generation's allowance is denominated in this one. See
    /// `auto_collect::allowance_unit`.
    allowance_unit_bytes: std::sync::atomic::AtomicU64,
    /// The allocation-size reading that caps the default gates in entries — see
    /// `heap/entry_unit.rs`. Off when the nursery is configured explicitly.
    entry_unit: entry_unit::EntryUnit,
}

impl Heap {
    /// Resize the nursery (tests only). See [`Heap::nursery_bytes`].
    #[cfg(test)]
    pub(crate) fn set_nursery_bytes_for_test(&self, n: u64) {
        self.nursery_bytes.store(n.max(1), std::sync::atomic::Ordering::Relaxed);
        // add-pause-budget-nursery: a test sizing the nursery is sizing the whole policy, so the
        // old generation's allowance unit moves with it (production splits the two — see
        // `auto_collect::allowance_unit`).
        self.allowance_unit_bytes.store(n.max(1), std::sync::atomic::Ordering::Relaxed);
        // A stated byte nursery is a manual setting: no entry cap on top of it.
        self.entry_unit.disable();
        self.rearm_auto_collect();
    }

    /// Bytes promoted into the old generation since the last major (tests).
    #[cfg(test)]
    pub(crate) fn promoted_bytes_for_test(&self) -> u64 {
        self.promoted_bytes_since_major.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// **fix-wasm-string-ops**: process-global monotonic source for [`Heap::epoch`]. Starts at
/// `1` so `0` stays the "no ambient heap" sentinel ([`crate::gc::ambient::current_heap_epoch`]).
static NEXT_HEAP_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);


/// **add-write-barriers **: discriminant for a single
/// barrier dispatch event captured by [`BarrierObserver`]. Used by
/// `heap_tests::write_barriers` to prove that interp / JIT call
/// sites invoke the barrier with the expected arguments.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BarrierEvent {
    Field { owner_addr: usize, slot: usize, new_is_heap: bool },
    ArrayElem { arr_addr: usize, idx: usize, new_is_heap: bool },
}

/// **add-write-barriers **: test-only barrier event sink.
/// Wrap in `Arc` for sharing across the heap and the test assertion
/// closure. Construct via `BarrierObserver::new()`, install via
/// [`Heap::install_barrier_observer`], read recorded events via
/// [`BarrierObserver::events`].
#[cfg(test)]
#[derive(Debug, Default)]
pub struct BarrierObserver {
    events: Mutex<Vec<BarrierEvent>>,
}

#[cfg(test)]
impl BarrierObserver {
    pub fn new() -> Self { Self::default() }
    pub fn events(&self) -> Vec<BarrierEvent> { self.events.lock().clone() }
    pub fn count(&self) -> usize { self.events.lock().len() }
    pub fn push(&self, ev: BarrierEvent) { self.events.lock().push(ev); }
}

impl std::fmt::Debug for Heap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let scanner_set = self.external_root_scanner.try_lock()
            .map(|s| s.is_some())
            .unwrap_or(false);
        let mut d = f.debug_struct("Heap");
        match self.inner.try_lock() {
            Some(i) => { d.field("inner", &*i); }
            None    => { d.field("inner", &"<borrowed>"); }
        }
        d.field("external_scanner", &scanner_set).finish()
    }
}

// ── concern 子模块（refactor-arc-heap-modularization）─────────────────────────
// 每个子模块以 `impl Heap` 承载一组职责的 inherent 方法；跨模块调用的方法标
// `pub(super)`（heap 子树内可见）。公开操作在 `api.rs`，同名方法直接由 concern 实现。
mod alloc;
mod barrier;
mod auto_collect;
mod collect;
mod control;
mod generational;
mod incremental;
mod mark_ring;
mod pause_budget;
mod entry_unit;
mod promotion_policy;
mod young_policy;
mod roots;
mod observe;
mod api;
pub use api::PinnedRoots;
pub(crate) use api::PersistentRoot;
mod footprint;

impl Heap {
    /// Construct a heap from caller-owned policy, without reading process settings.
    pub fn new(config: crate::gc::GcConfig) -> Self { Self::construct(config) }

    pub(super) fn phase_timer(&self, name: &'static str) -> crate::gc::phase_timer::PhaseTimer {
        crate::gc::phase_timer::PhaseTimer::start(self.config.phases, name)
    }

    pub(super) fn phase_note(&self, args: std::fmt::Arguments<'_>) {
        crate::gc::phase_timer::note(self.config.phases, args);
    }
}

#[cfg(test)]
#[path = "heap_tests/mod.rs"]
mod tests;
#[cfg(test)]
#[path = "heap_api_tests.rs"]
mod api_tests;
