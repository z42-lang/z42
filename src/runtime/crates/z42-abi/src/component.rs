//! Component protocol C ABI: stable `#[repr(C)]` descriptors, headers, IDs,
//! [`ServiceLocator`], and component-provided capability tables (`*Api` / `*EngineApi`)
//! shared by Core and independent Tier 2 components.
//!
//! No owned Rust values or VM internals cross this ABI. Descriptors and tables
//! remain immutable for the lifetime of the library that exports them.

use core::ffi::c_void;

pub use crate::services::VmInfoService;
pub use crate::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOsrState, AbiStr, AbiTierConfig,
    AbiTierTargetKind, AbiTryStatus, DebuggerHandle, EngineHandle, FuncHandle, InstanceHandle,
    JitCompilerHandle, ModuleHandle, ProfilerHandle, ThreadHandle, VmHandle,
};

pub const COMPONENT_ABI_VERSION: u32 = 1;

macro_rules! id_type {
    ($name:ident) => {
        #[repr(C)]
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub [u8; 16]);
        impl $name {
            pub const fn new(value: u128) -> Self {
                Self(value.to_be_bytes())
            }
        }
        impl core::fmt::Display for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                for byte in self.0 {
                    write!(f, "{byte:02x}")?;
                }
                Ok(())
            }
        }
    };
}
id_type!(ComponentId);
id_type!(InterfaceId);

