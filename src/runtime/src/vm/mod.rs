//! VM state composition, pinned attachment and balanced lifetime management.
//! Domain behavior belongs to exec, loader, metadata, threads and diagnostics.
//!
//! Consumers borrow state via the VM accessors.
//! ```
//! fn observe(ctx: &z42::vm::VmContext) {
//!     let _ = (ctx.exec(), ctx.diagnostics(), ctx.core().diagnostics());
//! }
//! ```
//! ```compile_fail
//! fn bypass(ctx: &z42::vm::VmContext) { let _ = &ctx.exec; }
//! ```
//! ```compile_fail
//! fn bypass_core(ctx: &z42::vm::VmContext) { let _ = &ctx.core; }
//! ```
//! ```compile_fail
//! fn bypass_core_fields(core: &z42::vm::VmCore) { let _ = (&core.heap, &core.runtime, &core.loader); }
//! ```
//! The retired aggregate namespace has no compatibility export:
//! ```compile_fail
//! use z42::context::VmContext;
//! ```
//! VM consumers use the module contract independently of its implementation layout:
//! ```
//! use z42::vm::{VmCore, VmContext, VmExtensions};
//! let _: Option<std::sync::Arc<VmCore>> = None;
//! let _: Option<std::pin::Pin<Box<VmContext>>> = None;
//! let _ = VmExtensions::new();
//! let _: fn() -> Vec<std::sync::Arc<VmCore>> = z42::vm::vm_cores_snapshot;
//! ```
//! ```compile_fail
//! use z42::vm::VM_CORES;
//! ```
use crate::metadata::statics::StaticFields;
use std::marker::PhantomPinned;
use std::sync::Arc;
use crate::gc::Heap;

mod composition;
#[cfg(feature = "cli")]
pub(crate) use composition::resolve_package_search;
#[cfg(test)]
pub(crate) use composition::{core_catalog, core_functions, core_registry};
mod extensions;
pub(crate) mod registry;
mod wiring {
    //! Connect VM-owned services after the core has a stable shared owner.
    use std::sync::Arc;
    use super::VmCore;

    pub(super) fn wire(core: &Arc<VmCore>, config: &crate::config::VmConfig) {
        super::registry::register(core);
        crate::threads::wire_gc_pressure(core);

        core.heap().configure_vm_collection(config.gc_max_bytes, config.gc_trace);

        crate::threads::install_vm_roots(core);
        let weak = Arc::downgrade(core);
        #[cfg(feature = "interp")]
        core.exec()
            .task_runtime
            .bind_vm(weak.clone(), config.async_workers, config.blocking_max_threads);
        core.heap().set_context_reclaimer(core.loader().context_reclaimer(Arc::new(move |assemblies, types| {
            if let Some(core) = weak.upgrade() {
                core.exec().engines.reclaim_assembly_plans(assemblies);
                core.runtime().reflection_members.reclaim(assemblies, types);
                core.runtime().reflection_types.reclaim(types);
            }
        })));
    }
}
pub use extensions::{ExtensionState, VmExtensions};


pub(crate) mod aot_compile;
mod aot_trim;
pub(crate) mod app_state;
pub(crate) mod assembly;
mod builder;
#[cfg(test)]
pub(crate) use builder::VmBuilder;
pub(crate) mod program;
#[cfg(any(feature = "shared-core", feature = "jit-test-support"))]
pub(crate) use program::LoadedProgram;
#[cfg(test)]
mod program_tests;

pub(crate) type VmObjectProtocol = crate::object::ObjectProtocol<VmContext, crate::exec::builtin_abi::BuiltinError, Arc<str>>;

/// State shared by all contexts of one VM, owned through `Arc<VmCore>`.
/// Subsystems own their synchronization and teardown; contexts retain thread-local
/// frames, pending exceptions and allocation arenas. Concrete core-library and
/// interop resources live in frozen extension state.
pub struct VmCore {
    /// Process-unique monotonic VM identity used to scope per-VM cached IR safely across shared modules.
    id: u64,
    /// Instances stop before heap/engine teardown; their library leases outlive callbacks.
    components: std::sync::OnceLock<crate::components::api::VmComponents>,
    threads: crate::threads::ThreadState,
    /// Captured at construction from `VmConfig` (worker-thread stack size;
    /// runtime-audit P0-4). Spawns read this snapshot, never process config.
    vm_thread_stack_size: usize,
    /// Shared execution state, including engine registrations and backend code lifetime.
    exec: crate::exec::ExecState,
    object_protocol: VmObjectProtocol,
    /// Owned heap. Its root providers keep Weak<VmCore> to avoid ownership cycles.
    /// Metadata and interop providers remain alive until after heap teardown.
    heap: Box<Heap>,
    runtime: crate::metadata::MetadataState,
    loader: crate::loader::LoaderState,

