//! Linked identities, static storage and initialization facts owned by one VM.
use std::sync::Arc;
use super::query_memo::QueryMemo;

use super::{Module, ids::{func_table::FuncTable, type_table::TypeTable, str_table::StrTable}};
use crate::object::{ElemKind, ElemType, StructTypeLayout, TypeParamElem};

pub struct MetadataState {
    pub builtins: &'static super::builtin_catalog::BuiltinCatalog,
    pub statics: super::statics::StaticTable,
    pub cctors: Arc<super::statics::CctorRegistry>,
    /// Linked entry projection; its immutable package data can be shared.
    pub module: Option<Arc<Module>>,
    /// Per-VM append-only FnId identity and function ownership.
    pub funcs: Arc<FuncTable>,
    /// This VM's sparse view of process-global TypeId identities.
    pub types: Arc<TypeTable>,
    /// Per-VM literal identities and interned heap strings (GC roots).
    pub strings: Arc<StrTable>,
    pub reflection_types: Box<super::reflection::ReflectionTypes>,
    pub(crate) reflection_members: super::reflection::ReflectionMembers,
    /// Per-VM fallback cache for lowered IR when a shared `Module` already carries another VM's
    /// `Function::lowered_ir` slot. Entries live as long as `VmCore` and hold VM-scoped pointers.
    shared_ir: parking_lot::Mutex<rustc_hash::FxHashMap<usize, Box<super::lowered_ir::CachedIrFunction>>>,
    /// Per-VM dense monotonic `ir_id` counter (starts at 1 so 0 remains the unset sentinel).
    next_ir_id: std::sync::atomic::AtomicU64,
}

impl MetadataState {
    pub(crate) fn new(module: Option<Arc<Module>>, builtins: &'static super::builtin_catalog::BuiltinCatalog) -> Self {
        // Each VM gets its own tables; immutable package data remains shared by the module.
        let funcs = Arc::new(FuncTable::new(module.clone()));
        let types = Arc::new(TypeTable::new(module.as_deref()));
        let strings = Arc::new(StrTable::new(module.clone()));
        Self {
            builtins,
            statics: Default::default(),
            cctors: Arc::new(super::statics::CctorRegistry::default()),
            module, funcs, types, strings,
            reflection_types: Box::default(),
            reflection_members: Default::default(),
            shared_ir: Default::default(),
            next_ir_id: std::sync::atomic::AtomicU64::new(1),
        }
    }

    /// Allocate the next dense VM-local `ir_id` for a newly lowered `CachedIrFunction`.
    #[inline]
    pub(crate) fn alloc_ir_id(&self) -> u64 {
        self.next_ir_id.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// Return a VM-owned `*const IrFunction` for a function belonging to a cross-VM shared module.
    pub(crate) fn get_or_insert_shared_ir(
        &self,
        func_key: usize,
        build: impl FnOnce() -> Box<super::lowered_ir::CachedIrFunction>,
    ) -> *const z42_rs::engine::ir::IrFunction {
        let mut map = self.shared_ir.lock();
        map.entry(func_key).or_insert_with(build).ir_ptr()
    }

    /// Look up the `ir_id` of an already-lowered shared-module function in this VM without allocating.
    pub(crate) fn shared_ir_id(&self, func_key: usize) -> Option<u64> {
        self.shared_ir.lock().get(&func_key).map(|c| c.ir_id())
    }
}

type Bindings<T> = rustc_hash::FxHashMap<Box<str>, Arc<T>>;
type ParamMemo = QueryMemo<
    (u32, u32, u64, u32), (Option<Box<str>>, (Option<TypeParamElem>, Option<ElemType>)),
>;
type TargetKeyMemo = QueryMemo<(usize, u64), (Box<str>, u32, usize)>;

/// Owned storage only. No guard or context reference can escape the registry visit.
pub(crate) struct RetiredLookups {
    _types: Bindings<crate::object::TypeDesc>,
    _functions: Bindings<super::Function>,
    _queries: RetiredQueries,
}

/// Cached result of resolving an `ElemType` whose static `ElemKind::of` is `Mixed`.
#[derive(Clone)]
pub(crate) enum CachedElemMode {
    Struct(Arc<StructTypeLayout>),
    Kind(ElemKind),
}

/// Direct-mapped lock-free cache for resolved non-struct array element kinds
/// (`ElemType::as_raw() as usize -> ElemKind::{Ref, Mixed}`).
///
/// `ElemType` points to a leaked process-lifetime `ElemTypeInfo` (`align >= 4`), so the
/// low 2 bits of `raw` are always zero and hold the tag: `0` = empty, `1` = `Ref`, `2` = `Mixed`.
struct ElemKindCache {
    slots: std::sync::OnceLock<Box<[std::sync::atomic::AtomicUsize]>>,
}

impl ElemKindCache {
    const SLOTS: usize = 256;
    const SLOT_BITS: u32 = Self::SLOTS.trailing_zeros();
    const TAG_MASK: usize = 3;
    const TAG_REF: usize = 1;
    const TAG_MIXED: usize = 2;

