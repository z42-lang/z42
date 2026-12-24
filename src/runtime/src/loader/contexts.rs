//! Load-context model — the runtime code-boundary abstraction (dotnet
//! `AssemblyLoadContext` equivalent).
//!
//! z42 previously had **no runtime code boundary**: `merge::merge_modules`
//! collapses every zpkg into one flat `Module`. This module introduces the
//! boundary so code can be grouped into contexts, its zpkg identity preserved
//! at runtime as an `Assembly`, and unloaded / hot-reloaded.
//!
//! - `root` context (id 0) — core/stdlib/main program;永驻, not collectible.
//!   Keeps the existing flat merged `Module` + O(1) MethodId dispatch (unchanged).
//! - `collectible` contexts — created on demand, each owns its loaded assemblies
//!   in a private arena. Reflection-visible.
//!
//! **Phase 2 (add-lazy-context-unload): 惰性卸载.** `Unload()` marks a
//! collectible context `Unloading`; GC mark tags which contexts are still
//! referenced by live objects (instance `type_desc` + reflection native
//! handles), and a post-sweep reclaim pass drops the arena of any `Unloading`
//! context with no live references (Erlang current/old — no tombstone).
//!
//! Design: `变更 add-lazy-context-unload/design.md` (D1–D5).
//! Context↔type association lives HERE (pending unload reverse map),
//! never mutating `TypeDesc` (Phase 1 D5).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::metadata::Module;
use crate::object::{NativeData, TypeDesc};
use crate::object::tokens::TypeId;

// Payload identity vocabulary (`ContextId` / `AssemblyId`) is owned by
// `object::identity` — the representation carrying it — and re-exported here as
// the registry owner's stable path.
pub(crate) use crate::object::identity::{AssemblyId, ContextId};

/// Lifecycle state of a load context (add-lazy-context-unload).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContextState {
    /// Normal — accepts `Load`, resolvable.
    Active,
    /// `Unload()` called — no new `Load`; awaiting GC reclamation.
    Unloading,
    /// Arena freed — the context's code/metadata is gone.
    Reclaimed,
}

/// Failure while loading a reflection-visible assembly into a context.
#[derive(Debug)]
pub(crate) enum ContextLoadError {
    Inactive,
    Decode(anyhow::Error),
}

/// Outcome of [`ContextRegistry::unload`], mapped to a z42 result by the builtin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnloadOutcome {
    /// Transitioned Active → Unloading.
    Marked,
    /// Already Unloading / Reclaimed — no-op (idempotent).
    AlreadyUnloading,
    /// Root context — refused (never collectible).
    RootRejected,
    /// Unknown context id.
    NotFound,
}

/// Counts of retaining edges in the last completed major sweep, never handles.
#[derive(Debug, Default)]
pub(super) struct Retention {
    pub(super) contexts: usize,
    pub(super) assemblies: usize,
    pub(super) types: usize,
    pub(super) members: usize,
    pub(super) instances: usize,
    pub(super) generic_arguments: usize,
    pub(super) continuations: usize,
}

/// A projection belongs to one registry entry. Its lock is independent so
/// upgrading a GC weak reference never requires the registry lock.
pub(crate) type Projection = Arc<parking_lot::Mutex<Option<crate::gc::WeakRef>>>;

/// One load context: a name, whether it is collectible, its lifecycle state,
/// and the assemblies loaded into it.
#[derive(Debug)]
struct ContextEntry {
    projection: Projection,
    name: String,
    is_collectible: bool,
    state: ContextState,
    retained: Option<Retention>,
    assemblies: Vec<AssemblyId>,
    packages: Option<Box<PackageIndex>>,
}

/// Assemblies are append-only until their whole context is reclaimed.
/// Only named requests pay for indexing, and only published IDs are kept.
#[derive(Debug, Default)]
struct PackageIndex {
    indexed: usize,
    by_name: HashMap<String, Vec<AssemblyId>>,
}

/// One loaded assembly: a name, its owning context, and (for collectible loads)
/// the private module. Only the synthetic root has no module.
#[derive(Debug)]
struct AssemblyEntry {
    projection: Projection,
    name: String,
    context: ContextId,
    module: Option<Arc<Module>>,
}