    /// Observation state shared by this VM; per-thread counters stay on each context.
    diagnostics: crate::diagnostics::DiagnosticsState,
    /// Configured profiler backend source; loaded backend owns its own component/code leases.
    profiling: crate::components::api::ProfilingState,

    /// Released after the heap and engines so extension-owned resources outlive them.
    ext_state: crate::vm::ExtensionState,
    /// The host session's output sinks, cloned in at construction; empty when no host redirected.
    host_sinks: crate::pal::console::HostSinks,
}

/// One pinned per-thread view of a VM. Subsystems retain their own synchronization;
/// the aggregate adds no lock. Core remains shared while all other state is private.
pub struct VmContext {
    core: Arc<VmCore>,
    exec: crate::exec::ThreadExecState,
    diagnostics: crate::diagnostics::ThreadDiagnosticsState,
    runtime: crate::metadata::ThreadMetadataState,
    threads: crate::threads::ThreadLocalState,
    /// Keeps the registered context and nested JIT fields at stable addresses.
    _pin: PhantomPinned,
}

/// Actual nested offset of the per-thread safepoint throttle in the context.
/// Generated code must use this constant instead of assuming Rust field order.
pub(crate) const VM_CONTEXT_SAFEPOINT_SKIP_OFFSET: usize =
    std::mem::offset_of!(VmContext, threads) + crate::threads::SAFEPOINT_SKIP_OFFSET;

/// Stack bound read directly by every compiled prologue.
pub(crate) const VM_CONTEXT_STACK_LIMIT_OFFSET: usize =
    std::mem::offset_of!(VmContext, exec) + crate::exec::ThreadExecState::STACK_LIMIT_OFFSET;

/// Registry pointer read by inline string intrinsics' package-init gate.
pub(crate) const VM_CONTEXT_CCTORS_OFFSET: usize =
    std::mem::offset_of!(VmContext, exec) + crate::exec::ThreadExecState::CCTORS_OFFSET;

/// Per-thread `AtomicU8` flag (`1` while an async continuation is unwinding).
pub(crate) const VM_CONTEXT_ASYNC_PENDING_OFFSET: usize =
    std::mem::offset_of!(VmContext, exec) + crate::exec::ThreadExecState::ASYNC_PENDING_OFFSET;

/// Per-thread cached `EngineHandle` (`AtomicPtr<c_void>`) of the VM's active optimizing engine.
pub(crate) const VM_CONTEXT_OPTIMIZING_ENGINE_OFFSET: usize =
    std::mem::offset_of!(VmContext, exec) + crate::exec::ThreadExecState::OPTIMIZING_ENGINE_OFFSET;

/// Per-thread cached `EngineHandle` (`AtomicPtr<c_void>`) of the VM's active AOT engine.
pub(crate) const VM_CONTEXT_AOT_ENGINE_OFFSET: usize =
    std::mem::offset_of!(VmContext, exec) + crate::exec::ThreadExecState::AOT_ENGINE_OFFSET;

/// Per-thread contiguous virtual register slab header (`AbiRegBuffer`) shared by interp and JIT.
pub(crate) const VM_CONTEXT_REG_SLAB_OFFSET: usize =
    std::mem::offset_of!(VmContext, exec) + crate::exec::ThreadExecState::REG_SLAB_OFFSET;

/// Owner-thread call-frame stack header (`AbiFrameStack`) for inline push/pop/pc updates.
pub(crate) const VM_CONTEXT_FRAME_STACK_OFFSET: usize =
    std::mem::offset_of!(VmContext, exec) + crate::exec::ThreadExecState::FRAME_STACK_OFFSET;

