//! Loader-owned static roots during marking and context reclamation after sweep.
use super::contexts::{AssemblyId, ContextId, ContextLiveness, ContextRegistry, Retention, RetentionKind};
use super::LoaderState;
use crate::gc::to_vm::{ContextReclaim, ContextReclaimHook, ContextReclaimSnapshot};
use crate::object::{NativeData, ScriptObject, Value};
use crate::metadata::Module;
use crate::object::tokens::TypeId;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

type ReclaimObserver = Arc<dyn Fn(&HashSet<AssemblyId>, &HashSet<TypeId>) + Send + Sync>;

impl LoaderState {
    /// Give the heap a reclamation service without extending the loader's lifetime.
    pub(crate) fn context_reclaimer(&self, on_reclaim: ReclaimObserver) -> ContextReclaimHook {
        let registry = self.context_registry.lock();
        Box::new(ContextReclaimer {
            registry: Arc::downgrade(&self.context_registry),
            unloading: registry.unloading_flag(),
            static_owners: registry.static_owners.clone(),
            on_reclaim,
        })
    }
}

struct ContextReclaimer {
    registry: Weak<Mutex<ContextRegistry>>,
    unloading: Arc<AtomicUsize>,
    static_owners: Arc<AtomicUsize>,
    on_reclaim: ReclaimObserver,
}

impl ContextReclaim for ContextReclaimer {
    fn is_unloading(&self) -> bool {
        self.unloading.load(Ordering::Relaxed) > 0
    }
    fn visit_static_roots(&self, minor: bool, visit: &mut dyn FnMut(&Value)) {
        if self.static_owners.load(Ordering::Acquire) == 0 { return; }
        let Some(registry) = self.registry.upgrade() else { return };
        let registry = registry.lock();
        registry.visit_static_modules(|_, _, active, module| {
            if minor || active {
                module.private.as_ref().unwrap().visit_references(&mut |_, value| visit(value));
            }
        });
    }

    fn snapshot(&self, marked: &dyn Fn(&Value) -> bool) -> Box<dyn ContextReclaimSnapshot> {
        let mut conditional = HashMap::new();
        let associations = self.registry.upgrade().map(|registry| {
            let registry = registry.lock();
            registry.visit_static_modules(|id, _, active, module| {
                if !active && module.private.as_ref().unwrap().needs_tracing(marked) {
                    conditional.entry(id).or_insert_with(Vec::new).push(module.clone());
                }
            });
            registry.liveness_snapshot()
        }).unwrap_or_default();
        Box::new(ContextSnapshot {
            registry: self.registry.clone(),
            associations,
            conditional,
            live: HashMap::new(),
            on_reclaim: self.on_reclaim.clone(),
        })
    }
}
struct ContextSnapshot {
    registry: Weak<Mutex<ContextRegistry>>,
    associations: Arc<ContextLiveness>,
    conditional: HashMap<ContextId, Vec<Arc<Module>>>,
    live: HashMap<ContextId, Retention>,
    on_reclaim: ReclaimObserver,
}
impl ContextReclaimSnapshot for ContextSnapshot {
    fn is_empty(&self) -> bool {
        self.associations.is_empty()
    }
    fn has_conditional_roots(&self) -> bool { !self.conditional.is_empty() }

    fn activate_roots(&mut self, object: &ScriptObject, queue: &mut Vec<Value>) {
        self.associations.visit_retainers(object, |owner, _| {
            if let Some(modules) = self.conditional.remove(&owner) {
                for module in modules {
                    module.private.as_ref().unwrap().visit_references(&mut |_, v| queue.push(*v));
                }
            }
        });
    }

    fn discard_inactive_roots(&mut self) {
        for module in self.conditional.drain().flat_map(|(_, modules)| modules) {
            module.private.as_ref().unwrap().clear_references();
        }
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
                RetentionKind::Continuation => counts.continuations += 1,
            }
        });
    }
    fn reclaim(self: Box<Self>) {
        if let Some(registry) = self.registry.upgrade() {
            let live = self.live.keys().copied().collect();
            let mut guard = registry.lock();
            guard.publish_retention(self.live);
            let (_, assemblies, types) = guard.reclaim(self.associations, &live);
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
                NativeData::Continuation(_) => RetentionKind::Continuation,
                NativeData::MemberProjection { .. } | NativeData::MemberAssembly(_) => RetentionKind::Member,
                NativeData::TypeHandle(_) | NativeData::TypeShape(_) => RetentionKind::Type,
                _ => RetentionKind::Instance,
            });
        }
        self.retain_member_dependencies(&native, |id| visit(id, RetentionKind::Member));
    }
}
