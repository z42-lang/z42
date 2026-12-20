//! Loader-owned context reclamation after GC sweep.
use super::contexts::{AssemblyId, ContextId, ContextLiveness, ContextRegistry};
use super::LoaderState;
use crate::gc::to_vm::{ContextReclaim, ContextReclaimHook, ContextReclaimSnapshot};
use crate::object::ScriptObject;
use crate::object::tokens::TypeId;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

type ReclaimObserver = Arc<dyn Fn(&HashSet<AssemblyId>, &HashSet<TypeId>) + Send + Sync>;

impl LoaderState {
    /// Give the heap a reclamation service without extending the loader's lifetime.
    pub(crate) fn context_reclaimer(&self, on_reclaim: ReclaimObserver) -> ContextReclaimHook {
        Box::new(ContextReclaimer {
            registry: Arc::downgrade(&self.context_registry),
            unloading: self.context_registry.lock().unloading_flag(),
            on_reclaim,
        })
    }
}

struct ContextReclaimer {
    registry: Weak<Mutex<ContextRegistry>>,
    unloading: Arc<AtomicUsize>,
    on_reclaim: ReclaimObserver,
}

impl ContextReclaim for ContextReclaimer {
    fn is_unloading(&self) -> bool {
        self.unloading.load(Ordering::Relaxed) > 0
    }
    fn snapshot(&self) -> Box<dyn ContextReclaimSnapshot> {
        let associations = self
            .registry
            .upgrade()
            .map(|registry| registry.lock().liveness_snapshot())
            .unwrap_or_default();
        Box::new(ContextSnapshot {
            registry: self.registry.clone(),
            associations,
            live: HashSet::new(),
            on_reclaim: self.on_reclaim.clone(),
        })
    }
}
struct ContextSnapshot {
    registry: Weak<Mutex<ContextRegistry>>,
    associations: ContextLiveness,
    live: HashSet<ContextId>,
    on_reclaim: ReclaimObserver,
}
impl ContextReclaimSnapshot for ContextSnapshot {
    fn is_empty(&self) -> bool {
        self.associations.is_empty()
    }
    fn visit_descriptors(&self, visit: &mut dyn FnMut(usize)) {
        for &ptr in self.associations.td_to_ctx.keys() {
            visit(ptr);
        }
    }
    fn observe_live_object(&mut self, object: &ScriptObject) {
        let ptr = std::ptr::from_ref(&*object.type_desc) as usize;
        if let Some(key) = object.instance_identity() {
            key.visit_definitions(&mut |id| {
                if let Some(&owner) = self.associations.definitions.get(&id) {
                    self.live.insert(owner);
                }
            });
        }
        let native = object.native();
        if let Some(id) = self.associations.retained_context(ptr, &native) {
            self.live.insert(id);
        }
        self.associations.retain_member_dependencies(&native, |context| {
            self.live.insert(context);
        });
    }
    fn reclaim(self: Box<Self>) {
        if let Some(registry) = self.registry.upgrade() {
            let (_, assemblies, types) = registry.lock().reclaim(&self.associations, &self.live);
            (self.on_reclaim)(&assemblies, &types);
        }
    }
}