impl VmContext {
    #[inline] pub fn core(&self) -> &Arc<VmCore> { &self.core }
    pub(crate) fn query_cache_usage(&self) -> crate::metadata::QueryCacheUsage {
        self.runtime.query_cache_usage()
    }

    #[inline] pub(crate) fn type_queries(&self) -> &crate::metadata::TypeQueries { self.runtime.queries() }
    #[inline] pub fn exec(&self) -> &crate::exec::ThreadExecState { &self.exec }
    #[inline] pub fn diagnostics(&self) -> &crate::diagnostics::ThreadDiagnosticsState { &self.diagnostics }
    #[inline] pub fn threads(&self) -> &crate::threads::ThreadLocalState { &self.threads }
}
impl VmCore {
    #[inline] pub(crate) fn id(&self) -> u64 { self.id }
    #[inline] pub(crate) fn vm_thread_stack_size(&self) -> usize { self.vm_thread_stack_size }
    #[inline] pub(crate) fn object_protocol(&self) -> &VmObjectProtocol { &self.object_protocol }
    #[inline] pub(crate) fn profiling(&self) -> &crate::components::api::ProfilingState { &self.profiling }
    #[inline] pub(crate) fn components(&self) -> &std::sync::OnceLock<crate::components::api::VmComponents> { &self.components }
    #[inline] pub(crate) fn exec(&self) -> &crate::exec::ExecState { &self.exec }
    #[inline] pub fn heap(&self) -> &Heap { &self.heap }
    #[inline] pub fn runtime(&self) -> &crate::metadata::MetadataState { &self.runtime }
    #[inline] pub fn diagnostics(&self) -> &crate::diagnostics::DiagnosticsState { &self.diagnostics }
    #[inline] pub fn loader(&self) -> &crate::loader::LoaderState { &self.loader }
    #[inline] pub fn threads(&self) -> &crate::threads::ThreadState { &self.threads }
    #[inline] pub fn ext_state(&self) -> &crate::vm::ExtensionState { &self.ext_state }
    #[inline] pub(crate) fn host_sinks(&self) -> &crate::pal::console::HostSinks { &self.host_sinks }
}

/// Take a snapshot of live Cores for diagnostic tools outside the signal handler.
pub fn vm_cores_snapshot() -> Vec<Arc<VmCore>> {
    registry::live_snapshot()
}

impl VmContext {
    // ── GC heap ───────────────────────────────────────────────────────────

    /// Borrow the GC heap as a trait object. All script-driven allocations go
    /// through this entry point; see `docs/internals/src/runtime/gc.md`.
    pub fn heap(&self) -> &Heap {
        self.core.heap.as_ref()
    }


    /// Public accessor for the shared compiled Module installed by
    /// [`with_module`](Self::with_module). Returns `None` if VmContext was
    /// built via [`new`](Self::new) (test path).
    pub fn module(&self) -> Option<&Arc<crate::metadata::Module>> {
        self.core.runtime.module.as_ref()
    }

    /// The VM's function table (per-VM `FnId`s; see `metadata::ids::func_table`).
    #[inline]
    pub fn funcs(&self) -> &crate::metadata::ids::FuncTable {
        &self.core.runtime.funcs
    }

    /// The VM's type table (process-global `TypeId`s; see `metadata::ids::type_table`).
    #[inline]
    pub fn types(&self) -> &crate::metadata::ids::TypeTable {
        &self.core.runtime.types
    }

    /// Clone the shared `Arc<VmCore>` — needed by external integration
    /// tests / embedders that spawn raw OS threads and want to construct
    /// a child VmContext via [`new_with_core`](Self::new_with_core). The
    /// `core` field itself is private; this is the public cloning accessor.
    pub fn core_arc(&self) -> Arc<VmCore> {
        Arc::clone(&self.core)
    }

    /// Borrow this VM's extension state by its exact Rust type, without a new lock.
    /// Returns `None` when the type was not registered before VM creation.
    pub fn ext<T: std::any::Any + Send + Sync>(&self) -> Option<&T> {
        self.core.ext_state.get::<T>()
    }

