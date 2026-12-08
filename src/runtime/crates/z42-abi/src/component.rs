//! Component protocol C ABI: stable `#[repr(C)]` descriptors, headers, IDs, and
//! capability tables shared by Core and independent Tier 2 components.
//!
//! No owned Rust values or VM internals cross this ABI. Descriptors and tables
//! remain immutable for the lifetime of the library that exports them.

use core::ffi::c_void;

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

pub type VmHandle = *mut c_void;
pub type InstanceHandle = *mut c_void;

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

/// Services live until every instance receiving this table has been destroyed.
/// Production components resolve dependencies through the descriptor's
/// dependency closure (owned by the management layer); by-ID queries are an
/// internal test-build facility and return UNAVAILABLE otherwise.
#[repr(C)]
pub struct RuntimeApi {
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

/// Core-owned, immutable identity service. The supplied handle is borrowed, not owned.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VmInfoApi {
    pub header: ApiHeader,
    pub vm_id: unsafe extern "C" fn(VmHandle, *mut u64) -> ComponentStatus,
}
unsafe impl ComponentInterface for VmInfoApi {
    const ID: InterfaceId = InterfaceId::new(1);
    const VERSION: u32 = 1;
}

pub type ComponentInit = unsafe extern "C" fn() -> *const ComponentDescriptor;
pub type CreateVm =
    unsafe extern "C" fn(*const RuntimeApi, VmHandle, *mut InstanceHandle) -> ComponentStatus;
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

pub const INTERP_COMPONENT: ComponentId = ComponentId::new(0x7a34322e696e746572702e7631000000);
pub const JIT_COMPONENT: ComponentId = ComponentId::new(0x7a34322e6a69742e7631000000000000);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ExecutionConfig {
    pub threshold: u32,
    pub osr_threshold: u32,
    pub interp_tierup: u32,
    pub profile: u32,
    pub debug_promote: u32,
}

/// Layout and build-configuration stamp copied from the core metadata used to
/// compile a same-build backend. Image address alone cannot detect a differently
/// configured consumer that happens to resolve the same shared-library file.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionCoreAbi {
    pub flags: u64,
    pub layouts: [usize; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExecutionIdentity {
    pub image: *const c_void,
    pub abi: ExecutionCoreAbi,
}

/// The host checks core_identity before lending the VM to attach. Attach registers
/// the advertised backend without executing managed code. Persistent execution
/// state is created inside the shared runtime core.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExecutionApi {
    pub header: ApiHeader,
    pub core_identity: unsafe extern "C" fn() -> ExecutionIdentity,
    pub attach: unsafe extern "C" fn(*const c_void, *const ExecutionConfig) -> ComponentStatus,
}
unsafe impl ComponentInterface for ExecutionApi {
    const ID: InterfaceId = InterfaceId::new(0x7a34322e657865632e76310000000000);
    const VERSION: u32 = 1;
}

/// Optional diagnostics implementation. Attach borrows the VM only for registration.
pub const PROFILER_COMPONENT: ComponentId = ComponentId::new(0x7a34322e70726f66696c65722e763100);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ProfilerApi {
    pub header: ApiHeader,
    pub core_identity: unsafe extern "C" fn() -> ExecutionIdentity,
    pub attach: unsafe extern "C" fn(*const c_void, u32, u32) -> ComponentStatus,
}
unsafe impl ComponentInterface for ProfilerApi {
    const ID: InterfaceId = InterfaceId::new(0x7a34322e70726f66696c652e61706900);
    // The Rust backend captures an owned snapshot during the pause.
    const VERSION: u32 = 3;
}

/// Build-id sentinel for pure C ABI components whose binary compatibility is
/// governed by `ComponentDescriptor.header` and `InterfaceSpec` rather than
/// same-build Rust-ABI layout.
pub const CABI_COMPONENT_BUILD_ID: [u8; 32] = *b"z42.component.cabi.v1\0\0\0\0\0\0\0\0\0\0\0";

/// Optional debugger factory. Communicates with Core strictly over pure C ABI.
pub const DEBUGGER_COMPONENT: ComponentId = ComponentId::new(0x7a34322e64656275676765722e763100);

/// Opaque debugger backend owned by Core until `DebuggerApi::destroy_backend`.
pub type DebuggerBackendHandle = *mut c_void;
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
    pub create_backend: unsafe extern "C" fn() -> DebuggerBackendHandle,
    pub destroy_backend: unsafe extern "C" fn(backend: DebuggerBackendHandle),
    pub open_session:
        unsafe extern "C" fn(backend: DebuggerBackendHandle) -> DebuggerControllerHandle,
    pub is_enabled: unsafe extern "C" fn(backend: DebuggerBackendHandle) -> u8,
    pub stop_reason: unsafe extern "C" fn(
        backend: DebuggerBackendHandle,
        thread: DebugThreadInfo,
        source_line: DebugSourceLine,
    ) -> u32,
    pub stopped: unsafe extern "C" fn(
        backend: DebuggerBackendHandle,
        thread: DebugThreadInfo,
        reason: u32,
        snapshot: DebugSnapshotHandle,
        drop_snapshot: DebugSnapshotDropFn,
    ),
    pub execution_started: unsafe extern "C" fn(backend: DebuggerBackendHandle, thread_id: u64),
    pub execution_finished: unsafe extern "C" fn(backend: DebuggerBackendHandle, thread_id: u64),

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