/// Per-`VmCore` registry of load contexts and assemblies. Guarded by a
/// `Mutex` on `VmCore`. Root context (id 0) + root assembly (id 0) are
/// pre-populated by [`ContextRegistry::new`].
#[derive(Debug)]
pub(crate) struct ContextRegistry {
    // Monotonic IDs preserve weak observations without keeping historical entries.
    next_context: u32,
    next_assembly: u32,
    contexts: BTreeMap<u32, ContextEntry>,
    assemblies: BTreeMap<u32, AssemblyEntry>,
    /// Assembly membership is frozen by unload, so subsequent collections
    /// need not scan active plugins or the history of reclaimed contexts.
    pending: ContextLiveness,
    // Non-owning descriptor addresses, valid until the assembly is detached.
    type_owners: HashMap<usize, AssemblyId>,
    /// Number of contexts in `Unloading` state. GC gates its per-object liveness
    /// hook on this being > 0 (zero-cost when no unload is in flight). `Arc` so
    /// the GC can read it cheaply without locking the registry.
    unloading_count: Arc<AtomicUsize>,
    /// Only modules declaring traced static slots participate in root scans.
    static_modules: HashMap<ContextId, Vec<AssemblyId>>,
    pub(super) static_owners: Arc<AtomicUsize>,
}

/// Snapshot of the context↔object association, taken once per GC collect (only
/// when an unload is in flight) so the mark loop can resolve object→context
/// without locking the registry per object.
#[derive(Clone, Debug, Default)]
pub(crate) struct ContextLiveness {
    pub(super) td_to_ctx: HashMap<usize, ContextId>,
    pub(super) definitions: HashMap<TypeId, ContextId>,
    asm_to_ctx: HashMap<u32, ContextId>,
    unloading: HashSet<ContextId>,
}

/// One edge from a live object to an unloading context.
#[derive(Debug, Clone, Copy)]
pub(crate) enum RetentionKind {
    Context, Assembly, Type, Member, Instance, GenericArgument, Continuation,
}

impl ContextLiveness {
    /// Which collectible context (if any) a live `ScriptObject` retains — via
    /// its instance `type_desc` ptr, or its reflection native handle
    /// (`TypeHandle`/`AssemblyHandle`/`LoadContextHandle`). Returns `None` for
    /// root/unrelated objects. (Phase 2 D4: reflection handles are retention
    /// edges too — a `Std.Type` of a collectible type pins it via `TypeHandle`.)
    pub(crate) fn retained_context(&self, type_desc_ptr: usize, native: &NativeData) -> Option<ContextId> {
        if let Some(&c) = self.td_to_ctx.get(&type_desc_ptr) {
            return Some(c);
        }
        match native {
            NativeData::TypeHandle(handle) => handle.resolve()
                .and_then(|td| self.td_to_ctx.get(&(Arc::as_ptr(&td) as usize)).copied()),
            NativeData::TypeShape(shape) => shape.definition.as_ref()
                .and_then(|handle| handle.resolve())
                .and_then(|td| self.td_to_ctx.get(&(Arc::as_ptr(&td) as usize)).copied()),
            NativeData::MemberAssembly(aid) | NativeData::MemberProjection { assembly: aid, .. } => {
                self.asm_to_ctx.get(&aid.0).copied()
            }
            NativeData::Continuation(frame) => self.asm_to_ctx.get(&frame.assembly.0).copied(),
            NativeData::AssemblyHandle(aid) => self.asm_to_ctx.get(&aid.0).copied(),
            NativeData::LoadContextHandle(cid) => {
                self.unloading.contains(cid).then_some(*cid)
            }
            _ => None,
        }
    }

    pub(super) fn retain_member_dependencies(&self, native: &NativeData, mut retain: impl FnMut(ContextId)) {
        if let NativeData::MemberProjection { dependencies, .. } = native {
            for assembly in dependencies.iter() {
                if let Some(&context) = self.asm_to_ctx.get(&assembly.0) {
                    retain(context);
                }
            }
        }
    }

    /// Empty contexts can still be kept alive by a load context handle.
    pub(crate) fn is_empty(&self) -> bool {
        self.unloading.is_empty()
    }
}

