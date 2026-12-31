//! Reflection objects and projection identities indexed within one VM.
use crate::gc::{Heap, WeakRef};
use crate::object::{identity::AssemblyId, MethodDeclarationKey, MethodProjectionKey, ObjRef, ReflectedTypeKey, Value};
use crate::object::tokens::{FnId, TypeId};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::collections::HashSet;
use std::sync::Arc;

/// Rehash only sparse, large indexes during unload. Leave room for the next
/// set of projections without retaining a plugin's peak for the VM lifetime.
pub(crate) fn unload_index_target(len: usize, capacity: usize) -> Option<usize> {
    (capacity >= 1024 && len < capacity / 4).then(|| 2 * len)
}

struct CachedType {
    object: WeakRef,
    // Identity cookies only: comparison never dereferences these unrooted handles.
    arguments: Vec<ObjRef>,
}

/// Lookup and publication compare only the explicit Type objects, in order.
pub(crate) fn projection_objects(values: &[Value]) -> impl Iterator<Item = ObjRef> + '_ {
    values.iter().filter_map(|value| match value {
        Value::Object(object) => Some(*object),
        _ => None,
    })
}

impl CachedType {
    fn arguments_match(&self, mut arguments: impl Iterator<Item = ObjRef>) -> bool {
        self.arguments.iter().all(|a| arguments.next().is_some_and(|b| ObjRef::ptr_eq(a, &b)))
            && arguments.next().is_none()
    }
}

#[derive(Default)]
pub struct ReflectionTypes {
    types: Mutex<FxHashMap<ReflectedTypeKey, CachedType>>,
}

impl ReflectionTypes {
    pub(crate) fn reclaim(&self, ids: &HashSet<TypeId>) {
        if !ids.is_empty() {
            let mut entries = self.types.lock();
            entries.retain(|key, _| !key.depends_on(ids));
            if let Some(target) = unload_index_target(entries.len(), entries.capacity()) {
                entries.shrink_to(target);
            }
        }
    }

    pub(crate) fn get(
        &self,
        heap: &Heap,
        key: &ReflectedTypeKey,
        related: &[Value],
    ) -> Option<Value> {
        let mut entries = self.types.lock();
        let cached = entries.get(key)?;
        if cached.arguments_match(projection_objects(related)) {
            if let Some(value) = heap.upgrade_weak(&cached.object) {
                return Some(value);
            }
        }
        entries.remove(key);
        None
    }

    pub(crate) fn publish(
        &self,
        heap: &Heap,
        key: ReflectedTypeKey,
        arguments: Vec<ObjRef>,
        value: Value,
    ) -> Value {
        let Some(weak) = heap.make_weak(&value) else {
            return value;
        };
        let mut entries = self.types.lock();
        if let Some(existing) = entries
            .get(&key)
            .filter(|cached| cached.arguments_match(arguments.iter().copied()))
            .and_then(|cached| heap.upgrade_weak(&cached.object))
        {
            return existing;
        }
        entries.insert(
            key,
            CachedType {
                object: weak,
                arguments,
            },
        );
        value
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) enum MemberKey {
    Type(ReflectedTypeKey),
    Method(MethodProjectionKey),
    Constructor(MethodProjectionKey),
    Field { owner: ReflectedTypeKey, index: usize, is_static: bool },
    Property {
        owner: ReflectedTypeKey,
        name: Arc<str>,
        getter: Option<MethodDeclarationKey>,
        setter: Option<MethodDeclarationKey>,
        assembly: AssemblyId,
    },
    Parameter { owner: i64, position: usize },
}

#[derive(Default)]
pub(crate) struct ReflectionMembers(Mutex<MemberIndex>);

#[derive(Default)]
struct MemberIndex {
    by_key: FxHashMap<Arc<MemberKey>, i64>,
    /// Monotonic slot window indexed by `((-handle - 1) as u64 - base)` — eliminates
    /// the second `FxHashMap` while guaranteeing handles are strictly decreasing and never reused.
    slots: std::collections::VecDeque<Option<Arc<MemberKey>>>,
    base: u64,
    next_id: u64,
    live_count: usize,
}

impl MemberIndex {
    #[inline]
    fn slot_index(&self, handle: i64) -> Option<usize> {
        if handle >= 0 {
            return None;
        }
        let id = u64::try_from(-(handle.checked_add(1)?)).ok()?;
        let rel = id.checked_sub(self.base)?;
        usize::try_from(rel).ok()
    }

    #[inline]
    fn handle_for_id(id: u64) -> i64 {
        -(id as i64) - 1
    }

