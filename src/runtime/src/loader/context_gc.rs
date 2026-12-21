//! Loader-owned context reclamation after GC sweep.
use super::contexts::{AssemblyId, ContextId, ContextLiveness, ContextRegistry, Retention, RetentionKind};
use super::LoaderState;
use crate::gc::to_vm::{ContextReclaim, ContextReclaimHook, ContextReclaimSnapshot};
use crate::object::{NativeData, ScriptObject};
use crate::object::tokens::TypeId;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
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
            live: HashMap::new(),
            on_reclaim: self.on_reclaim.clone(),
        })
    }
}
struct ContextSnapshot {
    registry: Weak<Mutex<ContextRegistry>>,
    associations: ContextLiveness,
    live: HashMap<ContextId, Retention>,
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
        self.associations.visit_retainers(object, |id, kind| {
            let counts = self.live.entry(id).or_default();
            match kind {
                RetentionKind::Context => counts.contexts += 1,
                RetentionKind::Assembly => counts.assemblies += 1,
                RetentionKind::Member => counts.members += 1,
                RetentionKind::Type => counts.types += 1,
                RetentionKind::Instance => counts.instances += 1,
                RetentionKind::GenericArgument => counts.generic_arguments += 1,
            }
        });
    }
    fn reclaim(self: Box<Self>) {
        if let Some(registry) = self.registry.upgrade() {
            let live = self.live.keys().copied().collect();
            let mut guard = registry.lock();
            guard.publish_retention(self.live);
            let (_, assemblies, types) = guard.reclaim(&self.associations, &live);
            drop(guard);
            (self.on_reclaim)(&assemblies, &types);
        }
    }
}

impl ContextLiveness {
    /// Use the same ownership rules for sweep counts and on-demand path searches.
    pub(crate) fn visit_retainers(
        &self, object: &ScriptObject, mut visit: impl FnMut(ContextId, RetentionKind),
    ) {
        let ptr = std::ptr::from_ref(&*object.type_desc) as usize;
        if let Some(key @ crate::object::ReflectedTypeKey::Constructed { .. }) = object.instance_identity() {
            key.visit_definitions(&mut |id| {
                if let Some(&owner) = self.definitions.get(&id) {
                    visit(owner, RetentionKind::GenericArgument);
                }
            });
        }
        let native = object.native();
        if let Some(id) = self.retained_context(ptr, &native) {
            visit(id, match native {
                NativeData::LoadContextHandle(_) => RetentionKind::Context,
                NativeData::AssemblyHandle(_) => RetentionKind::Assembly,
                NativeData::MemberProjection { .. } | NativeData::MemberAssembly(_) => RetentionKind::Member,
                NativeData::TypeHandle(_) | NativeData::TypeShape(_) => RetentionKind::Type,
                _ => RetentionKind::Instance,
            });
        }
        self.retain_member_dependencies(&native, |id| visit(id, RetentionKind::Member));
    }
}
