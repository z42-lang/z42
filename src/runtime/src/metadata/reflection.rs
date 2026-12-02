//! Reflection objects and projection identities indexed within one VM.
use crate::gc::{Heap, WeakRef};
use crate::object::{MethodProjectionKey, ObjRef, ReflectedMethodIdentity, ReflectedMethodProjection, ReflectedTypeKey, Value};
use crate::metadata::ids::tokens::TypeId;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::sync::{Arc, Weak};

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

#[derive(Default)]
pub(crate) struct ReflectionMethods(Mutex<MethodProjections>);

#[derive(Default)]
struct MethodProjections {
    entries: FxHashMap<MethodProjectionKey, Weak<ReflectedMethodProjection>>,
    last_id: i64,
    prune_at: usize,
}

impl ReflectionMethods {
    pub(crate) fn intern(&self, key: MethodProjectionKey) -> ReflectedMethodIdentity {
        let mut cache = self.0.lock();
        if let Some(projection) = cache.entries.get(&key).and_then(Weak::upgrade) {
            return ReflectedMethodIdentity::Projection(projection);
        }
        if cache.entries.len() >= cache.prune_at {
            cache.entries.retain(|_, projection| projection.strong_count() != 0);
            cache.prune_at = cache.entries.len().saturating_mul(2).max(64);
        }
        cache.last_id -= 1;
        let projection = Arc::new(ReflectedMethodProjection::new(key.clone(), cache.last_id));
        cache.entries.insert(key, Arc::downgrade(&projection));
        ReflectedMethodIdentity::Projection(projection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{identity::AssemblyId, MethodDeclarationKey};

    #[test]
    fn live_projection_reuses_id_and_rematerialization_preserves_hash() {
        let methods = ReflectionMethods::default();
        let key = MethodProjectionKey {
            declaration: MethodDeclarationKey::AssemblyFunction(0),
            declaring_type: None,
            arguments: None,
            assembly: AssemblyId(1),
        };
        let first = methods.intern(key.clone());
        assert_eq!(first.id(), methods.intern(key.clone()).id());
        let (id, hash) = (first.id(), first.hash_code());
        drop(first);
        let again = methods.intern(key);
        assert_ne!(id, again.id());
        assert_eq!(hash, again.hash_code());
    }
}
