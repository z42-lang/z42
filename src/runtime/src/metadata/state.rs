//! Linked identities, static storage and initialization facts owned by one VM.
use std::sync::Arc;
use super::{Module, ids::{func_table::FuncTable, type_table::TypeTable, str_table::StrTable}};
use crate::object::{ElemType, TypeParamElem};

pub struct RuntimeState {
    pub builtins: &'static super::builtins::BuiltinCatalog,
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
    pub reflection_types: Box<super::reflection_types::ReflectionTypes>,
    pub(crate) reflection_methods: super::reflection_methods::ReflectionMethods,
}

impl RuntimeState {
    pub fn new(module: Option<Arc<Module>>, builtins: &'static super::builtins::BuiltinCatalog) -> Self {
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
            reflection_methods: Default::default(),
        }
    }
}

/// Per-thread front caches contain only complete, stable lookup answers.
/// Explicit module reload clears them all together; no cache owns its context.
pub struct ThreadRuntimeState {
    pub subclass_memo: parking_lot::Mutex<rustc_hash::FxHashMap<u64, bool>>,
    pub isa_cache: super::dispatch::isa_cache::IsaCache,
    pub type_lookup_cache: parking_lot::Mutex<rustc_hash::FxHashMap<Box<str>, Arc<crate::object::TypeDesc>>>,
    pub fn_lookup_cache: parking_lot::Mutex<rustc_hash::FxHashMap<Box<str>, Arc<super::Function>>>,
    /// `is` / `as` on a generic instance, which the descriptor cache cannot hold: keyed by
    /// (definition TypeId, type-argument entry id, target key); concrete arguments only.
    pub inst_isa_memo: parking_lot::Mutex<rustc_hash::FxHashMap<(u32, u32, u32), bool>>,
    /// `new T[n]` element for a receiver: (receiver TypeId, type-argument entry id, owner
    /// hash, index) → (owner, bound element). The owner is compared on a hit.
    pub type_param_elem_memo: parking_lot::Mutex<rustc_hash::FxHashMap<
        (u32, u32, u64, u32), (Option<Box<str>>, (Option<TypeParamElem>, Option<ElemType>))>,
    >,
    /// `new T[n]` element name for a receiver when the element carries class-level markers
    /// only: (element, receiver TypeId, type-argument entry id) → the bound element.
    pub array_elem_memo: parking_lot::Mutex<rustc_hash::FxHashMap<(usize, u32, u32), ElemType>>,
}

impl ThreadRuntimeState {
    pub fn new() -> Self {
        Self {
            subclass_memo: Default::default(),
            isa_cache: super::dispatch::isa_cache::IsaCache::new(),
            type_lookup_cache: Default::default(),
            fn_lookup_cache: Default::default(),
            inst_isa_memo: Default::default(),
            type_param_elem_memo: Default::default(),
            array_elem_memo: Default::default(),
        }
    }

    /// Forget every answer this thread cached. A module (re)load can change any name to
    /// definition mapping, so the loader invalidates the state as a whole rather than
    /// reaching into the caches; a cache added here is cleared with the rest.
    pub(crate) fn invalidate_all(&self) {
        self.subclass_memo.lock().clear();
        self.isa_cache.clear();
        self.type_lookup_cache.lock().clear();
        self.fn_lookup_cache.lock().clear();
        self.inst_isa_memo.lock().clear();
        self.type_param_elem_memo.lock().clear();
        self.array_elem_memo.lock().clear();
    }
}

impl RuntimeState {
    pub(crate) fn invalidate_reflection_attributes(&self, heap: &crate::gc::Heap, id: super::ids::tokens::TypeId) {
        self.reflection_types.invalidate_attributes(heap, id);
    }

    pub fn current_type_desc(&self, declaration: Arc<crate::object::TypeDesc>) -> Arc<crate::object::TypeDesc> {
        self.types.get_arc(declaration.id).unwrap_or(declaration)
    }
    pub fn callable_fn(&self, id: super::ids::tokens::FnId) -> Option<&super::Function> {
        self.module.as_ref()?;
        self.funcs.get(id)
    }
}
