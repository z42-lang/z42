//! Numerical identities for the method projections currently held by a VM.
use crate::object::{MethodProjectionKey, ReflectedMethodIdentity, ReflectedMethodProjection};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::sync::{Arc, Weak};

#[derive(Default)]
pub(crate) struct ReflectionMethods(Mutex<Projections>);

#[derive(Default)]
struct Projections {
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
            cache
                .entries
                .retain(|_, projection| projection.strong_count() != 0);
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
