//! `StrTable` — the VM's string-literal identity: every `ConstStr` operand the VM can
//! execute is a dense id into this table, and once an id has been executed its interned
//! GC string is a lock-free read (P1-2 PR 7).
//!
//! **Id space** — one per VM, append-only, ids never reused:
//! - **Entry module** (`VmCore.module`): ids `0..n` are its `string_pool` indices. Their
//!   slots carry no text; it is read from the module (the table holds a clone of the
//!   module's `Arc`).
//! - **Lazily loaded packages**: the loader appends a package's whole pool in one block
//!   via [`StrTable::append_module`]. Each linked function stores the returned first id
//!   as `str_base`. Lowering resolves `ConstStr.idx` with `Function::resolve_str_id`. Installing a
//!   loader again (tests only) keeps appending, so an operand of a function the old
//!   loader registered still names its own text.
//! - **Reserved ids** ([`StrTable::reserve`]): a loader numbers its packages from its
//!   `main_pool_len`; on a VM without an entry module (unit tests) the ids below it get
//!   empty slots, which resolve to nothing.
//!
//! **Interned strings**: a slot's `gc` is set once, by the first `ConstStr` of that id on
//! any thread of the VM (`exec::ops::const_string::load`). The decision is made under the `roots`
//! lock, which records the string in the table's root set (scanned by the external root
//! scanner, so an interned string lives as long as the VM). The string is allocated
//! *before* the lock is taken — the allocator may take heap locks, and the scanner takes
//! `roots` from inside a collection — so two threads executing a fresh id at once may
//! both allocate; the loser drops its copy (unreachable garbage) and returns the winner's.
//! No collection can run between the allocation and the publish: both happen inside one
//! instruction, never across a safepoint.
//!
//! GC strings belong to one heap, so the table is per VM (`VmCore.strings`), never in
//! metadata that VMs could share. Threads of one VM see the same interned string for an
//! id; two VMs never share one. String identity is not observable from z42
//! (`ReferenceEquals` is false for strings, strings take no identity hash or weak
//! reference), so sharing across threads changes nothing a program can see.
//!
//! Memory ordering: a slot is published by [`SegVec`]'s Release store of its length;
//! `gc` is a `OnceLock` (Release on set, Acquire on read), so a reader that sees the
//! handle sees the string's bytes.

use std::ptr::NonNull;
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;

use crate::metadata::Module;
use crate::metadata::ids::seg_vec::SegVec;
use crate::object::Str;
use crate::zpkg::image::ModuleData;
use crate::zpkg::reader::LazyStrings;

/// Each variant keeps its text on the heap, stable even when the owners vector grows.
enum LiteralPool {
    Image(Arc<ModuleData>),
    Packed(Arc<LazyStrings>),
    Owned(Vec<String>),
}

/// One string id.
struct StrSlot {
    /// Non-owning UTF-8 slice kept alive by `StrTable::pools`. `None` for entry-module
    /// ids (read from `StrTable::entry`) and for reserved ids.
    text_ptr: Option<NonNull<u8>>,
    text_len: usize,
    /// The interned GC string, set by the first execution.
    gc: OnceLock<Str>,
}

// SAFETY: `text_ptr` points to immutable UTF-8 bytes owned by `StrTable::pools`,
// which outlives `StrTable::slots` (declared after `slots`).
unsafe impl Send for StrSlot {}
unsafe impl Sync for StrSlot {}

impl StrSlot {
    fn entry_or_reserved() -> Self {
        Self { text_ptr: None, text_len: 0, gc: OnceLock::new() }
    }

    fn from_slice(s: &str) -> Self {
        // SAFETY: Rust string slices always have a non-null pointer (even when empty).
        let ptr = NonNull::new(s.as_ptr() as *mut u8);
        Self { text_ptr: ptr, text_len: s.len(), gc: OnceLock::new() }
    }
}

/// See the module doc.
pub struct StrTable {
    slots: SegVec<StrSlot>,
    entry: Option<Arc<Module>>,
    /// Every interned string, in publication order — the table's GC roots. Also the
    /// lock under which a slot's `gc` is decided.
    roots: Mutex<Vec<Str>>,
    /// Append-only owners of published slices. Declared after `slots` so slots drop first.
    pools: Mutex<Vec<LiteralPool>>,
}

impl StrTable {
    /// Build the table with the entry module's pool as ids `0..n`.
    pub(crate) fn new(entry: Option<Arc<Module>>) -> Self {
        let slots = SegVec::new();
        if let Some(m) = &entry {
            let first = slots.extend_with(m.string_pool.len(), |_| StrSlot::entry_or_reserved());
            assert_eq!(first, Some(0), "StrTable: entry module exceeds the string id space");
        }
        Self {
            slots,
            entry,
            roots: Mutex::new(Vec::new()),
            pools: Mutex::new(Vec::new()),
        }
    }

    /// Is `module` this table's entry module (ids `0..n` are its pool indices)?
    #[inline]
    pub(crate) fn is_entry(&self, module: &Module) -> bool {
        self.entry.as_deref().is_some_and(|m| std::ptr::eq(m, module))
    }