/// Integer newtype accepts unknown native status values without enum-discriminant UB.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComponentStatus(pub u32);
impl ComponentStatus {
    pub const OK: Self = Self(0);
    pub const UNAVAILABLE: Self = Self(1);
    pub const ERROR: Self = Self(2);
    pub const INVALID_ARGUMENT: Self = Self(3);
    /// Managed exception was raised and placed in the thread's pending exception slot.
    pub const THROWN: Self = Self(4);
    /// Async frame captured its continuation and must unwind out of the active frame.
    pub const SUSPENDED: Self = Self(5);
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ApiHeader {
    pub version: u32,
    pub size: u32,
}
impl ApiHeader {
    pub const fn of<T>(version: u32) -> Self {
        Self {
            version,
            size: core::mem::size_of::<T>() as u32,
        }
    }
}

/// # Safety
/// Implementors must be immutable, C-layout, header-first function tables with no
/// owned Rust data. ID/version identify the exact table; callbacks obey their ABI
/// and synchronization contracts. Returned tables remain valid until destroy_vm.
pub unsafe trait ComponentInterface: Copy + Send + Sync + 'static {
    const ID: InterfaceId;
    const VERSION: u32;
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct InterfaceSpec {
    pub id: InterfaceId,
    pub version: u32,
    pub size: u32,
    pub alignment: u32,
}
impl InterfaceSpec {
    pub const fn of<T: ComponentInterface>() -> Self {
        Self {
            id: T::ID,
            version: T::VERSION,
            size: core::mem::size_of::<T>() as u32,
            alignment: core::mem::align_of::<T>() as u32,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InterfaceRef {
    pub api: *const ApiHeader,
    pub context: InstanceHandle,
}
impl InterfaceRef {
    pub const NONE: Self = Self {
        api: core::ptr::null(),
        context: core::ptr::null_mut(),
    };
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct IdSpan {
    pub data: *const ComponentId,
    pub len: usize,
}
impl IdSpan {
    pub const EMPTY: Self = Self {
        data: core::ptr::null(),
        len: 0,
    };
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InterfaceSpan {
    pub data: *const InterfaceSpec,
    pub len: usize,
}

/// Core-provided service locator handed to components in `create_vm`.
///
/// Components query domain-scoped Core services (`VmInfoService`, `FrameService`,
/// `ObjectService`, `ArrayService`, `StructService`, `DispatchService`,
/// `CodegenService`) once during `create_vm`. Core enforces least privilege:
/// non-execution components receive `UNAVAILABLE` for execution services.
///
/// By-ID peer lookup (`query_component`) is an internal test-build facility and
/// returns `UNAVAILABLE` in production builds.
#[repr(C)]
pub struct ServiceLocator {
    pub header: ApiHeader,
    pub get_service:
        unsafe extern "C" fn(VmHandle, InterfaceId, u32, *mut InterfaceRef) -> ComponentStatus,
    pub query_component: unsafe extern "C" fn(
        VmHandle,
        ComponentId,
        InterfaceId,
        u32,
        *mut InterfaceRef,
    ) -> ComponentStatus,
}

pub type ComponentInit = unsafe extern "C" fn() -> *const ComponentDescriptor;
pub type CreateVm =
    unsafe extern "C" fn(*const ServiceLocator, VmHandle, *mut InstanceHandle) -> ComponentStatus;
pub type DestroyVm = unsafe extern "C" fn(InstanceHandle);
pub type QueryInterface =
    unsafe extern "C" fn(InstanceHandle, InterfaceId, u32, *mut InterfaceRef) -> ComponentStatus;

/// Immutable factory descriptor exported by `z42_<name>_init`. All pointer spans
/// must be valid for the library's lifetime. Callbacks/state must support concurrent
/// interface leases. No unwinding may cross the ABI. `create_vm`'s non-null output
/// must always be destroyable, including on failure; a stateless instance may use a
/// null handle.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ComponentDescriptor {
    pub header: ApiHeader,
    pub build_id: [u8; 32],
    pub id: ComponentId,
    pub dependencies: IdSpan,
    pub interfaces: InterfaceSpan,
    pub create_vm: Option<CreateVm>,
    pub destroy_vm: Option<DestroyVm>,
    pub query_interface: Option<QueryInterface>,
}
// Descriptors are immutable; registering their factories is unsafe and requires all
// spans/callbacks to satisfy the contract above. They retain no mutable VM state.
unsafe impl Sync for ComponentDescriptor {}

// ── Execution engine components & generic engine APIs ───────────────────────

pub const INTERP_COMPONENT: ComponentId = ComponentId::new(0x7a34322e696e746572702e7631000000);
pub const JIT_COMPONENT: ComponentId = ComponentId::new(0x7a34322e6a69742e7631000000000000);

/// Generic optimizing-tier execution engine interface (maps 1:1 to `ExecutionRole::Optimizing`).
///
/// Implemented by `z42-jit` (Phase 2) and future optimizing/AOT backends so Core
/// never links engine-specific runtime state.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptimizingEngineApi {
    pub header: ApiHeader,
    pub create_engine: unsafe extern "C" fn(
        config: AbiTierConfig,
        out_engine: *mut EngineHandle,
    ) -> ComponentStatus,
    pub destroy_engine: unsafe extern "C" fn(engine: EngineHandle),
    pub osr_threshold: unsafe extern "C" fn(engine: EngineHandle) -> u32,
    pub invoke_entry: unsafe extern "C" fn(
        engine: EngineHandle,
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        args: *const AbiCallArgs,
        out_outcome: *mut AbiExecOutcome,
    ) -> ComponentStatus,
    pub try_invoke_tiered: unsafe extern "C" fn(
        engine: EngineHandle,
        thread: ThreadHandle,
        target_kind: AbiTierTargetKind,
        site_id: usize,
        func: FuncHandle,
        args: *const AbiCallArgs,
        mta: AbiOpaqueSpan,
        out_outcome: *mut AbiExecOutcome,
    ) -> AbiTryStatus,
    pub try_osr: unsafe extern "C" fn(
        engine: EngineHandle,
        thread: ThreadHandle,
        func: FuncHandle,
        header_block: usize,
        state: *const AbiOsrState,
        out_outcome: *mut AbiExecOutcome,
    ) -> AbiTryStatus,
}
unsafe impl ComponentInterface for OptimizingEngineApi {
    // ASCII "z42.eng.opt.v1\0\0"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e656e672e6f70742e76310000);
    const VERSION: u32 = 1;
}

/// Generic baseline execution engine interface (maps 1:1 to `ExecutionRole::Baseline`).
///
/// Implemented by `z42-interp` (Phase 3) so Core drives all execution through a
/// single engine-agnostic boundary.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BaselineEngineApi {
    pub header: ApiHeader,
    pub invoke: unsafe extern "C" fn(
        engine: EngineHandle,
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        args: *const AbiCallArgs,
        mta: AbiOpaqueSpan,
        out_outcome: *mut AbiExecOutcome,
    ) -> ComponentStatus,
    pub resume: unsafe extern "C" fn(
        engine: EngineHandle,
        thread: ThreadHandle,
        module: ModuleHandle,
        continuation_ptr: *const c_void,
        meta_ptr: *const c_void,
        incoming_ptr: *const c_void,
        out_outcome: *mut AbiExecOutcome,
    ) -> ComponentStatus,
    /// Optionally bind an optimizing engine so hot calls and loop back-edges can tier up / OSR.
    pub attach_optimizing: unsafe extern "C" fn(
        engine: EngineHandle,
        opt_api: *const OptimizingEngineApi,
        opt_handle: EngineHandle,
    ) -> ComponentStatus,
}
unsafe impl ComponentInterface for BaselineEngineApi {
    // ASCII "z42.eng.base.v1\0"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e656e672e626173652e763100);
    const VERSION: u32 = 1;
}

// ── Transitional interpreter / JIT compiler APIs (retired in Phase 2 & 3) ───

/// Execute one basic block in a borrowed activation. Return the next block
/// or INTERP_STOP after storing an outcome (including errors) in the host.
/// The driver calls synchronously on the same thread and retains no pointers.
pub type InterpBlock = unsafe extern "C" fn(*mut c_void, usize, usize) -> usize;
pub const INTERP_STOP: usize = usize::MAX;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InterpreterApi {
    pub header: ApiHeader,
    pub execute: unsafe extern "C" fn(*mut c_void, usize, usize, InterpBlock),
}
unsafe impl ComponentInterface for InterpreterApi {
    const ID: InterfaceId = InterfaceId::new(0x7a34322e696e746572702e6c6f6f7000);
    const VERSION: u32 = 1;
}

/// Optional interpreter capability. The driver accepts the next PC after a
/// bounded sequence of blocks. Without this opt-in, InterpBlock stays single-step.
/// The host may always execute fewer blocks (e.g. while debugging).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct InterpreterSlices {
    pub header: ApiHeader,
}
unsafe impl ComponentInterface for InterpreterSlices {
    const ID: InterfaceId = InterfaceId::new(0x7a34322e696e746572702e736c696365);
    const VERSION: u32 = 1;
}

/// Pure C ABI JIT compiler vtable (transitional; replaced by [`OptimizingEngineApi`] in Phase 2).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct JitCompilerApi {
    pub header: ApiHeader,
    pub create: unsafe extern "C" fn(
        layout: *const crate::layout::VmLayout,
        symbols: crate::layout::HelperSymbolSpan,
        config: crate::ir::IrCompilerConfig,
        out_compiler: *mut JitCompilerHandle,
    ) -> ComponentStatus,
    pub compile_function: unsafe extern "C" fn(
        compiler: JitCompilerHandle,
        func: *const crate::ir::IrFunction,
        osr_entry: i32,
        out_code_ptr: *mut *const u8,
    ) -> ComponentStatus,
    pub destroy: unsafe extern "C" fn(compiler: JitCompilerHandle),
}
unsafe impl ComponentInterface for JitCompilerApi {
    // ASCII "z42.jit.compiler"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e6a69742e636f6d70696c6572);
    // Version 3: consumes unified `IrFunction` (with complete opcode set) and `VmLayout`.
    const VERSION: u32 = 3;
}

// ── Profiler component ──────────────────────────────────────────────────────

/// Optional diagnostics implementation. Communicates with Core strictly over pure C ABI.
pub const PROFILER_COMPONENT: ComponentId = ComponentId::new(0x7a34322e70726f66696c65722e763100);

/// Opaque captured heap snapshot handle owned by Core until `ProfilerApi::snapshot_destroy`.
pub type HeapSnapshotHandle = *mut c_void;
/// Opaque retention graph handle owned by Core until `ProfilerApi::retention_destroy`.
pub type RetentionGraphHandle = *mut c_void;

/// Callback receiving a UTF-8 error message before an error status returns.
pub type ProfilerErrorCallback =
    unsafe extern "C" fn(ctx: *mut c_void, msg_ptr: *const u8, msg_len: usize);
/// Callback receiving each direct retainer from `ProfilerApi::retention_direct_referrers`.
pub type ProfilerRetainerVisitor = unsafe extern "C" fn(
    ctx: *mut c_void,
    kind: u8,
    type_name_ptr: *const u8,
    type_name_len: usize,
    id: usize,
);
/// Callback receiving each retaining root kind from `ProfilerApi::retention_retaining_roots`.
pub type ProfilerRootVisitor = unsafe extern "C" fn(ctx: *mut c_void, root_kind: u8);

/// Wire node kind for `ProfilerApi::snapshot_add_node`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfilerNodeKind {
    Array = 1,
    Object = 3,
}

