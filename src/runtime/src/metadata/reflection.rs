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

impl CachedType {
    fn arguments_match(&self, arguments: &[ObjRef]) -> bool {
        self.arguments.len() == arguments.len()
            && self
                .arguments
                .iter()
                .zip(arguments)
                .all(|(a, b)| ObjRef::ptr_eq(a, b))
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
        arguments: &[ObjRef],
    ) -> Option<Value> {
        let mut entries = self.types.lock();
        let value = entries
            .get(key)
            .filter(|cached| cached.arguments_match(arguments))
            .and_then(|cached| heap.upgrade_weak(&cached.object));
        if value.is_none() {
            entries.remove(key);
        }
        value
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
            .filter(|cached| cached.arguments_match(&arguments))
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
    by_handle: FxHashMap<i64, Arc<MemberKey>>,
    last_handle: i64,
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
        // Positive handles are dense FnIds, zero is reserved for unmanaged objects.
        let handle = index.last_handle.checked_sub(1).expect("reflection handle space exhausted");
        index.last_handle = handle;
        let key = Arc::new(key);
        index.by_handle.insert(handle, key.clone());
        index.by_key.insert(key, handle);
        handle
    }

    pub(crate) fn get(&self, handle: i64) -> Option<Arc<MemberKey>> {
        self.0.lock().by_handle.get(&handle).cloned()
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
        let mut retired: HashSet<i64> = index.by_handle.iter().filter_map(|(&handle, key)| {
            key.depends_on(assemblies, types).then_some(handle)
        }).collect();
        let parameters: Vec<_> = index.by_handle.iter().filter_map(|(&handle, key)| {
            match key.as_ref() {
                MemberKey::Parameter { owner, .. } if retired.contains(owner) => Some(handle),
                _ => None,
            }
        }).collect();
        retired.extend(parameters);
        if retired.is_empty() {
            return;
        }
        for handle in retired {
            if let Some(key) = index.by_handle.remove(&handle) {
                index.by_key.remove(&key);
            }
        }
        if let Some(target) = unload_index_target(index.by_key.len(), index.by_key.capacity()) {
            index.by_key.shrink_to(target);
        }
        if let Some(target) = unload_index_target(index.by_handle.len(), index.by_handle.capacity()) {
            index.by_handle.shrink_to(target);
        }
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