    /// The file system this VM reads and writes through.
    pub fn vfs(&self) -> &Arc<dyn crate::pal::fs::Vfs> {
        &self.core.loader.vfs
    }

}
/// Mechanism inputs resolved by the host; no concrete backend or configuration parser.
struct RuntimeInputs {
    extensions: crate::vm::ExtensionState,
    config: crate::config::VmConfig,
    object_protocol: VmObjectProtocol,
    engines: crate::exec::EngineRegistry,
    builtins: &'static [crate::exec::builtin_abi::BuiltinDesc],
    catalog: &'static crate::metadata::builtin_catalog::BuiltinCatalog,
    sampler: crate::diagnostics::Sampling,
    host_sinks: crate::pal::console::HostSinks,
}
impl VmContext {
    fn with_runtime(
        module: Option<Arc<crate::metadata::Module>>,
        vfs: Arc<dyn crate::pal::fs::Vfs>,
        inputs: RuntimeInputs,
    ) -> std::pin::Pin<Box<Self>> {
        let RuntimeInputs { extensions: ext_state, config, object_protocol, engines,
            builtins, catalog, sampler, host_sinks } = inputs;
        // Construct VmCore with heap embedded; scanner is installed AFTER
        // wrapping in Arc so the closure can capture Weak<VmCore> (cycle
        // avoidance: heap owns the scanner, scanner refs core, core owns
        // heap → strong-Arc loop = leak). Weak.upgrade() per call.
        static NEXT_CORE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let core: Arc<VmCore> = Arc::new(VmCore {
            id: NEXT_CORE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            components: std::sync::OnceLock::new(),
            profiling: Default::default(),
            threads: crate::threads::ThreadState::new(
                config.safepoint_throttle, crate::diagnostics::poll_sampling,
            ),
            vm_thread_stack_size: config.vm_thread_stack_size,
            loader: crate::loader::LoaderState::new(vfs),
            heap:                 Box::new(Heap::new(config.gc)),
            runtime: crate::metadata::MetadataState::new(module, catalog),

            diagnostics: crate::diagnostics::DiagnosticsState::new(config.gc.pause_window, sampler),
            exec: crate::exec::ExecState::new(
                engines, builtins, config.stack_alloc, crate::diagnostics::native_call_entered,
            ),
            object_protocol,
            ext_state,
            host_sinks,
        });

        wiring::wire(&core, &config);

        Self::new_with_core(core)
    }
}
impl VmContext {
    /// Spawned-thread entry: build a VmContext that **shares** an existing
    /// `Arc<VmCore>` instead of creating a new one. Used by
    /// `__thread_spawn`'s spawned closure so the worker thread sees the
    /// same module / static_fields / heap / lazy_loader / extension state
    /// state as the parent thread.
    ///
    /// Register each worker with the Core so GC can find its thread-local
    /// roots. Drop removes the registration before deallocation.
    pub fn new_with_core(core: Arc<VmCore>) -> std::pin::Pin<Box<Self>> {
        let threads = core.threads().new_local_state();
        let ctx = Self {
            exec: crate::exec::ThreadExecState::new(&core.runtime.cctors, &core.exec.engines),
            core,
            diagnostics: Default::default(),
            runtime: crate::metadata::ThreadMetadataState::new(),
            threads,
            _pin: PhantomPinned,
        };
        let boxed = Box::pin(ctx);
        // SAFETY: this fresh context belongs to its Core and stays pinned until
        // its Drop calls detach_context.
        unsafe { crate::threads::attach_context(boxed.as_ref()) };
        boxed
    }


}

impl Drop for VmContext {
    /// Retire mutator resources and remove the registration before freeing
    /// the pinned allocation.
    fn drop(&mut self) {
        #[cfg(feature = "interp")]
        let is_user_ctx = self.exec.scheduler_worker_id().is_none();
        #[cfg(feature = "interp")]
        self.core.exec().task_runtime.flush_thread_ready(&self.exec);
        let retained = self.core.diagnostics();
        crate::threads::detach_context(self, |leaving| {
            retained.retire(leaving.diagnostics());
        });
        #[cfg(feature = "interp")]
        if is_user_ctx {
            self.core.exec().task_runtime.on_user_context_detached(&self.core);
        }
    }
}

impl crate::loader::LoaderHooks for VmCore {
    #[inline]
    fn loaded(&self, name: String, byte_size: Option<u64>) {
        self.diagnostics.module_loads().loaded(name, byte_size);
    }

