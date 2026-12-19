//! Linked identities, static storage and initialization facts owned by one VM.
use std::sync::Arc;
use super::query_memo::QueryMemo;

use super::{Module, ids::{func_table::FuncTable, type_table::TypeTable, str_table::StrTable}};
use crate::object::{ElemType, TypeParamElem};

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
        }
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

/// Owned storage only. No guard or context reference can escape the registry visit.
pub(crate) struct RetiredLookups {
    _types: Bindings<crate::object::TypeDesc>,
    _functions: Bindings<super::Function>,
    _queries: RetiredQueries,
}

struct RetiredQueries {
    _instances: QueryMemo<(u32, u32, u32), bool>,
    _subclasses: QueryMemo<u64, bool>,
    _params: ParamMemo,
    _arrays: QueryMemo<(usize, u32, u32), ElemType>,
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
}

impl TypeQueries {
    fn new() -> Self {
        Self {
            subclass_memo: Default::default(),
            isa_cache: super::dispatch::isa_cache::IsaCache::new(),
            instances: super::dispatch::instance_isa::InstanceIsa::new(),
            type_param_elem_memo: Default::default(),
            array_elem_memo: Default::default(),
        }
    }

    fn invalidate_all(&self) -> RetiredQueries {
        // Advance the generation before clearing the other tables. A miss may
        // re-enter the loader, so publication checks it under the table lock.
        RetiredQueries {
            _instances: self.instances.detach(),
            _subclasses: QueryMemo::detach(&self.subclass_memo, || self.isa_cache.clear()),
            _params: QueryMemo::detach(&self.type_param_elem_memo, || {}),
            _arrays: QueryMemo::detach(&self.array_elem_memo, || {}),
        }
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
        let key = (raw_elem, recv_id, args_id);
        let cached = self.array_elem_memo.lock().get(&key).copied();
        if let Some(bound) = cached {
            return bound;
        }
        let generation = self.instances.generation();
        let bound = compute();
        let memo = self.array_elem_memo.lock();
        if generation == self.instances.generation() {
            QueryMemo::publish(memo, key, bound);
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
        let key = (recv_id, args_id, hash_owner(owner), index);
        let cached = {
            let guard = self.type_param_elem_memo.lock();
            guard
                .get(&key)
                .and_then(|(seen, bound)| (seen.as_deref() == owner).then_some(*bound))
        };
        if let Some(bound) = cached {
            return bound;
        }
        let generation = self.instances.generation();
        let bound = compute();
        let stored_owner = owner.map(Box::from);
        let memo = self.type_param_elem_memo.lock();
        if generation == self.instances.generation() {
            QueryMemo::publish(memo, key, (stored_owner, bound));
        }
        bound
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