/// Wire edge kind for `ProfilerApi::snapshot_add_edge`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfilerEdgeKind {
    Element = 1,
    Property = 2,
}

/// Wire retainer kind for `ProfilerApi::retention_*`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfilerRetainerKind {
    Object = 0,
    Array = 1,
}

/// Wire GC root category for `ProfilerApi::retention_*`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfilerRootKind {
    StaticField = 0,
    StackFrame = 1,
    Pinned = 2,
}

/// Pure C ABI profiler vtable (zero Rust-ABI dependency on `z42` Core).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ProfilerApi {
    pub header: ApiHeader,
    pub create_backend: unsafe extern "C" fn(hz: u32, trace: u32) -> ProfilerHandle,
    pub destroy_backend: unsafe extern "C" fn(backend: ProfilerHandle),
    pub should_sample: unsafe extern "C" fn(backend: ProfilerHandle) -> u8,
    pub record_sample: unsafe extern "C" fn(
        backend: ProfilerHandle,
        frames_ptr: *const AbiStr,
        frames_len: usize,
    ),
    pub flush_folded: unsafe extern "C" fn(
        backend: ProfilerHandle,
        path_ptr: *const u8,
        path_len: usize,
        err_cb: ProfilerErrorCallback,
        err_ctx: *mut c_void,
    ) -> ComponentStatus,
    pub flush_trace: unsafe extern "C" fn(
        backend: ProfilerHandle,
        path_ptr: *const u8,
        path_len: usize,
        err_cb: ProfilerErrorCallback,
        err_ctx: *mut c_void,
    ) -> ComponentStatus,

    pub snapshot_begin: unsafe extern "C" fn() -> HeapSnapshotHandle,
    pub snapshot_add_node: unsafe extern "C" fn(
        snapshot: HeapSnapshotHandle,
        heap_id: usize,
        node_kind: u8,
        name_ptr: *const u8,
        name_len: usize,
        self_size: u32,
    ),
    pub snapshot_add_edge: unsafe extern "C" fn(
        snapshot: HeapSnapshotHandle,
        from_heap_id: usize,
        to_heap_id: usize,
        edge_kind: u8,
        prop_ptr: *const u8,
        prop_len: usize,
        elem_index: u32,
    ),
    pub snapshot_add_pinned_root:
        unsafe extern "C" fn(snapshot: HeapSnapshotHandle, target_heap_id: usize),
    pub snapshot_write: unsafe extern "C" fn(
        snapshot: HeapSnapshotHandle,
        path_ptr: *const u8,
        path_len: usize,
        out_bytes: *mut i64,
        err_cb: ProfilerErrorCallback,
        err_ctx: *mut c_void,
    ) -> ComponentStatus,
    pub snapshot_destroy: unsafe extern "C" fn(snapshot: HeapSnapshotHandle),

    pub retention_begin: unsafe extern "C" fn() -> RetentionGraphHandle,
    pub retention_add_edge: unsafe extern "C" fn(
        graph: RetentionGraphHandle,
        child_id: usize,
        parent_id: usize,
        parent_kind: u8,
        type_name_ptr: *const u8,
        type_name_len: usize,
    ),
    pub retention_add_root:
        unsafe extern "C" fn(graph: RetentionGraphHandle, obj_id: usize, root_kind: u8),
    pub retention_direct_referrers: unsafe extern "C" fn(
        graph: RetentionGraphHandle,
        target_id: usize,
        visitor: ProfilerRetainerVisitor,
        visitor_ctx: *mut c_void,
    ),
    pub retention_retaining_roots: unsafe extern "C" fn(
        graph: RetentionGraphHandle,
        target_id: usize,
        visitor: ProfilerRootVisitor,
        visitor_ctx: *mut c_void,
    ),
    pub retention_destroy: unsafe extern "C" fn(graph: RetentionGraphHandle),
}
unsafe impl ComponentInterface for ProfilerApi {
    const ID: InterfaceId = InterfaceId::new(0x7a34322e70726f66696c652e61706900);
    const VERSION: u32 = 4;
}