    fn invalidate_lookups(
        &self, local: &crate::metadata::ThreadMetadataState,
    ) -> Vec<crate::metadata::RetiredLookups> {
        let mut retired = vec![local.invalidate_all()];
        self.threads.visit_contexts(|view| {
            if !std::ptr::eq(local, &view.runtime) {
                retired.push(view.runtime.invalidate_all());
            }
        });
        retired
    }
}

impl VmContext {
    #[inline]
    pub fn loader(&self) -> crate::loader::RuntimeLoader<'_> {
        crate::loader::RuntimeLoader::new(
            &self.core.loader, &self.core.runtime, &self.runtime,
            self.core.as_ref(),
        )
    }
    #[inline]
    pub fn statics(&self) -> crate::metadata::statics::StaticFields<'_> {
        StaticFields::new(&self.core.runtime.statics, &self.core.runtime.cctors)
    }
    #[inline]
    pub fn initialization(&self) -> crate::exec::Initialization<'_> {
        crate::exec::Initialization::new(self)
    }
    #[inline]
    pub fn counters(&self) -> &crate::diagnostics::RuntimeCounters { self.diagnostics.counters() }

    pub(crate) fn emit_jit_module_compiled(&self, module_name: &str, function_count: u32, duration_us: u64) {
        crate::diagnostics::emit_runtime_event(self, || {
            crate::diagnostics::RuntimeEvent::JitModuleCompiled {
                module_name: module_name.to_owned(),
                function_count,
                duration_us,
            }
        });
    }

    pub(crate) fn emit_exception_thrown(&self, build: impl FnOnce() -> (String, String)) {
        crate::diagnostics::emit_exception_thrown(self, build);
    }

    pub(crate) fn emit_exception_caught(&self, build: impl FnOnce() -> (String, u32)) {
        crate::diagnostics::emit_runtime_event(self, || {
            let (class, frames_unwound) = build();
            crate::diagnostics::RuntimeEvent::ExceptionCaught { class, frames_unwound }
        });
    }

    #[cfg(all(feature = "interp", feature = "native-interop"))]
    pub(crate) fn emit_native_call_entered(&self, module: &str, type_name: &str, symbol: &str) {
        crate::diagnostics::emit_runtime_event(self, || {
            crate::diagnostics::RuntimeEvent::NativeCallEntered {
                module: module.to_string(),
                symbol: format!("{type_name}::{symbol}"),
            }
        });
    }

    /// The minimal resolution view handed to `metadata::resolve` — the
    /// composition layer owns the adaptation, resolution never sees the VM.
    #[inline]
    pub(crate) fn resolve_services(&self) -> VmResolveServices<'_> {
        VmResolveServices {
            funcs: self.funcs(),
            builtins: &self.core.runtime.builtins,
            static_table: &self.core.runtime.statics,
            cctors: &self.core.runtime.cctors,
            loader: self.loader(),
        }
    }
}

/// The borrowed tables and loader used during token resolution.
/// Pending owners are enqueued and drained before resolved tokens are published.
pub(crate) struct VmResolveServices<'a> {
    funcs: &'a crate::metadata::ids::FuncTable,
    builtins: &'a crate::metadata::builtin_catalog::BuiltinCatalog,
    static_table: &'a crate::metadata::statics::StaticTable,
    cctors: &'a crate::metadata::statics::CctorRegistry,
    loader: crate::loader::RuntimeLoader<'a>,
}

impl crate::metadata::resolve::ResolveServices for VmResolveServices<'_> {
    fn funcs(&self) -> &crate::metadata::ids::FuncTable { self.funcs }
    fn builtins(&self) -> &crate::metadata::builtin_catalog::BuiltinCatalog { self.builtins }
    fn statics(&self) -> crate::metadata::statics::StaticFields<'_> {
        StaticFields::new(self.static_table, self.cctors)
    }
    fn has_loaded_type(&self, class_fq: &str) -> bool { self.loader.has_loaded_type(class_fq) }
    fn settle_type_loads(&self, owners: &[String]) {
        for owner in owners {
            self.loader.enqueue_type_load(owner);
        }
        self.loader.drain_pending_type_loads();
    }
}


#[cfg(test)]
mod vm_tests;

#[cfg(any(test, feature = "jit-test-support"))]
#[doc(hidden)]
pub use builder::jit_test_context;
