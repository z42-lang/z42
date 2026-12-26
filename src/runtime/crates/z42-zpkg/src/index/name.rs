//! Name to slot lookup after a field or virtual-call inline cache miss.
//!
//! Small tables use a linear scan with no hashing. Wide tables keep the same
//! insertion order and boxed keys, with an index for repeated lookups and
//! overrides. Slots are values, not positions: interface aliases may share one.

use indexmap::IndexMap;
use rustc_hash::FxBuildHasher;
use std::fmt;

const INDEXED_FROM: usize = 32;
type OrderedSlots = IndexMap<Box<str>, usize, FxBuildHasher>;

#[derive(Clone)]
enum Storage {
    Linear(Vec<(Box<str>, usize)>),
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

    /// Replace in place on duplicates, preserving the original key's position.
    pub fn insert(&mut self, name: String, slot: usize) -> Option<usize> {
        let entries = match &mut self.entries {
            Storage::Indexed(entries) => return entries.insert(name.into_boxed_str(), slot),
            Storage::Linear(entries) => entries,
        };
        for (key, value) in entries.iter_mut() {
            if key.as_ref() == name {
                return Some(std::mem::replace(value, slot));
            }
        }
        if entries.len() + 1 < INDEXED_FROM {
            entries.push((name.into_boxed_str(), slot));
        } else {
            let mut indexed = OrderedSlots::with_capacity_and_hasher(INDEXED_FROM, FxBuildHasher);
            indexed.extend(entries.drain(..));
            indexed.insert(name.into_boxed_str(), slot);
            self.entries = Storage::Indexed(Box::new(indexed));
        }
        None
    }

    /// Iterate pairs in first-insertion order, including aliases.
    pub fn iter(&self) -> impl Iterator<Item = (&str, usize)> + '_ {
        (0..self.len()).map(|i| {
            let (key, slot) = match &self.entries {
                Storage::Linear(entries) => (&entries[i].0, &entries[i].1),
                Storage::Indexed(entries) => entries.get_index(i).unwrap(),
            };
            (key.as_ref(), *slot)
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
            index.insert(name, slot);
        }
        index
    }
}

#[cfg(test)]
#[path = "name_tests.rs"]
mod name_index_tests;