/// Build-id sentinel for pure C ABI components whose binary compatibility is
/// governed by `ComponentDescriptor.header` and `InterfaceSpec` rather than
/// same-build Rust-ABI layout.
pub const CABI_COMPONENT_BUILD_ID: [u8; 32] = *b"z42.component.cabi.v1\0\0\0\0\0\0\0\0\0\0\0";

// ── Debugger component ──────────────────────────────────────────────────────

/// Optional debugger factory. Communicates with Core strictly over pure C ABI.
pub const DEBUGGER_COMPONENT: ComponentId = ComponentId::new(0x7a34322e64656275676765722e763100);

/// Opaque debugger controller owned by Core until `DebuggerApi::controller_destroy`.
pub type DebuggerControllerHandle = *mut c_void;
/// Opaque stop handle owned by Core until `DebuggerApi::stop_destroy`.
pub type DebuggerStopHandle = *mut c_void;
/// Opaque Core-owned snapshot pointer carried through the debugger without inspection.
pub type DebugSnapshotHandle = *mut c_void;
/// Destructor callback supplied by Core to release a `DebugSnapshotHandle`.
pub type DebugSnapshotDropFn = unsafe extern "C" fn(DebugSnapshotHandle);
/// Callback invoked once per active thread ID inside `DebuggerApi::controller_threads`.
pub type DebugThreadVisitor = unsafe extern "C" fn(ctx: *mut c_void, thread_id: u64);

