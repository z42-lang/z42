//! Reflection objects and projection identities indexed within one VM.
use crate::gc::{Heap, WeakRef};
use crate::object::{identity::AssemblyId, MethodDeclarationKey, MethodProjectionKey, ObjRef, ReflectedTypeKey, Value};
use crate::metadata::ids::tokens::{FnId, TypeId};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::collections::HashSet;
use std::sync::Arc;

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
    attributes: Mutex<FxHashMap<TypeId, Vec<WeakRef>>>,
}

impl ReflectionTypes {
    pub(crate) fn reclaim(&self, ids: &HashSet<TypeId>) {
        if !ids.is_empty() {
            self.types.lock().retain(|key, _| !key.depends_on(ids));
        }
    }

    /// Called under the type publication lock for registered declarations.
    pub fn store_attributes(
        &self,
        heap: &Heap,
        ty: &Value,
        dependency: Option<TypeId>,
        attributes: Value,
    ) -> anyhow::Result<Value> {
        let mut watchers = self.attributes.lock();
        let Value::Object(object) = ty else {
            return Ok(attributes);
        };
        let Some(&slot) = object.type_desc().field_index.get("__attributeCache") else {
            return Ok(attributes);
        };
        let cached = object.borrow().field_value(slot);
        if matches!(cached, Value::Array(_)) {
            return Ok(cached);
        }
        let wrote = object.borrow().try_set_field_value(slot, &attributes)?;
        wrote.with_barrier_value(&attributes, |value| {
            heap.write_barrier_field(ty, slot, value)
        });
        if let Some(id) = dependency {
            if let Some(weak) = heap.make_weak(ty) {
                watchers.entry(id).or_default().push(weak);
            }
        }
        Ok(attributes)
    }

    /// The owning Type objects remain stable; only their dependent results clear.
    pub(super) fn invalidate_attributes(&self, heap: &Heap, id: TypeId) {
        let watchers = self.attributes.lock().remove(&id).unwrap_or_default();
        for weak in watchers {
            let Some(ty @ Value::Object(object)) = heap.upgrade_weak(&weak) else {
                continue;
            };
            let Some(&slot) = object.type_desc().field_index.get("__attributeCache") else {
                continue;
            };
            if object.borrow().set_field_value(slot, &Value::Null) {
                heap.write_barrier_field(&ty, slot, &Value::Null);
            }
        }
    }

    pub fn get(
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

    pub fn publish(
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
        for handle in retired {
            if let Some(key) = index.by_handle.remove(&handle) {
                index.by_key.remove(&key);
            }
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
mod tests {
    use super::*;
    #[test]
    fn handles_survive_wrapper_drop_and_expire_with_their_dependencies() {
        let members = ReflectionMembers::default();
        let declaration = || MemberKey::Method(MethodProjectionKey {
            declaration: MethodDeclarationKey::AssemblyFunction(0),
            declaring_type: None,
            arguments: Some(Arc::from([ReflectedTypeKey::Definition(TypeId(17))])),
            assembly: AssemblyId(1),
        });
        let handle = members.intern(declaration());
        assert!(members.get(handle).is_some());
        assert_eq!(handle, members.intern(declaration()));
        let parameter = members.intern(MemberKey::Parameter { owner: handle, position: 0 });
        members.reclaim(&HashSet::new(), &HashSet::from([TypeId(17)]));
        assert!(members.get(handle).is_none());
        assert!(members.get(parameter).is_none());
        assert_ne!(handle, members.intern(declaration()));
    }
}