    /// Number of ids (entry + reserved + appended).
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Grow the id space to at least `n` with empty slots (see the module doc). Called
    /// when a loader is attached — never concurrently with [`Self::append_module`], which runs
    /// under the same loader's write lock.
    pub(crate) fn reserve(&self, n: usize) {
        let len = self.slots.len();
        if n > len {
            let first = self.slots.extend_with(n - len, |_| StrSlot::entry_or_reserved());
            debug_assert_eq!(first, Some(len), "StrTable::reserve raced an append");
        }
    }

    /// Return the package's `str_base`. Only a shared image needs the whole module
    /// to keep its literals alive. A unique module can release its classes and index.
    pub(crate) fn append_module(&self, data: Arc<ModuleData>, packed: Option<&Arc<LazyStrings>>) -> Option<u32> {
        if data.string_pool.is_empty() {
            return u32::try_from(self.slots.len()).ok();
        }
        let pool = match Arc::try_unwrap(data) {
            Err(image) => LiteralPool::Image(image),
            Ok(data) => {
                // Module literals are editable before registration. The original STRS
                // table is interchangeable only if every index still names the same text.
                match packed {
                    Some(pool) if pool.iter().eq(data.string_pool.iter().map(String::as_str)) => {
                        LiteralPool::Packed(Arc::clone(pool))
                    }
                    _ => LiteralPool::Owned(data.string_pool),
                }
            }
        };
        self.append_pool(pool)
    }

    /// Direct package loads never expose a mutable copy of the STRS entries.
    pub(crate) fn append_packed(&self, pool: Arc<LazyStrings>) -> Option<u32> {
        if pool.iter().len() == 0 {
            return u32::try_from(self.slots.len()).ok();
        }
        self.append_pool(LiteralPool::Packed(pool))
    }

    fn append_pool(&self, pool: LiteralPool) -> Option<u32> {
        fn publish<'a>(slots: &SegVec<StrSlot>, mut entries: impl ExactSizeIterator<Item = &'a str>) -> Option<usize> {
            slots.extend_with(entries.len(), |_| {
                entries.next().map_or_else(StrSlot::entry_or_reserved, StrSlot::from_slice)
            })
        }

        let mut pools = self.pools.lock();
        pools.push(pool);
        let first = match pools.last()? {
            LiteralPool::Image(image) => publish(&self.slots, image.string_pool.iter().map(String::as_str)),
            LiteralPool::Packed(strings) => publish(&self.slots, strings.iter()),
            LiteralPool::Owned(strings) => publish(&self.slots, strings.iter().map(String::as_str)),
        };
        let Some(first) = first else {
            // extend_with failed before publishing any slots.
            pools.pop();
            return None;
        };
        u32::try_from(first).ok()
    }

    #[cfg(test)]
    pub(crate) fn append(&self, pool: Vec<String>) -> Option<u32> {
        self.append_pool(LiteralPool::Owned(pool))
    }

    /// The text of `id`, or `None` for an unknown or reserved id.
    pub fn text(&self, id: u32) -> Option<&str> {
        let slot = self.slots.get(id as usize)?;
        self.text_of(id, slot)
    }

    fn text_of<'a>(&'a self, id: u32, slot: &'a StrSlot) -> Option<&'a str> {
        match slot.text_ptr {
            Some(ptr) => {
                // SAFETY: `ptr` / `text_len` came from an immutable `str` inside a pool kept
                // alive for the full lifetime of `self`.
                let bytes = unsafe { std::slice::from_raw_parts(ptr.as_ptr(), slot.text_len) };
                Some(unsafe { std::str::from_utf8_unchecked(bytes) })
            }
            None => self.entry.as_ref()?.string_pool.get(id as usize).map(String::as_str),
        }
    }

    /// Lock-free: the interned string of `id`, if an execution has made it yet.
    #[inline]
    pub fn get(&self, id: u32) -> Option<Str> {
        self.slots.get(id as usize)?.gc.get().copied()
    }

    /// The interned string of `id`, making it with `alloc` on the first call. `None` for
    /// an unknown or reserved id. A hit takes no lock and hashes nothing.
    #[inline]
    pub(crate) fn get_or_intern(&self, id: u32, alloc: impl FnOnce(&str) -> Str) -> Option<Str> {
        let slot = self.slots.get(id as usize)?;
        match slot.gc.get() {
            Some(s) => Some(*s),
            None => self.intern_slow(id, slot, alloc),
        }
    }

    #[cold]
    fn intern_slow(&self, id: u32, slot: &StrSlot, alloc: impl FnOnce(&str) -> Str) -> Option<Str> {
        let fresh = alloc(self.text_of(id, slot)?);
        let mut roots = self.roots.lock();
        if let Some(s) = slot.gc.get() {
            // Another thread published first; `fresh` is unreachable garbage.
            return Some(*s);
        }
        // Cannot fail: `gc` is only ever set under `roots`, and it was empty just now.
        let _ = slot.gc.set(fresh);
        roots.push(fresh);
        Some(fresh)
    }

    /// Visit every interned string (the table's GC roots). Called by the root scanners,
    /// inside a GC pause.
    pub(crate) fn scan_roots(&self, mut visit: impl FnMut(Str)) {
        for s in self.roots.lock().iter() {
            visit(*s);
        }
    }

    /// Number of interned strings.
    #[cfg(test)]
    pub(crate) fn interned_count(&self) -> usize {
        self.roots.lock().len()
    }
}

#[cfg(test)]
#[path = "str_table_tests.rs"]
mod str_table_tests;
