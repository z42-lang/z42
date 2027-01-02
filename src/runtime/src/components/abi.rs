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
pub use super::aot::{clear_static_aot_images, register_static_aot_image};
pub use super::static_factories::{register_shared_component, register_static_component};

pub use z42_abi::component::{
    AbiAotBoundFunc, AbiAotCompileUnit, AbiCallArgs, AbiExecOutcome, AbiInterfaceRef,
    AbiOpaqueSpan, AbiOsrState, AbiStr, AbiTierConfig, AbiTierTargetKind, AbiTryStatus,
    AotBytesFn, AotCompilerApi, AotEngineApi, AotErrorFn, ApiHeader, BaselineEngineApi,
    ComponentDescriptor, ComponentId, ComponentInitFn, ComponentInterface, ComponentStatus,
    CreateVmFn, DebugSnapshotDropFn, DebugSnapshotHandle, DebugSourceLine, DebugStepModeCode,
    DebugStopReasonCode, DebugThreadFn, DebugThreadInfo, DebuggerApi, DebuggerControllerHandle,
    DebuggerHandle, DebuggerStopHandle, DestroyVmFn, EngineHandle, FuncHandle, HeapSnapshotHandle,
    IdSpan, InstanceHandle, InterfaceId, InterfaceSpan, InterfaceSpec, ModuleHandle,
    OptimizingEngineApi, ProfilerApi, ProfilerEdgeKind, ProfilerErrorFn, ProfilerHandle,
    ProfilerNodeKind, ProfilerRetainerFn, ProfilerRetainerKind, ProfilerRootFn, ProfilerRootKind,
    QueryInterfaceFn, RetentionGraphHandle, ServiceLocator, ThreadHandle, VmHandle, VmInfoService,
    Z42AotFuncEntry, Z42AotImageDescriptor, Z42AotSuspendSite, CABI_COMPONENT_BUILD_ID,
    COMPONENT_ABI_VERSION, Z42_AOT_IMAGE_ABI_VERSION, Z42_AOT_IMAGE_MAGIC, Z42_COMPONENT_ID_AOT,
    Z42_COMPONENT_ID_DEBUGGER, Z42_COMPONENT_ID_INTERP, Z42_COMPONENT_ID_JIT,
    Z42_COMPONENT_ID_PROFILER,
};
pub use z42_rs::engine::services::{
    AbiRegBuffer, ArrayService, CodegenService, DispatchService, FrameService, ObjectService,
    PinOpKind, RefOpKind, StructService, TypeOpKind,
};

#[cfg(test)]
#[path = "abi_tests.rs"]
mod tests;
