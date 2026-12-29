//! Name to slot lookup after a field or virtual-call inline cache miss.
//!
//! Small tables use a linear scan with no hashing. Wide tables keep the same
//! insertion order and boxed keys, with an index for repeated lookups and
//! overrides. Slots are values, not positions: interface aliases may share one.

use indexmap::IndexMap;
use rustc_hash::{FxBuildHasher, FxHashSet};
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};

const INDEXED_FROM: usize = 32;
const MAX_INTERNED_SYMBOL_LEN: usize = 128;
type OrderedSlots = IndexMap<Arc<str>, usize, FxBuildHasher>;

/// Process-wide deduplicated `Arc<str>` pool for bounded member names, method keys, and type tags.
///
/// Cache hits probe `FxHashSet<Arc<str>>` by `&str` (`Arc<str>: Borrow<str>`) under a shared read
/// lock with zero heap allocation; inheritance clones share `Arc<str>` via atomic refcount bumps.
pub fn intern_symbol(s: &str) -> Arc<str> {
    static EMPTY: OnceLock<Arc<str>> = OnceLock::new();
    static POOL: OnceLock<RwLock<FxHashSet<Arc<str>>>> = OnceLock::new();

    if s.is_empty() {
        return Arc::clone(EMPTY.get_or_init(|| Arc::from("")));
    }
    if s.len() > MAX_INTERNED_SYMBOL_LEN {
        return Arc::from(s);
    }
    let pool = POOL.get_or_init(|| RwLock::new(FxHashSet::default()));
    if let Some(existing) = pool
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(s)
        .cloned()
    {
        return existing;
    }
    let mut w = pool.write().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = w.get(s).cloned() {
        return existing;
    }
    let arc: Arc<str> = Arc::from(s);
    w.insert(Arc::clone(&arc));
    arc
}

#[derive(Clone)]
enum Storage {
    Linear(Vec<(Arc<str>, usize)>),
    // The extra allocation belongs only to wide tables. Each TypeDesc embeds
    // two NameIndexes, including types without fields or virtual methods.
    Indexed(Box<OrderedSlots>),
}

/// Insertion-ordered field or method name to slot map.
#[derive(Clone)]
pub struct NameIndex {
    entries: Storage,
}

impl Default for NameIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl NameIndex {
    #[inline]
    pub fn new() -> Self {
        Self {
            entries: Storage::Linear(Vec::new()),
        }
    }

    /// Use the expected width to avoid rebuilding a known-wide table.
    pub fn with_capacity(cap: usize) -> Self {
        let entries = if cap < INDEXED_FROM {
            Storage::Linear(Vec::with_capacity(cap))
        } else {
            Storage::Indexed(Box::new(OrderedSlots::with_capacity_and_hasher(
                cap,
                FxBuildHasher,
            )))
        };
        Self { entries }
    }

    #[inline]
    pub fn len(&self) -> usize {
        match &self.entries {
            Storage::Linear(entries) => entries.len(),
            Storage::Indexed(entries) => entries.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get(&self, name: &str) -> Option<&usize> {
        match &self.entries {
            Storage::Linear(entries) => {
                for (key, slot) in entries {
                    if key.as_ref() == name {
                        return Some(slot);
                    }
                }
                None
            }
            Storage::Indexed(entries) => entries.get(name),
        }
    }

    #[inline]
    pub fn contains_key(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Insert an already-shared `Arc<str>` key without re-allocating or re-interning.
    pub fn insert_arc(&mut self, name: Arc<str>, slot: usize) -> Option<usize> {
        let entries = match &mut self.entries {
            Storage::Indexed(entries) => return entries.insert(name, slot),
            Storage::Linear(entries) => entries,
        };
        for (key, value) in entries.iter_mut() {
            if key.as_ref() == name.as_ref() {
                return Some(std::mem::replace(value, slot));
            }
        }
        if entries.len() + 1 < INDEXED_FROM {
            entries.push((name, slot));
        } else {
            let mut indexed = OrderedSlots::with_capacity_and_hasher(INDEXED_FROM, FxBuildHasher);
            indexed.extend(entries.drain(..));
            indexed.insert(name, slot);
            self.entries = Storage::Indexed(Box::new(indexed));
        }
        None
    }

    /// Insert a `&str` key directly into the interned symbol pool without allocating an intermediate `String`.
    #[inline]
    pub fn insert_str(&mut self, name: &str, slot: usize) -> Option<usize> {
        self.insert_arc(intern_symbol(name), slot)
    }

    /// Replace in place on duplicates, preserving the original key's position.
    #[inline]
    pub fn insert(&mut self, name: String, slot: usize) -> Option<usize> {
        self.insert_str(&name, slot)
    }

    /// Iterate pairs in first-insertion order, including aliases.
    pub fn iter(&self) -> impl Iterator<Item = (&str, usize)> + '_ {
        (0..self.len()).filter_map(|i| match &self.entries {
            Storage::Linear(entries) => entries.get(i).map(|(k, v)| (k.as_ref(), *v)),
            Storage::Indexed(entries) => entries.get_index(i).map(|(k, v)| (k.as_ref(), *v)),
        })
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> + '_ {
        self.iter().map(|(key, _)| key)
    }
}

impl fmt::Debug for NameIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

impl FromIterator<(String, usize)> for NameIndex {
    fn from_iter<I: IntoIterator<Item = (String, usize)>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let mut index = Self::with_capacity(iter.size_hint().0);
        for (name, slot) in iter {
            index.insert_str(&name, slot);
        }
        index
    }
}

impl NameIndex {
    /// Construct a `NameIndex` from pre-interned `(Arc<str>, usize)` pairs without ambiguity against `FromIterator<(String, usize)>`.
    pub fn from_arc_iter<I: IntoIterator<Item = (Arc<str>, usize)>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let mut index = Self::with_capacity(iter.size_hint().0);
        for (name, slot) in iter {
            index.insert_arc(name, slot);
        }
        index
    }
}

#[cfg(test)]
#[path = "name_tests.rs"]
mod name_index_tests;