    const _ALIGN_CHECK: () = assert!(core::mem::align_of::<crate::object::ElemTypeInfo>() >= 4);

    fn new() -> Self {
        Self { slots: std::sync::OnceLock::new() }
    }

    fn alloc_slots() -> Box<[std::sync::atomic::AtomicUsize]> {
        (0..Self::SLOTS)
            .map(|_| std::sync::atomic::AtomicUsize::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice()
    }

    #[inline]
    fn index(raw: usize) -> usize {
        (((raw as u64) >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - Self::SLOT_BITS)) as usize
    }

    #[inline]
    fn get(&self, raw: usize) -> Option<ElemKind> {
        let slots = self.slots.get()?;
        let w = slots[Self::index(raw)].load(std::sync::atomic::Ordering::Relaxed);
        if (w & !Self::TAG_MASK) != raw {
            return None;
        }
        match w & Self::TAG_MASK {
            Self::TAG_REF => Some(ElemKind::Ref),
            Self::TAG_MIXED => Some(ElemKind::Mixed),
            _ => None,
        }
    }

    #[inline]
    fn put(&self, raw: usize, kind: ElemKind) {
        let tag = match kind {
            ElemKind::Ref => Self::TAG_REF,
            ElemKind::Mixed => Self::TAG_MIXED,
            _ => return,
        };
        debug_assert_eq!(raw & Self::TAG_MASK, 0);
        let slots = self.slots.get_or_init(Self::alloc_slots);
        slots[Self::index(raw)].store(raw | tag, std::sync::atomic::Ordering::Relaxed);
    }

    fn clear(&self) {
        if let Some(slots) = self.slots.get() {
            for s in slots.iter() {
                s.store(0, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
}

struct RetiredQueries {
    _instances: QueryMemo<(u32, u32, u32), bool>,
    _subclasses: QueryMemo<u64, bool>,
    _params: ParamMemo,
    _arrays: QueryMemo<(usize, u32, u32), ElemType>,
    _elem_modes: QueryMemo<usize, CachedElemMode>,
    _target_keys: TargetKeyMemo,
    _entry_fallbacks: rustc_hash::FxHashMap<usize, Bindings<crate::object::TypeDesc>>,
}

/// Per-thread front caches contain only complete, stable lookup answers.
/// Explicit module reload clears them all together; no cache owns its context.
pub(crate) struct ThreadMetadataState {
    queries: TypeQueries,
    type_lookup_cache: parking_lot::Mutex<Bindings<crate::object::TypeDesc>>,
    fn_lookup_cache: parking_lot::Mutex<Bindings<super::Function>>,
}

/// Each sample is (entries, capacity in entries) from one lock acquisition.
/// A busy table is unavailable independently of the other tables.
pub(crate) struct QueryCacheUsage {
    pub(crate) type_lookup: Option<(usize, usize)>,
    pub(crate) fn_lookup: Option<(usize, usize)>,
    pub(crate) subclass: Option<(usize, usize)>,
    pub(crate) inst_isa: Option<(usize, usize)>,
    pub(crate) array_elem: Option<(usize, usize)>,
    pub(crate) type_param_elem: Option<(usize, usize)>,
    pub(crate) elem_mode: Option<(usize, usize)>,
}

impl ThreadMetadataState {
    pub(crate) fn query_cache_usage(&self) -> QueryCacheUsage {
        fn sample<K, V>(table: &parking_lot::Mutex<rustc_hash::FxHashMap<K, V>>) -> Option<(usize, usize)> {
            let map = table.try_lock()?;
            Some((map.len(), map.capacity()))
        }

        QueryCacheUsage {
            type_lookup: sample(&self.type_lookup_cache),
            fn_lookup: sample(&self.fn_lookup_cache),
            subclass: QueryMemo::usage(&self.queries.subclass_memo),
            inst_isa: self.queries.instances.usage(),
            array_elem: QueryMemo::usage(&self.queries.array_elem_memo),
            type_param_elem: QueryMemo::usage(&self.queries.type_param_elem_memo),
            elem_mode: QueryMemo::usage(&self.queries.elem_mode_memo),
        }
    }

    pub(crate) fn new() -> Self {
        Self {
            queries: TypeQueries::new(),
            type_lookup_cache: Default::default(),
            fn_lookup_cache: Default::default(),
        }
    }

    pub(crate) fn queries(&self) -> &TypeQueries { &self.queries }

    pub(crate) fn invalidate_all(&self) -> RetiredLookups {
        // Separate statements keep each guard local to one table.
        let types = std::mem::take(&mut *self.type_lookup_cache.lock());
        let functions = std::mem::take(&mut *self.fn_lookup_cache.lock());
        RetiredLookups {
            _types: types,
            _functions: functions,
            _queries: self.queries.invalidate_all(),
        }
    }

    pub(crate) fn cached_fn_lookup(&self, name: &str) -> Option<Arc<super::Function>> {
        self.fn_lookup_cache.lock().get(name).cloned()
    }

    pub(crate) fn cache_fn_lookup(&self, name: &str, func: Arc<super::Function>) {
        self.fn_lookup_cache.lock().insert(name.into(), func);
    }

    pub(crate) fn cached_type_lookup(&self, name: &str) -> Option<Arc<crate::object::TypeDesc>> {
        self.type_lookup_cache.lock().get(name).cloned()
    }

    pub(crate) fn cache_type_lookup(&self, name: &str, td: Arc<crate::object::TypeDesc>) {
        self.type_lookup_cache.lock().insert(name.into(), td);
    }
}

/// Execution can memoize type relations but cannot publish loader name bindings.
pub(crate) struct TypeQueries {
    subclass_memo: parking_lot::Mutex<QueryMemo<u64, bool>>,
    isa_cache: super::dispatch::isa_cache::IsaCache,
    /// `is` / `as` on a generic instance, which the descriptor cache cannot hold: keyed by
    /// (definition TypeId, type-argument entry id, target key); concrete arguments only.
    instances: super::dispatch::instance_isa::InstanceIsa,
    /// `new T[n]` element for a receiver: (receiver TypeId, type-argument entry id, owner
    /// hash, index) → (owner, bound element). The owner is compared on a hit.
    type_param_elem_memo: parking_lot::Mutex<ParamMemo>,
    /// `new T[n]` element name for a receiver when the element carries class-level markers
    /// only: (element, receiver TypeId, type-argument entry id) → the bound element.
    array_elem_memo: parking_lot::Mutex<QueryMemo<(usize, u32, u32), ElemType>>,
    /// Lock-free front cache and memo for `elem_mode(element_type)` when `ElemKind::of == Mixed`.
    elem_kind_cache: ElemKindCache,
    elem_mode_memo: parking_lot::Mutex<QueryMemo<usize, CachedElemMode>>,
    /// Per-thread target-name → `TypeId` key memo for dynamic generic `is` / `as` targets.
    target_key_memo: parking_lot::Mutex<TargetKeyMemo>,
    /// Cached entry-module synthetic/merged fallback descriptors (`module_addr -> class_name -> Arc<TypeDesc>`).
    entry_fallbacks: parking_lot::Mutex<rustc_hash::FxHashMap<usize, Bindings<crate::object::TypeDesc>>>,
}

impl TypeQueries {
    fn new() -> Self {
        Self {
            subclass_memo: Default::default(),
            isa_cache: super::dispatch::isa_cache::IsaCache::new(),
            instances: super::dispatch::instance_isa::InstanceIsa::new(),
            type_param_elem_memo: Default::default(),
            array_elem_memo: Default::default(),
            elem_kind_cache: ElemKindCache::new(),
            elem_mode_memo: Default::default(),
            target_key_memo: Default::default(),
            entry_fallbacks: Default::default(),
        }
    }

    fn invalidate_all(&self) -> RetiredQueries {
        // Advance the generation before clearing the other tables. A miss may
        // re-enter the loader, so publication checks it under the table lock.
        let fallbacks = std::mem::take(&mut *self.entry_fallbacks.lock());
        RetiredQueries {
            _instances: self.instances.detach(),
            _subclasses: QueryMemo::detach(&self.subclass_memo, || self.isa_cache.clear()),
            _params: QueryMemo::detach(&self.type_param_elem_memo, || {}),
            _arrays: QueryMemo::detach(&self.array_elem_memo, || {}),
            _elem_modes: QueryMemo::detach(&self.elem_mode_memo, || self.elem_kind_cache.clear()),
            _target_keys: QueryMemo::detach(&self.target_key_memo, || {}),
            _entry_fallbacks: fallbacks,
        }
    }
}

const QUERY_FRONT_SLOTS: usize = 64;
const TARGET_KEY_FRONT_SLOTS: usize = 32;
const TARGET_KEY_INLINE_CAP: usize = 48;

#[derive(Clone, Copy)]
struct TargetKeyFrontSlot {
    generation: u64,
    registry_addr: usize,
    stamp: usize,
    id: u32,
    len: u8,
    bytes: [u8; TARGET_KEY_INLINE_CAP],
}

impl TargetKeyFrontSlot {
    const EMPTY: Self = Self {
        generation: 0,
        registry_addr: 0,
        stamp: 0,
        id: 0,
        len: 0,
        bytes: [0; TARGET_KEY_INLINE_CAP],
    };
}

thread_local! {
    static ARRAY_ELEM_FRONT: [std::cell::Cell<(u64, (usize, u32, u32), Option<ElemType>)>; QUERY_FRONT_SLOTS] =
        const { [const { std::cell::Cell::new((0, (0, 0, 0), None)) }; QUERY_FRONT_SLOTS] };
    static TYPE_PARAM_FRONT: [std::cell::Cell<(u64, (u32, u32, u32), (Option<TypeParamElem>, Option<ElemType>))>; QUERY_FRONT_SLOTS] =
        const { [const { std::cell::Cell::new((0, (0, 0, 0), (None, None))) }; QUERY_FRONT_SLOTS] };
    static TARGET_KEY_FRONT: [std::cell::Cell<TargetKeyFrontSlot>; TARGET_KEY_FRONT_SLOTS] =
        const { [const { std::cell::Cell::new(TargetKeyFrontSlot::EMPTY) }; TARGET_KEY_FRONT_SLOTS] };
}

#[inline]
fn array_elem_slot((raw_elem, recv_id, args_id): (usize, u32, u32)) -> usize {
    let h = ((raw_elem >> 4) as u32)
        .wrapping_mul(17)
        .wrapping_add(recv_id.wrapping_mul(9))
        .wrapping_add(args_id);
    (h as usize) & (QUERY_FRONT_SLOTS - 1)
}

#[inline]
fn type_param_slot((recv_id, args_id, index): (u32, u32, u32)) -> usize {
    let h = recv_id
        .wrapping_mul(17)
        .wrapping_add(args_id.wrapping_mul(9))
        .wrapping_add(args_id >> 6)
        .wrapping_add(index);
    (h as usize) & (QUERY_FRONT_SLOTS - 1)
}

#[inline]
fn target_key_slot(registry_addr: usize, name_hash: u64) -> usize {
    (((registry_addr >> 4) as u64 ^ name_hash.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 59) as usize
        & (TARGET_KEY_FRONT_SLOTS - 1)
}

impl TypeQueries {
    /// Memoise a dynamic `is` / `as` target name key without touching VM-wide loader / `TypeTable` locks on hit.
    /// Registered type IDs stay valid until explicit module reload (`usize::MAX`); provisional reserved
    /// name keys stay valid while `reg_epoch` is unchanged and transparently upgrade once new types register.
    pub(crate) fn cached_target_key(
        &self,
        registry_addr: usize,
        target: &str,
        reg_epoch: usize,
        compute: impl FnOnce() -> (u32, bool),
    ) -> u32 {
        let generation = self.instances.generation();
        let name_hash = hash_owner(Some(target));
        let slot_idx = target_key_slot(registry_addr, name_hash);
        if target.len() <= TARGET_KEY_INLINE_CAP {
            let entry = TARGET_KEY_FRONT.with(|slots| slots[slot_idx].get());
            if entry.generation == generation
                && entry.registry_addr == registry_addr
                && usize::from(entry.len) == target.len()
                && (entry.stamp == usize::MAX || entry.stamp == reg_epoch)
                && &entry.bytes[..target.len()] == target.as_bytes()
            {
                return entry.id;
            }
        }
        let key = (registry_addr, name_hash);
        let cached = {
            let guard = self.target_key_memo.lock();
            guard.get(&key).and_then(|(seen, id, stamp)| {
                (&**seen == target && (*stamp == usize::MAX || *stamp == reg_epoch))
                    .then_some((*id, *stamp))
            })
        };
        if let Some((id, stamp)) = cached {
            if target.len() <= TARGET_KEY_INLINE_CAP {
                let mut bytes = [0u8; TARGET_KEY_INLINE_CAP];
                bytes[..target.len()].copy_from_slice(target.as_bytes());
                TARGET_KEY_FRONT.with(|slots| {
                    slots[slot_idx].set(TargetKeyFrontSlot {
                        generation,
                        registry_addr,
                        stamp,
                        id,
                        len: target.len() as u8,
                        bytes,
                    });
                });
            }
            return id;
        }
        let (id, is_registered) = compute();
        let stamp = if is_registered { usize::MAX } else { reg_epoch };
        let stored: Box<str> = target.into();
        let memo = self.target_key_memo.lock();
        if generation == self.instances.generation() {
            QueryMemo::publish(memo, key, (stored, id, stamp));
            if target.len() <= TARGET_KEY_INLINE_CAP {
                let mut bytes = [0u8; TARGET_KEY_INLINE_CAP];
                bytes[..target.len()].copy_from_slice(target.as_bytes());
                TARGET_KEY_FRONT.with(|slots| {
                    slots[slot_idx].set(TargetKeyFrontSlot {
                        generation,
                        registry_addr,
                        stamp,
                        id,
                        len: target.len() as u8,
                        bytes,
                    });
                });
            }
        }
        id
    }

    #[inline]
    pub(crate) fn isa_get(&self, recv: u32, key: u32) -> Option<bool> {
        self.isa_cache.get(recv, key)
    }

    /// Memoise a monotonic `(recv, key)` subclass verdict and populate the direct-mapped `isa_cache`.
    /// A missing declaration yields None. Keep this provisional miss out of both caches.
    pub(crate) fn cached_subclass(&self, recv: u32, key: u32, compute: impl FnOnce() -> Option<bool>) -> Option<bool> {
        let pair = super::dispatch::pair_key(recv, key);
        let memo = self.subclass_memo.lock();
        if let Some(&hit) = memo.get(&pair) {
            self.isa_cache.put(recv, key, hit);
            return Some(hit);
        }
        let generation = self.instances.generation();
        drop(memo);
        let verdict = compute()?;
        let memo = self.subclass_memo.lock();
        if generation == self.instances.generation() {
            self.isa_cache.put(recv, key, verdict);
            QueryMemo::publish(memo, pair, verdict);
        }
        Some(verdict)
    }

    /// Memoise a concrete generic instance `is`/`as` verdict by `(def_id, args_id, target_key)`.
    pub(crate) fn cached_inst_isa(
        &self,
        def_id: u32,
        args_id: u32,
        target_key: u32,
        compute: impl FnOnce() -> Option<bool>,
    ) -> bool {
        self.instances.query((def_id, args_id, target_key), compute)
    }

    /// Memoise a class-marker array element substitution by `(raw_elem, recv_id, args_id)`.
    pub(crate) fn cached_array_elem(
        &self,
        raw_elem: usize,
        recv_id: u32,
        args_id: u32,
        compute: impl FnOnce() -> ElemType,
    ) -> ElemType {
        let generation = self.instances.generation();
        let key = (raw_elem, recv_id, args_id);
        let slot_idx = array_elem_slot(key);
        let (owner, prior, answer) = ARRAY_ELEM_FRONT.with(|slots| slots[slot_idx].get());
        if owner == generation && prior == key {
            if let Some(bound) = answer {
                return bound;
            }
        }
        let cached = self.array_elem_memo.lock().get(&key).copied();
        if let Some(bound) = cached {
            ARRAY_ELEM_FRONT.with(|slots| slots[slot_idx].set((generation, key, Some(bound))));
            return bound;
        }
        let bound = compute();
        let memo = self.array_elem_memo.lock();
        if generation == self.instances.generation() {
            QueryMemo::publish(memo, key, bound);
            ARRAY_ELEM_FRONT.with(|slots| slots[slot_idx].set((generation, key, Some(bound))));
        }
        bound
    }

    /// Memoise a class-level `new T[n]` element resolution by `(recv_id, args_id, owner_hash, index)`.
    pub(crate) fn cached_type_param_elem(
        &self,
        recv_id: u32,
        args_id: u32,
        owner: Option<&str>,
        index: u32,
        compute: impl FnOnce() -> (Option<TypeParamElem>, Option<ElemType>),
    ) -> (Option<TypeParamElem>, Option<ElemType>) {
        let generation = self.instances.generation();
        let front_key = (recv_id, args_id, index);
        let slot_idx = type_param_slot(front_key);
        if owner.is_none() {
            let (gen_tag, prior, answer) = TYPE_PARAM_FRONT.with(|slots| slots[slot_idx].get());
            if gen_tag == generation && prior == front_key {
                return answer;
            }
        }
        let key = (recv_id, args_id, hash_owner(owner), index);
        let cached = {
            let guard = self.type_param_elem_memo.lock();
            guard
                .get(&key)
                .and_then(|(seen, bound)| (seen.as_deref() == owner).then_some(*bound))
        };
        if let Some(bound) = cached {
            if owner.is_none() {
                TYPE_PARAM_FRONT.with(|slots| slots[slot_idx].set((generation, front_key, bound)));
            }
            return bound;
        }
        let bound = compute();
        let stored_owner = owner.map(Box::from);
        let memo = self.type_param_elem_memo.lock();
        if generation == self.instances.generation() {
            QueryMemo::publish(memo, key, (stored_owner, bound));
            if owner.is_none() {
                TYPE_PARAM_FRONT.with(|slots| slots[slot_idx].set((generation, front_key, bound)));
            }
        }
        bound
    }

    /// Fast lock-free lookup of a resolved non-struct array element kind (`Ref` / `Mixed`).
    #[inline]
    pub(crate) fn elem_kind_get(&self, raw_elem: usize) -> Option<ElemKind> {
        self.elem_kind_cache.get(raw_elem)
    }

    /// Memoise `elem_mode(element_type)` by interned `ElemType::as_raw() as usize`.
    /// Returning `None` from `compute` (unresolved declaration) is never cached so a later
    /// module load can publish the declaration cleanly.
    pub(crate) fn cached_elem_mode(
        &self,
        raw_elem: usize,
        compute: impl FnOnce() -> Option<CachedElemMode>,
    ) -> Option<CachedElemMode> {
        if let Some(kind) = self.elem_kind_cache.get(raw_elem) {
            return Some(CachedElemMode::Kind(kind));
        }
        let memo = self.elem_mode_memo.lock();
        if let Some(hit) = memo.get(&raw_elem).cloned() {
            if let CachedElemMode::Kind(kind) = hit {
                self.elem_kind_cache.put(raw_elem, kind);
            }
            return Some(hit);
        }
        let generation = self.instances.generation();
        drop(memo);
        let mode = compute()?;
        let memo = self.elem_mode_memo.lock();
        if generation == self.instances.generation() {
            if let CachedElemMode::Kind(kind) = mode {
                self.elem_kind_cache.put(raw_elem, kind);
            }
            QueryMemo::publish(memo, raw_elem, mode.clone());
        }
        Some(mode)
    }

    /// Reuse a slot-registered `Arc<TypeDesc>` for an entry-module synthetic/merged fallback class
    /// without pinning `ObjNewSite::class` or inserting into `TypeTable`'s name lookup maps.
    pub(crate) fn cached_entry_fallback(
        &self,
        types: &TypeTable,
        module: &Module,
        class_name: &str,
    ) -> Arc<crate::object::TypeDesc> {
        let module_addr = core::ptr::from_ref(module) as usize;
        if let Some(td) = self
            .entry_fallbacks
            .lock()
            .get(&module_addr)
            .and_then(|m| m.get(class_name))
            .cloned()
        {
            return td;
        }
        let generation = self.instances.generation();
        let built = types.register_fallback(super::dispatch::make_fallback_type_desc(module, class_name));
        let mut guard = self.entry_fallbacks.lock();
        if generation == self.instances.generation() {
            let entry = guard
                .entry(module_addr)
                .or_default()
                .entry(class_name.into())
                .or_insert_with(|| Arc::clone(&built));
            return Arc::clone(entry);
        }
        built
    }

    #[cfg(test)]
    pub(crate) fn subclass_memo_get(&self, recv: u32, key: u32) -> Option<bool> {
        let pair = super::dispatch::pair_key(recv, key);
        self.subclass_memo.lock().get(&pair).copied()
    }

    #[cfg(test)]
    pub(crate) fn subclass_memo_is_empty(&self) -> bool {
        self.subclass_memo.lock().len() == 0
    }

    #[cfg(test)]
    pub(crate) fn inst_isa_memo_len(&self) -> usize {
        self.instances.len()
    }

    #[cfg(test)]
    pub(crate) fn type_param_elem_memo_len(&self) -> usize {
        self.type_param_elem_memo.lock().len()
    }

    #[cfg(test)]
    pub(crate) fn array_elem_memo_len(&self) -> usize {
        self.array_elem_memo.lock().len()
    }

    #[cfg(test)]
    pub(crate) fn elem_mode_memo_len(&self) -> usize {
        self.elem_mode_memo.lock().len()
    }
}

/// The owner's hash narrows the memo; the owner stored beside the answer makes a hit exact.
fn hash_owner(owner: Option<&str>) -> u64 {
    use std::hash::{Hash, Hasher};
    owner.map_or(0, |o| {
        let mut h = rustc_hash::FxHasher::default();
        o.hash(&mut h);
        h.finish()
    })
}

impl MetadataState {
    pub(crate) fn current_type_desc(&self, declaration: Arc<crate::object::TypeDesc>) -> Arc<crate::object::TypeDesc> {
        self.types.get_arc(declaration.id).unwrap_or(declaration)
    }
    pub(crate) fn callable_fn(&self, id: crate::object::tokens::FnId) -> Option<&super::Function> {
        self.module.as_ref()?;
        self.funcs.get(id)
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod state_tests;
