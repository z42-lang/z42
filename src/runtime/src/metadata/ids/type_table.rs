//! `TypeTable` — the VM's type identity: `TypeId` → descriptor, lock-free reads.
//!
//! `TypeId`s are **process-global** (drawn from `tokens::alloc_type_id_block` when a
//! module's type registry is built), so one VM sees a sparse subset of the id space;
//! the table is a [`SparseSegTable`] indexed by the bare id. Registration:
//!
//! - **Entry module**: every descriptor in `module.type_registry`, when the `VmCore`
//!   is built ([`TypeTable::new`]).
//! - **Lazily loaded packages**: the loader publishes its whole type registry after
//!   each step that changes it — a package load (after the inheritance fixup has
//!   run), a type-registry seed, a base-chain fixup ([`TypeTable::publish`] via
//!   `LazyLoader::publish_types`). A first publish happens after the package's own
//!   fixup pass, so a fresh descriptor is still uniquely owned there and the fixup
//!   mutates it in place.
//!
//! A slot holds the **latest version** of its type. `try_fixup_inheritance` may
//! replace a registry entry with a merged copy (`Arc::make_mut` clone-on-write) that
//! keeps the same id and name; publishing it repoints the slot. Every published
//! version stays alive in `own` until the table drops, so a `&TypeDesc` from
//! [`TypeTable::get`] never dangles. A descriptor with a *different* name under a
//! taken id is refused (first-wins, logged) — ids are unique per type, so that only
//! happens if the allocator invariant is broken.
//!
//! Entry-module fallback descriptors (`register_fallback`) assign a slot-backed `TypeId`
//! without entering `entry_by_name` / `lazy_by_name`, so `isa_cache` and inline caches can
//! key them while `id_of` / `get_by_name` still defer to declared types. Not registered:
//! transient non-entry fallback descriptors (`make_fallback_type_desc`, `id == UNRESOLVED`),
//! the corelib native-handle singletons (process statics with `UNRESOLVED` ids), and types
//! of modules held only by an isolated load context (`loader::contexts`). Published types
//! are indexed by FQ name (`id_of` / `get_by_name`, preferring entry-module types lock-free
//! before lazily published ones; `reset_lazy_names` clears the lazy name index on loader swap).
//!
//! **Target name keys** ([`TypeTable::name_key`]): a type test whose target names no
//! registered type (an erased generic `Demo.GBox`, an arity-mangled `GBox$1`, an
//! interface whose package is not loaded) still needs a key in the `TypeId` space for
//! `isa_cache`. Such a name gets an id from the same allocator, reserved for that name
//! (first-wins, never reused, never given to a descriptor). See `tokens::TypeKeyCell`.
//!
//! Memory ordering: the slot pointer is stored with Release after the `Arc` is pushed
//! onto `own`, and loaded with Acquire, so a reader that sees the pointer sees the
//! descriptor's contents.

use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use parking_lot::{Mutex, RwLock};
use rustc_hash::FxHashMap;

use crate::metadata::Module;
use crate::metadata::ids::seg_vec::SparseSegTable;
use crate::object::tokens::{alloc_type_id_block, TypeId};
use crate::object::TypeDesc;

/// One id's slot: null until the id is registered in this table.
#[derive(Default)]
struct TypeSlot {
    desc: AtomicPtr<TypeDesc>,
}

/// A VM has one entry module. Keep its fallback bindings separate from declared names.
pub(crate) type EntryFallbacks = FxHashMap<Box<str>, Arc<OnceLock<Arc<TypeDesc>>>>;

/// See the module doc.
#[derive(Default)]
pub struct TypeTable {
    slots: SparseSegTable<TypeSlot>,
    /// Every published descriptor version (keeps the slot pointers valid).
    own:   Mutex<Vec<Arc<TypeDesc>>>,
    /// Number of registered ids.
    count: AtomicUsize,
    /// Monotonic counter bumped on every type insertion or lazy-name reset so thread-local
    /// negative/provisional target-key caches know when new declarations may have appeared.
    reg_epoch: AtomicUsize,
    /// Entry-module FQ name → id (immutable after construction; lock-free reads).
    entry_by_name: FxHashMap<Box<str>, TypeId>,
    entry_fallbacks: Mutex<EntryFallbacks>,
    /// Lazily-published FQ name → id (first-wins; cleared by `reset_lazy_names`).
    lazy_by_name: RwLock<FxHashMap<Box<str>, TypeId>>,
    /// Target names that named no registered type when first keyed → reserved id.
    names: RwLock<FxHashMap<Box<str>, u32>>,
}