/// Wire encoding for stop reasons returned across `DebuggerApi` (`0` = no stop).
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DebugStopReasonCode {
    None = 0,
    Pause = 1,
    PauseAll = 2,
    Breakpoint = 3,
    Step = 4,
}

/// Wire encoding for single-step modes passed across `DebuggerApi`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DebugStepModeCode {
    Into = 0,
    Over = 1,
    Out = 2,
}

/// Execution thread identity and call-frame depth reported by Core.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DebugThreadInfo {
    pub thread_id: u64,
    pub depth: usize,
}

/// Source line at the start of a bytecode line-run (`line == 0` or `file_ptr.is_null()` means none).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DebugSourceLine {
    pub file_ptr: *const u8,
    pub file_len: usize,
    pub line: u32,
}

impl DebugSourceLine {
    pub const NONE: Self = Self {
        file_ptr: core::ptr::null(),
        file_len: 0,
        line: 0,
    };
}

/// Pure C ABI debugger vtable (zero Rust-ABI dependency on `z42` Core).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DebuggerApi {
    pub header: ApiHeader,
    pub create_backend: unsafe extern "C" fn() -> DebuggerHandle,
    pub destroy_backend: unsafe extern "C" fn(backend: DebuggerHandle),
    pub open_session:
        unsafe extern "C" fn(backend: DebuggerHandle) -> DebuggerControllerHandle,
    pub is_enabled: unsafe extern "C" fn(backend: DebuggerHandle) -> u8,
    pub stop_reason: unsafe extern "C" fn(
        backend: DebuggerHandle,
        thread: DebugThreadInfo,
        source_line: DebugSourceLine,
    ) -> u32,
    pub stopped: unsafe extern "C" fn(
        backend: DebuggerHandle,
        thread: DebugThreadInfo,
        reason: u32,
        snapshot: DebugSnapshotHandle,
        drop_snapshot: DebugSnapshotDropFn,
    ),
    pub execution_started: unsafe extern "C" fn(backend: DebuggerHandle, thread_id: u64),
    pub execution_finished: unsafe extern "C" fn(backend: DebuggerHandle, thread_id: u64),

    pub controller_destroy: unsafe extern "C" fn(controller: DebuggerControllerHandle),
    pub controller_set_breakpoints: unsafe extern "C" fn(
        controller: DebuggerControllerHandle,
        file_ptr: *const u8,
        file_len: usize,
        lines_ptr: *const u32,
        lines_len: usize,
    ),
    pub controller_request_pause: unsafe extern "C" fn(controller: DebuggerControllerHandle),
    pub controller_request_pause_all: unsafe extern "C" fn(controller: DebuggerControllerHandle),
    pub controller_wait_until_all_paused:
        unsafe extern "C" fn(controller: DebuggerControllerHandle, timeout_ns: u64) -> u8,
    pub controller_resume_all: unsafe extern "C" fn(controller: DebuggerControllerHandle),
    pub controller_threads: unsafe extern "C" fn(
        controller: DebuggerControllerHandle,
        visitor: DebugThreadVisitor,
        visitor_ctx: *mut c_void,
    ),
    pub controller_request_thread_pause:
        unsafe extern "C" fn(controller: DebuggerControllerHandle, thread_id: u64) -> u8,
    pub controller_wait_for_stop: unsafe extern "C" fn(
        controller: DebuggerControllerHandle,
        timeout_ns: u64,
    ) -> DebuggerStopHandle,

    pub stop_destroy: unsafe extern "C" fn(stop: DebuggerStopHandle),
    pub stop_snapshot: unsafe extern "C" fn(stop: DebuggerStopHandle) -> DebugSnapshotHandle,
    pub stop_reason_get: unsafe extern "C" fn(stop: DebuggerStopHandle) -> u32,
    pub stop_thread_id: unsafe extern "C" fn(stop: DebuggerStopHandle) -> u64,
    pub stop_arm_step: unsafe extern "C" fn(stop: DebuggerStopHandle, mode: u32),
}
unsafe impl ComponentInterface for DebuggerApi {
    const ID: InterfaceId = InterfaceId::new(0x7a34322e64656275672e6170692e7631);
    const VERSION: u32 = 7;
}

#[cfg(test)]
#[path = "component_tests.rs"]
mod tests;