impl Default for ContextRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ContextRegistry {
    /// Fresh registry with the root context + root assembly pre-populated.
    pub(crate) fn new() -> Self {
        Self {
            next_context: 1,
            next_assembly: 1,
            contexts: BTreeMap::from([(0, ContextEntry {
                projection: Default::default(),
                name: "root".to_string(),
                is_collectible: false,
                state: ContextState::Active,
                retained: None,
                assemblies: vec![AssemblyId::ROOT],
                packages: None,
            })]),
            assemblies: BTreeMap::from([(0, AssemblyEntry {
                projection: Default::default(),
                name: "root".to_string(),
                context: ContextId::ROOT,
                module: None,
            })]),
            pending: ContextLiveness::default(),
            type_owners: HashMap::new(),
            static_modules: HashMap::new(),
            static_owners: Arc::new(AtomicUsize::new(0)),
            unloading_count: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Shared unloading-count flag for the GC to read without locking (clone
    /// the `Arc` once at VM setup).
    pub(crate) fn unloading_flag(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.unloading_count)
    }

    /// Create a new collectible context, returning its id.
    pub(crate) fn create_collectible(&mut self, name: &str) -> ContextId {
        let id = ContextId(self.next_context);
        self.next_context = self.next_context.checked_add(1).expect("context ID exhaustion");
        self.contexts.insert(id.0, ContextEntry {
            projection: Default::default(),
            name: name.to_string(),
            is_collectible: true,
            state: ContextState::Active,
            retained: None,
            assemblies: Vec::new(),
            packages: None,
        });
        id
    }

    #[cfg(test)]
    pub(crate) fn load_into(
        &mut self, ctx: ContextId, name: &str, module: Module,
    ) -> Result<AssemblyId, ContextLoadError> {
        self.load_linked(ctx, name, module, Default::default())
    }

    /// Decoding and user callbacks run outside the registry lock. Recheck
    /// both sides under the unload lock before publishing any identity.
    pub(crate) fn load_linked(
        &mut self, ctx: ContextId, name: &str, mut module: Module,
        imports: crate::metadata::private_imports::PrivateImports,
    ) -> Result<AssemblyId, ContextLoadError> {
        for target in imports.targets() {
            let state = self.assembly_context(target.assembly).and_then(|id| self.context_state(id));
            if state != Some(ContextState::Active) { return Err(ContextLoadError::Inactive); }
        }
        let owner = self.contexts.get_mut(&ctx.0)
            .filter(|entry| entry.state == ContextState::Active)
            .ok_or(ContextLoadError::Inactive)?;
        let aid = AssemblyId(self.next_assembly);
        if owner.is_collectible {
            module.prepare_private_statics(aid);
            module.private.as_mut().unwrap().imports = imports;
        }
        self.next_assembly = self.next_assembly.checked_add(1).expect("assembly ID exhaustion");
        let module = Arc::new(module);
        if module.private.as_ref().is_some_and(|p| p.has_references()) {
            self.static_modules.entry(ctx).or_default().push(aid);
            self.static_owners.store(self.static_modules.len(), Ordering::Release);
        }
        if owner.is_collectible {
            for td in module.type_registry.values() {
                self.type_owners.insert(Arc::as_ptr(td) as usize, aid);
            }
        }
        self.assemblies.insert(aid.0, AssemblyEntry {
            projection: Default::default(),
            name: name.to_string(),
            context: ctx,
            module: Some(module),
        });
        owner.assemblies.push(aid);
        Ok(aid)
    }

    pub(super) fn visit_static_modules(
        &self, mut visit: impl FnMut(ContextId, AssemblyId, bool, &Arc<Module>),
    ) {
        for (&id, assemblies) in &self.static_modules {
            let active = self.contexts[&id.0].state == ContextState::Active;
            for &aid in assemblies {
                let module = self.assemblies[&aid.0].module.as_ref().expect("private module");
                visit(id, aid, active, module);
            }
        }
    }

    /// The lifecycle state of `ctx`, or `None` if unknown.
    pub(crate) fn context_state(&self, ctx: ContextId) -> Option<ContextState> {
        (ctx.0 < self.next_context).then(|| self.contexts.get(&ctx.0).map_or(ContextState::Reclaimed, |c| c.state))
    }

    /// Mark a collectible context for unloading (idempotent). Root is refused.
    pub(crate) fn unload(&mut self, ctx: ContextId) -> UnloadOutcome {
        if ctx == ContextId::ROOT {
            return UnloadOutcome::RootRejected;
        }
        let Some(entry) = self.contexts.get_mut(&ctx.0) else {
            return if ctx.0 < self.next_context { UnloadOutcome::AlreadyUnloading } else { UnloadOutcome::NotFound };
        };
        match entry.state {
            ContextState::Active => {
                entry.state = ContextState::Unloading;
                entry.packages = None;
                self.pending.unloading.insert(ctx);
                for &aid in &entry.assemblies {
                    self.pending.asm_to_ctx.insert(aid.0, ctx);
                    if let Some(module) = &self.assemblies[&aid.0].module {
                        for td in module.type_registry.values() {
                            if td.id != TypeId::UNRESOLVED {
                                self.pending.definitions.insert(td.id, ctx);
                            }
                            self.pending.td_to_ctx.insert(Arc::as_ptr(td) as usize, ctx);
                        }
                    }
                }
                self.unloading_count.fetch_add(1, Ordering::Relaxed);
                UnloadOutcome::Marked
            }
            ContextState::Unloading | ContextState::Reclaimed => UnloadOutcome::AlreadyUnloading,
        }
    }

    pub(super) fn publish_retention(&mut self, observed: HashMap<ContextId, Retention>) {
        for (id, counts) in observed {
            if let Some(entry) = self.contexts.get_mut(&id.0) {
                entry.retained = Some(counts);
            }
        }
    }

    pub(crate) fn diagnostics(&self, id: ContextId) -> String {
        match self.context_state(id) {
            None => "Unknown".into(),
            Some(ContextState::Active) => "Active".into(),
            Some(ContextState::Reclaimed) => "Reclaimed".into(),
            Some(ContextState::Unloading) => match &self.contexts[&id.0].retained {
                None => "Unloading".into(),
                Some(r) => format!(
                    "Unloading Context={} Assembly={} Type={} Member={} Instance={} GenericArgument={} Continuation={}",
                    r.contexts, r.assemblies, r.types, r.members, r.instances, r.generic_arguments, r.continuations,
                ),
            },
        }
    }

    /// Later unloads cannot join an in-progress sweep.
    pub(crate) fn liveness_snapshot(&self) -> ContextLiveness {
        self.pending.clone()
    }

    /// Reclaim unreferenced contexts that were already unloading when marking finished.
    /// An unload between sweep slices waits for the next complete liveness scan.
    pub(crate) fn reclaim(
        &mut self, snapshot: &ContextLiveness, live: &HashSet<ContextId>,
    ) -> (usize, HashSet<AssemblyId>, HashSet<TypeId>) {
        let to_reclaim: Vec<ContextId> = snapshot.unloading
            .iter()
            .copied()
            .filter(|id| {
                self.context_state(*id) == Some(ContextState::Unloading) && !live.contains(id)
            })
            .collect();

        let mut assemblies = HashSet::new();
        let mut types = HashSet::new();
        for cid in &to_reclaim {
            self.static_modules.remove(cid);
            let context = self.contexts.remove(&cid.0).expect("verified unloading context");
            for &aid in &context.assemblies {
                self.pending.asm_to_ctx.remove(&aid.0);
                if let Some(entry) = self.assemblies.remove(&aid.0) {
                    if let Some(module) = entry.module {
                        // A reflective query can hold an Arc past registry removal.
                        // Do not leave any GC pointers in that detached module.
                        if let Some(private) = &module.private { private.clear_references(); }
                        assemblies.insert(aid);
                        for td in module.type_registry.values() {
                            let address = Arc::as_ptr(td) as usize;
                            self.type_owners.remove(&address);
                            self.pending.td_to_ctx.remove(&address);
                            self.pending.definitions.remove(&td.id);
                            types.insert(td.id);
                        }
                        // `module` drops here → Arc<TypeDesc>/functions/strings freed.
                    }
                }
            }
            self.pending.unloading.remove(cid);
            self.unloading_count.fetch_sub(1, Ordering::Relaxed);
        }
        if !to_reclaim.is_empty() {
            self.static_owners.store(self.static_modules.len(), Ordering::Release);
            if let Some(target) = crate::metadata::reflection::unload_index_target(
                self.type_owners.len(), self.type_owners.capacity(),
            ) {
                self.type_owners.shrink_to(target);
            }
            if let Some(target) = crate::metadata::reflection::unload_index_target(
                self.static_modules.len(), self.static_modules.capacity(),
            ) {
                self.static_modules.shrink_to(target);
            }
        }
        if self.pending.is_empty() {
            self.pending = ContextLiveness::default();
        } else if !to_reclaim.is_empty() {
            use crate::metadata::reflection::unload_index_target;
            let pending = &mut self.pending;
            if let Some(target) = unload_index_target(pending.asm_to_ctx.len(), pending.asm_to_ctx.capacity()) {
                pending.asm_to_ctx.shrink_to(target);
            }
            if let Some(target) = unload_index_target(pending.td_to_ctx.len(), pending.td_to_ctx.capacity()) {
                pending.td_to_ctx.shrink_to(target);
            }
            if let Some(target) = unload_index_target(pending.definitions.len(), pending.definitions.capacity()) {
                pending.definitions.shrink_to(target);
            }
            if let Some(target) = unload_index_target(pending.unloading.len(), pending.unloading.capacity()) {
                pending.unloading.shrink_to(target);
            }
        }
        (to_reclaim.len(), assemblies, types)
    }

    // ── Context accessors ───────────────────────────────────────────────────

    #[cfg(test)]
    pub(crate) fn context_exists(&self, ctx: ContextId) -> bool {
        self.contexts.contains_key(&ctx.0)
    }

    pub(crate) fn context_name(&self, ctx: ContextId) -> Option<String> {
        self.contexts.get(&ctx.0).map(|c| c.name.clone())
    }

    pub(crate) fn context_is_collectible(&self, ctx: ContextId) -> Option<bool> {
        self.contexts.get(&ctx.0).map(|c| c.is_collectible)
    }

    pub(crate) fn package_assemblies(&mut self, ctx: ContextId, name: &str) -> Vec<AssemblyId> {
        let Some(owner) = self.contexts.get_mut(&ctx.0) else { return Vec::new(); };
        if !owner.is_collectible || owner.state != ContextState::Active { return Vec::new(); }
        let index = owner.packages.get_or_insert_with(Default::default);
        for &id in &owner.assemblies[index.indexed..] {
            let module = self.assemblies[&id.0].module.as_ref().expect("private module");
            if let Some(package) = module.private.as_ref().and_then(|p| p.imports.package.as_ref()) {
                index.by_name.entry(package.clone()).or_default().push(id);
            }
        }
        index.indexed = owner.assemblies.len();
        index.by_name.get(name).cloned().unwrap_or_default()
    }

    pub(crate) fn clear_package_index(&mut self, ctx: ContextId) {
        if let Some(owner) = self.contexts.get_mut(&ctx.0) { owner.packages = None; }
    }

    pub(crate) fn context_assemblies(&self, ctx: ContextId) -> Vec<AssemblyId> {
        self.contexts
            .get(&ctx.0)
            .map(|c| c.assemblies.clone())
            .unwrap_or_default()
    }

    // ── Assembly accessors ──────────────────────────────────────────────────

    pub(super) fn projection(&self, handle: &NativeData) -> Option<Projection> {
        match handle {
            NativeData::AssemblyHandle(id) => Some(self.assemblies.get(&id.0)?.projection.clone()),
            NativeData::LoadContextHandle(id) => Some(self.contexts.get(&id.0)?.projection.clone()),
            _ => None,
        }
    }

    pub(crate) fn assembly_name(&self, aid: AssemblyId) -> Option<String> {
        self.assemblies.get(&aid.0).map(|a| a.name.clone())
    }

    pub(crate) fn assembly_context(&self, aid: AssemblyId) -> Option<ContextId> {
        self.assemblies.get(&aid.0).map(|a| a.context)
    }

    /// Whether the assembly's owning context is collectible. `false` for the
    /// root assembly and any unknown id (degrade to not-collectible).
    pub(crate) fn assembly_is_collectible(&self, aid: AssemblyId) -> bool {
        self.assemblies
            .get(&aid.0)
            .and_then(|a| self.context_is_collectible(a.context))
            .unwrap_or(false)
    }

    /// The `Arc<TypeDesc>`s defined by this assembly, sorted by FQ name for a
    /// stable, deterministic `GetTypes()` order (load-order determinism rule). Empty for
    /// the root assembly and reclaimed assemblies.
    pub(crate) fn assembly_types(&self, aid: AssemblyId) -> Vec<Arc<TypeDesc>> {
        let Some(entry) = self.assemblies.get(&aid.0) else {
            return Vec::new();
        };
        let Some(module) = entry.module.as_ref() else {
            return Vec::new();
        };
        let mut types: Vec<Arc<TypeDesc>> = module.type_registry.values().cloned().collect();
        types.sort_by(|a, b| a.name.cmp(&b.name));
        types
    }

    /// Fully-qualified names of the **free (top-level) functions** this assembly declares,
    /// sorted. A function is free when its owner prefix (everything before the last `.`) is
    /// not a type of this assembly. Compiler-synthesized functions are left out (see
    /// [`is_synthesized_fn`]); signature-overload keys (`f$1$int`) are real functions and stay.
    pub(crate) fn assembly_function_names(&self, aid: AssemblyId) -> Vec<String> {
        let Some(entry) = self.assemblies.get(&aid.0) else {
            return Vec::new();
        };
        let Some(module) = entry.module.as_ref() else {
            return Vec::new();
        };
        let mut out: Vec<String> = module
            .functions
            .iter()
            .map(|f| f.name.as_str())
            .filter(|n| !is_synthesized_fn(n))
            .filter(|n| match n.rfind('.') {
                Some(i) => !module.type_registry.contains_key(&n[..i]),
                None => true,
            })
            .map(|n| n.to_string())
            .collect();
        out.sort();
        out
    }

    /// A function's index in this assembly's own module.
    pub(crate) fn assembly_function_index(&self, aid: AssemblyId, name: &str) -> Option<usize> {
        let module = self.assemblies.get(&aid.0)?.module.as_ref()?;
        module.function_row(name).map(|(idx, _)| idx)
    }

    pub(crate) fn reflection_type_by_id(&self, id: TypeId, assembly: AssemblyId) -> Option<(Arc<TypeDesc>, AssemblyId)> {
        let find = |entry: &AssemblyEntry| {
            entry.module.as_ref()?.type_registry.values().find(|td| td.id == id).cloned()
        };
        if let Some(td) = self.assemblies.get(&assembly.0).and_then(find) {
            return Some((td, assembly));
        }
        self.assemblies.iter().find_map(|(&index, entry)| {
            find(entry).map(|td| (td, AssemblyId(index)))
        })
    }

    pub(crate) fn private_type_owner(&self, td: &TypeDesc) -> Option<(AssemblyId, Arc<Module>)> {
        let id = *self.type_owners.get(&(std::ptr::from_ref(td) as usize))?;
        Some((id, self.assembly_module(id)?))
    }

    pub(crate) fn assembly_module(&self, aid: AssemblyId) -> Option<Arc<Module>> {
        self.assemblies.get(&aid.0)?.module.clone()
    }
}

/// Compiler-synthesized function names, by the emitter's naming conventions:
/// `__`-prefixed helpers (attribute factories `__attr$…`, `__static_init__`, method-group
/// thunks), lifted lambdas / local functions (`…__lambda_N`), generic specializations
/// (`f:int`), and `$`-suffixed bodies that are not an overload key (`f$impl`). An overload
/// key is `name$<arity>$<types>` — `$` followed by a digit — and names a real function.
pub(crate) fn is_synthesized_fn(qualified: &str) -> bool {
    let simple = qualified.rsplit('.').next().unwrap_or(qualified);
    if simple.starts_with("__") || simple.contains("__lambda_") || simple.contains("__mg_thunk_") {
        return true;
    }
    if qualified.contains(':') {
        return true;
    }
    match simple.find('$') {
        Some(i) => !simple[i + 1..].starts_with(|c: char| c.is_ascii_digit()),
        None => false,
    }
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod context_tests;