impl TypeTable {
    /// Build the table and register the entry module's type registry.
    pub(crate) fn new(entry: Option<&Module>) -> Self {
        let mut t = Self::default();
        if let Some(m) = entry {
            for td in m.type_registry.values() {
                if t.publish_inner(td, true) {
                    t.entry_by_name.entry(td.name.as_str().into()).or_insert(td.id);
                }
            }
        }
        t
    }

    /// Number of registered ids.
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }

    /// Monotonic type-registration epoch (bumped whenever lazy types are inserted or published).
    #[inline]
    pub(crate) fn reg_epoch(&self) -> usize {
        self.reg_epoch.load(Ordering::Relaxed)
    }

    /// Notify that a lazy loader inserted a type declaration prior to `publish`.
    #[inline]
    pub(crate) fn note_type_registration(&self) {
        self.reg_epoch.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Lock-free: the latest registered version of type `id`, or `None` when this
    /// VM has not registered it (another VM's type, a reserved name key, a transient
    /// descriptor's `UNRESOLVED`).
    #[inline]
    pub fn get(&self, id: TypeId) -> Option<&TypeDesc> {
        let p = self.slots.get(id.0 as usize)?.desc.load(Ordering::Acquire);
        // SAFETY: a non-null slot pointer comes from an `Arc` held in `self.own`,
        // which only grows while `self` lives.
        (!p.is_null()).then(|| unsafe { &*p })
    }

    pub(crate) fn is_current(&self, descriptor: &TypeDesc) -> bool {
        self.get(descriptor.id)
            .is_some_and(|current| std::ptr::eq(current, descriptor))
    }

    /// Clone the current published descriptor without copying its metadata.
    /// Every pointer returned by `get` comes from an Arc retained in `own`.
    pub(crate) fn get_arc(&self, id: TypeId) -> Option<Arc<TypeDesc>> {
        let descriptor = self.get(id)? as *const TypeDesc;
        // SAFETY: `self` keeps every published Arc alive for this entire call.
        // Acquire in `get` observes publication before incrementing the count.
        unsafe {
            Arc::increment_strong_count(descriptor);
            Some(Arc::from_raw(descriptor))
        }
    }

    /// Resolve an already-published type's `TypeId` by FQ name, preferring the
    /// entry module (lock-free) before lazily-published packages.
    pub(crate) fn id_of(&self, name: &str) -> Option<TypeId> {
        if let Some(&id) = self.entry_by_name.get(name) {
            return Some(id);
        }
        self.lazy_by_name.read().get(name).copied()
    }

    /// Resolve the latest published version of an already-registered type by FQ name
    /// without triggering lazy loads or reading `LazyLoader`.
    pub(crate) fn get_by_name(&self, name: &str) -> Option<Arc<TypeDesc>> {
        self.id_of(name).and_then(|id| self.get_arc(id))
    }

    /// Clear the lazy-loader name index when a loader is replaced or uninstalled
    /// (mirrors [`super::FuncTable::reset_lazy_names`]). Existing id slots stay valid.
    pub(crate) fn reset_lazy_names(&self) {
        self.lazy_by_name.write().clear();
        self.note_type_registration();
    }

    /// Register `td` under its id, or repoint the slot at this newer version of the
    /// same type. Returns `true` when the slot changed. No-op for `UNRESOLVED` ids and
    /// when the slot already points at `td`; refuses a different type under a taken id.
    pub fn publish(&self, td: &Arc<TypeDesc>) -> bool {
        self.publish_inner(td, false)
    }

    fn publish_inner(&self, td: &Arc<TypeDesc>, is_entry: bool) -> bool {
        if !td.id.is_resolved() || td.id.is_import() {
            return false;
        }
        let Some(slot) = self.slots.get_or_init(td.id.0 as usize) else { return false };
        let new = Arc::as_ptr(td) as *mut TypeDesc;
        if slot.desc.load(Ordering::Acquire) == new {
            return false;
        }
        let mut own = self.own.lock();
        // Under `own`'s lock: publishers are serialized, so load → store cannot race.
        let cur = slot.desc.load(Ordering::Relaxed);
        if cur == new {
            return false;
        }
        if !cur.is_null() {
            // SAFETY: as in `get`.
            let prev = unsafe { &*cur };
            if prev.name != td.name {
                crate::tracing::error!(
                    "TypeId {} is registered as `{}`; refusing `{}` under the same id \
                     (TypeIds must be process-unique, see tokens::alloc_type_id_block)",
                    td.id.0, prev.name, td.name
                );
                return false;
            }
        } else {
            self.count.fetch_add(1, Ordering::Relaxed);
        }
        own.push(Arc::clone(td));
        slot.desc.store(new, Ordering::Release);
        drop(own);
        if !is_entry && !self.entry_by_name.contains_key(td.name.as_str()) {
            let mut by_name = self.lazy_by_name.write();
            by_name.entry(td.name.as_str().into()).or_insert(td.id);
        }
        self.note_type_registration();
        true
    }

    /// Only called for the VM's entry module, after normal name lookup missed.
    pub(crate) fn cached_entry_fallback(&self, module: &Module, name: &str) -> Arc<TypeDesc> {
        self.entry_fallback_with(name, || {
            crate::metadata::dispatch::make_fallback_type_desc(module, name)
        })
    }

    fn entry_fallback_with(&self, name: &str, build: impl FnOnce() -> TypeDesc) -> Arc<TypeDesc> {
        let cell = {
            let mut map = self.entry_fallbacks.lock();
            if let Some(cell) = map.get(name) {
                if let Some(td) = cell.get() {
                    return Arc::clone(td);
                }
                Arc::clone(cell)
            } else {
                let cell = Arc::new(OnceLock::new());
                map.insert(name.into(), Arc::clone(&cell));
                cell
            }
        };
        // Construction, registration and waiting all happen outside the map lock.
        // A late initializer can only fill the cell it obtained before a reload.
        Arc::clone(cell.get_or_init(|| self.register_fallback(build())))
    }

    pub(crate) fn detach_entry_fallbacks(&self) -> EntryFallbacks {
        std::mem::take(&mut *self.entry_fallbacks.lock())
    }

    /// Assign a fresh resolved `TypeId` to an entry-module fallback descriptor and retain it
    /// in `slots` / `own` without publishing into `entry_by_name` or `lazy_by_name`.
    fn register_fallback(&self, mut desc: TypeDesc) -> Arc<TypeDesc> {
        let id = TypeId(alloc_type_id_block(1));
        desc.id = id;
        let td = Arc::new(desc);
        if let Some(slot) = self.slots.get_or_init(id.0 as usize) {
            let new = Arc::as_ptr(&td) as *mut TypeDesc;
            let mut own = self.own.lock();
            own.push(Arc::clone(&td));
            self.count.fetch_add(1, Ordering::Relaxed);
            slot.desc.store(new, Ordering::Release);
        }
        td
    }

    /// The key reserved for type-test target `name` (allocated on first ask). Cold
    /// path: callers cache the result per site (`tokens::TypeKeyCell`).
    pub fn name_key(&self, name: &str) -> u32 {
        if let Some(&k) = self.names.read().get(name) {
            return k;
        }
        *self.names.write().entry(name.into()).or_insert_with(|| alloc_type_id_block(1))
    }
}

impl std::fmt::Debug for TypeTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypeTable").field("len", &self.len()).finish()
    }
}

impl crate::object::TypeDescriptorTable for TypeTable {
    fn contains_type(&self, id: TypeId) -> bool {
        self.get(id).is_some()
    }

    fn get_type_arc(&self, id: TypeId) -> Option<Arc<TypeDesc>> {
        self.get_arc(id)
    }
}

#[cfg(test)]
#[path = "type_table_tests.rs"]
mod type_table_tests;