    fn compact(&mut self) {
        while matches!(self.slots.front(), Some(None)) {
            self.slots.pop_front();
            self.base += 1;
        }
        while matches!(self.slots.back(), Some(None)) {
            self.slots.pop_back();
        }
        if let Some(target) = unload_index_target(self.slots.len(), self.slots.capacity()) {
            self.slots.shrink_to(target);
        }
    }
}

impl ReflectionMembers {
    pub(crate) fn intern(&self, key: MemberKey) -> i64 {
        if let MemberKey::Method(MethodProjectionKey {
            declaration: MethodDeclarationKey::Function(id),
            declaring_type: None,
            arguments: None,
            assembly: AssemblyId::ROOT,
        }) = &key {
            return i64::from(id.0) + 1;
        }
        let mut index = self.0.lock();
        if let Some(&handle) = index.by_key.get(&key) {
            return handle;
        }
        // Positive handles are dense FnIds, zero is reserved for unmanaged objects,
        // negative handles are strictly decreasing monotonic IDs backed by `slots`.
        let id = index.next_id;
        index.next_id = id.checked_add(1).expect("reflection handle space exhausted");
        if index.slots.is_empty() {
            index.base = id;
        }
        let rel = (id - index.base) as usize;
        if index.slots.len() < rel {
            index.slots.resize(rel, None);
        }
        let key = Arc::new(key);
        index.slots.push_back(Some(key.clone()));
        index.live_count += 1;
        let handle = MemberIndex::handle_for_id(id);
        index.by_key.insert(key, handle);
        handle
    }

    pub(crate) fn get(&self, handle: i64) -> Option<Arc<MemberKey>> {
        let index = self.0.lock();
        let slot = index.slot_index(handle)?;
        index.slots.get(slot).and_then(|entry| entry.clone())
    }

    pub(crate) fn function(handle: i64) -> Option<FnId> {
        handle.checked_sub(1).and_then(|id| u32::try_from(id).ok()).map(FnId)
    }

    pub(crate) fn method(&self, handle: i64) -> Option<MethodProjectionKey> {
        if let Some(id) = Self::function(handle) {
            return Some(MethodProjectionKey {
                declaration: MethodDeclarationKey::Function(id),
                declaring_type: None,
                arguments: None,
                assembly: AssemblyId::ROOT,
            });
        }
        match self.get(handle)?.as_ref() {
            MemberKey::Method(key) | MemberKey::Constructor(key) => Some(key.clone()),
            _ => None,
        }
    }

    pub(crate) fn reclaim(&self, assemblies: &HashSet<AssemblyId>, types: &HashSet<TypeId>) {
        if assemblies.is_empty() && types.is_empty() {
            return;
        }
        let mut index = self.0.lock();
        let base = index.base;
        let mut retired: HashSet<i64> = index
            .slots
            .iter()
            .enumerate()
            .filter_map(|(offset, entry)| {
                let key = entry.as_ref()?;
                key.depends_on(assemblies, types)
                    .then_some(MemberIndex::handle_for_id(base + offset as u64))
            })
            .collect();
        let parameters: Vec<_> = index
            .slots
            .iter()
            .enumerate()
            .filter_map(|(offset, entry)| match entry.as_ref()?.as_ref() {
                MemberKey::Parameter { owner, .. } if retired.contains(owner) => {
                    Some(MemberIndex::handle_for_id(base + offset as u64))
                }
                _ => None,
            })
            .collect();
        retired.extend(parameters);
        if retired.is_empty() {
            return;
        }
        for handle in retired {
            if let Some(slot) = index.slot_index(handle) {
                if let Some(key) = index.slots.get_mut(slot).and_then(Option::take) {
                    index.by_key.remove(&key);
                    index.live_count = index.live_count.saturating_sub(1);
                }
            }
        }
        if let Some(target) = unload_index_target(index.by_key.len(), index.by_key.capacity()) {
            index.by_key.shrink_to(target);
        }
        index.compact();
    }
}

impl MemberKey {
    fn depends_on(&self, assemblies: &HashSet<AssemblyId>, types: &HashSet<TypeId>) -> bool {
        let uses_type = |key: &ReflectedTypeKey| key.depends_on(types);
        match self {
            Self::Type(key) | Self::Field { owner: key, .. } => uses_type(key),
            Self::Property { owner, assembly, .. } => assemblies.contains(assembly) || uses_type(owner),
            Self::Method(key) | Self::Constructor(key) => assemblies.contains(&key.assembly)
                || key.declaring_type.as_ref().is_some_and(uses_type)
                || key.arguments.as_ref().is_some_and(|args| args.iter().any(uses_type)),
            Self::Parameter { .. } => false,
        }
    }
}

#[cfg(test)]
#[path = "reflection_tests.rs"]
mod tests;
