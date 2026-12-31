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
    slots: Vec<Option<Arc<MemberKey>>>,
    layout: SlotLayout,
    next_id: u64,
    live_count: usize,
}

/// Compaction preserves order. Only survivors between the original prefix
/// (id = slot) and the dense suffix (id = base + slot) need explicit ids.
#[derive(Default)]
struct SlotLayout {
    original: usize,
    moved: Vec<u64>,
    base: u64,
}

impl SlotLayout {
    fn id_at(&self, slot: usize) -> u64 {
        if slot < self.original {
            return slot as u64;
        }
        self.moved.get(slot - self.original).copied().unwrap_or(self.base + slot as u64)
    }

    #[inline]
    fn slot_index(&self, handle: i64) -> Option<usize> {
        if handle >= 0 {
            return None;
        }
        let id = (!handle) as u64;
        if id < self.original as u64 {
            return Some(id as usize);
        }
        if id >= self.base + (self.original + self.moved.len()) as u64 {
            return usize::try_from(id - self.base).ok();
        }
        self.moved.binary_search(&id).ok().map(|offset| self.original + offset)
    }
}

impl MemberIndex {
    #[inline]
    fn handle_for_id(id: u64) -> i64 {
        !i64::try_from(id).expect("reflection handle space exhausted")
    }

    fn compact(&mut self) {
        let target = unload_index_target(self.live_count, self.slots.capacity());
        if self.live_count == 0 || target.is_some() {
            // Future appends must not recreate the retired holes.
            let mut next = SlotLayout { base: self.next_id - self.live_count as u64, ..Default::default() };
            let mut slot = 0;
            self.slots.retain(|entry| {
                if entry.is_some() {
                    let id = self.layout.id_at(slot);
                    if id == next.original as u64 {
                        next.original += 1;
                    } else if id < next.base + (next.original + next.moved.len()) as u64 {
                        next.moved.push(id);
                    }
                }
                slot += 1;
                entry.is_some()
            });
            self.layout = next;
        }
        if let Some(target) = target {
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
        let handle = MemberIndex::handle_for_id(id);
        index.next_id = id + 1;
        let key = Arc::new(key);
        index.slots.push(Some(key.clone()));
        index.live_count += 1;
        index.by_key.insert(key, handle);
        handle
    }

    pub(crate) fn get(&self, handle: i64) -> Option<Arc<MemberKey>> {
        let index = self.0.lock();
        let slot = index.layout.slot_index(handle)?;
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
        // Slots do not move until compact. Only allocate marks on the first match.
        let mut direct = Vec::new();
        for (slot, entry) in index.slots.iter().enumerate() {
            if entry.as_ref().is_some_and(|key| key.depends_on(assemblies, types)) {
                if direct.is_empty() {
                    direct.resize(index.slots.len().div_ceil(64), 0u64);
                }
                direct[slot / 64] |= 1 << (slot % 64);
            }
        }
        if direct.is_empty() {
            return;
        }
        // Keep direct marks intact even after the owner is removed. A parameter
        // follows its owner, but does not itself mark other slots for retirement.
        let marked = |slot: usize| {
            direct.get(slot / 64).is_some_and(|bits| bits & (1 << (slot % 64)) != 0)
        };
        for slot in 0..index.slots.len() {
            if !marked(slot) {
                let Some(MemberKey::Parameter { owner, .. }) = index.slots[slot].as_deref() else {
                    continue;
                };
                if !index.layout.slot_index(*owner).is_some_and(marked) {
                    continue;
                }
            }
            let key = index.slots[slot].take().expect("marked reflection slot");
            index.by_key.remove(&key);
            index.live_count -= 1;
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
