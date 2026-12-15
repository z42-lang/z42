//! Internal, same-build component protocol. No VM implementation or owned Rust values
//! cross this ABI. Descriptors/tables are immutable until their library is released.
//!
//! Component producers consume this same-build protocol directly:
//! ```
//! use z42::components::abi::{ComponentDescriptor, ComponentId};
//! assert_eq!(std::mem::size_of::<ComponentId>(), 16);
//! let _: Option<ComponentDescriptor> = None;
//! ```
//! The VM's capability manager is not a producer or embedding API:
//! ```compile_fail
//! use z42::components::api::execution;
//! ```
//! Protocol types are not re-exported by the ordinary host facade:
//! ```compile_fail
//! use z42::host::ComponentDescriptor;
//! let _: Option<ComponentDescriptor> = None;
//! ```
//! Static composition is not part of the ordinary host interface:
//! ```compile_fail
//! use z42::host::register_static_component;
//! ```
//! Root protocol aliases and management names are not public component contracts:
//! ```compile_fail
//! use z42::component_abi::ComponentDescriptor;
//! ```
//! ```compile_fail
//! use z42::components::ComponentOptions;
//! ```
/// Final-link composition only: register a process-lifetime factory without
/// exposing the VM's component manager through the ordinary host API.
pub use super::static_factories::{register_shared_component, register_static_component};

pub use z42_abi::component::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOsrState, AbiStr, AbiTierConfig,
    AbiTierTargetKind, AbiTryStatus, ApiHeader, BaselineEngineApi, ComponentDescriptor,
    ComponentId, ComponentInit, ComponentInterface, ComponentStatus, CreateVm, DebugSnapshotDropFn,
    DebugSnapshotHandle, DebugSourceLine, DebugStepModeCode, DebugStopReasonCode, DebugThreadInfo,
    DebugThreadVisitor, DebuggerApi, DebuggerControllerHandle, DebuggerHandle, DebuggerStopHandle,
    DestroyVm, EngineHandle, FuncHandle, HeapSnapshotHandle, IdSpan, InstanceHandle, InterfaceId,
    InterfaceRef, InterfaceSpan, InterfaceSpec, JitCompilerApi, JitCompilerHandle, ModuleHandle,
    OptimizingEngineApi, ProfilerApi, ProfilerEdgeKind, ProfilerErrorCallback, ProfilerHandle,
    ProfilerNodeKind, ProfilerRetainerKind, ProfilerRetainerVisitor, ProfilerRootKind,
    ProfilerRootVisitor, QueryInterface, RetentionGraphHandle, ServiceLocator, ThreadHandle,
    VmHandle, VmInfoService, CABI_COMPONENT_BUILD_ID, COMPONENT_ABI_VERSION, DEBUGGER_COMPONENT,
    INTERP_COMPONENT, JIT_COMPONENT, PROFILER_COMPONENT,
};
pub use z42_abi::services::{
    AbiRegBuffer, ArrayService, CodegenService, DispatchService, FrameService, ObjectService,
    PinOpKind, RefOpKind, StructService, TypeOpKind,
};

#[cfg(test)]
#[path = "abi_tests.rs"]
mod tests;
