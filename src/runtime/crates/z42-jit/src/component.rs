//! Pure C ABI component entry point (`z42_jit_init`) exposing [`OptimizingEngineApi`].

use core::ffi::c_void;

use z42_abi::component::{
    ApiHeader, ComponentDescriptor, ComponentInterface, ComponentStatus, EngineHandle, FuncHandle,
    IdSpan, InstanceHandle, InterfaceId, AbiInterfaceRef, InterfaceSpan, InterfaceSpec, ModuleHandle,
    OptimizingEngineApi, ServiceLocator, ThreadHandle, VmHandle, CABI_COMPONENT_BUILD_ID,
    COMPONENT_ABI_VERSION, Z42_COMPONENT_ID_JIT,
};
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOsrState, AbiTierConfig, AbiTierTargetKind,
    AbiTryStatus,
};

use crate::runtime::services::ServiceBundle;
use crate::runtime::state::JitRuntime;

unsafe extern "C" fn create_engine(
    instance: InstanceHandle,
    _thread: ThreadHandle,
    module: ModuleHandle,
    config: AbiTierConfig,
    out_engine: *mut EngineHandle,
) -> ComponentStatus {
    if instance.is_null() || module.is_null() || out_engine.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out_engine = core::ptr::null_mut() };
    let services = unsafe { *instance.cast::<ServiceBundle>() };
    match JitRuntime::new(services, module, config) {
        Ok(rt) => {
            let raw = Box::into_raw(Box::new(rt)).cast::<c_void>();
            unsafe { *out_engine = raw };
            ComponentStatus::OK
        }
        Err(_) => ComponentStatus::ERROR,
    }
}

unsafe extern "C" fn destroy_engine(engine: EngineHandle) {
    if !engine.is_null() {
        unsafe { drop(Box::from_raw(engine.cast::<JitRuntime>())) };
    }
}

unsafe extern "C" fn module_of(engine: EngineHandle) -> ModuleHandle {
    if engine.is_null() {
        return core::ptr::null();
    }
    unsafe { (*engine.cast::<JitRuntime>()).module }
}

unsafe extern "C" fn osr_threshold(engine: EngineHandle) -> u32 {
    if engine.is_null() {
        return 0;
    }
    unsafe { (*engine.cast::<JitRuntime>()).osr_threshold }
}

unsafe extern "C" fn invoke_entry(
    engine: EngineHandle,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    args: *const AbiCallArgs,
    out_outcome: *mut AbiExecOutcome,
) -> ComponentStatus {
    if engine.is_null() || thread.is_null() || module.is_null() || func.is_null() || out_outcome.is_null()
    {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    let call_args = if args.is_null() {
        AbiCallArgs::values(core::ptr::null(), 0)
    } else {
        unsafe { *args }
    };
    let outcome = unsafe { rt.invoke_entry(thread, module, func, &call_args) };
    unsafe { *out_outcome = outcome };
    ComponentStatus::OK
}

unsafe extern "C" fn try_invoke_tiered(
    engine: EngineHandle,
    thread: ThreadHandle,
    target_kind: AbiTierTargetKind,
    site_id: usize,
    func: FuncHandle,
    args: *const AbiCallArgs,
    mta: AbiOpaqueSpan,
    out_outcome: *mut AbiExecOutcome,
) -> AbiTryStatus {
    if engine.is_null() || thread.is_null() || out_outcome.is_null() {
        return AbiTryStatus::Fallthrough;
    }
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    let call_args = if args.is_null() {
        AbiCallArgs::values(core::ptr::null(), 0)
    } else {
        unsafe { *args }
    };
    let out = unsafe { &mut *out_outcome };
    unsafe { rt.try_invoke_tiered(thread, target_kind, site_id, func, &call_args, mta, out) }
}

unsafe extern "C" fn try_osr(
    engine: EngineHandle,
    thread: ThreadHandle,
    func: FuncHandle,
    header_block: usize,
    state: *const AbiOsrState,
    out_outcome: *mut AbiExecOutcome,
) -> AbiTryStatus {
    if engine.is_null() || thread.is_null() || func.is_null() || state.is_null() || out_outcome.is_null()
    {
        return AbiTryStatus::Fallthrough;
    }
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    let osr_state = unsafe { &*state };
    let out = unsafe { &mut *out_outcome };
    unsafe { rt.try_osr(thread, func, header_block, osr_state, out) }
}

unsafe extern "C" fn try_resume_frame(
    engine: EngineHandle,
    thread: ThreadHandle,
    func: FuncHandle,
    resume_block: u32,
    resume_instr: u32,
    state: *const AbiOsrState,
    out_outcome: *mut AbiExecOutcome,
) -> AbiTryStatus {
    if engine.is_null() || thread.is_null() || func.is_null() || state.is_null() || out_outcome.is_null()
    {
        return AbiTryStatus::Fallthrough;
    }
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    let osr_state = unsafe { &*state };
    let out = unsafe { &mut *out_outcome };
    unsafe { rt.try_resume_frame(thread, func, resume_block, resume_instr, osr_state, out) }
}

static API: OptimizingEngineApi = OptimizingEngineApi {
    header: ApiHeader::of::<OptimizingEngineApi>(OptimizingEngineApi::VERSION),
    create_engine,
    destroy_engine,
    module_of,
    osr_threshold,
    invoke_entry,
    try_invoke_tiered,
    try_osr,
    try_resume_frame,
};

unsafe extern "C" fn create_vm(
    locator: *const ServiceLocator,
    vm: VmHandle,
    out: *mut InstanceHandle,
) -> ComponentStatus {
    if out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = core::ptr::null_mut() };
    if locator.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let locator_ref = unsafe { &*locator };
    match unsafe { crate::runtime::services::query_jit_services(locator_ref, vm) } {
        Ok(bundle) => {
            let raw = Box::into_raw(Box::new(bundle)).cast::<c_void>();
            unsafe { *out = raw };
            ComponentStatus::OK
        }
        Err(st) => st,
    }
}

unsafe extern "C" fn destroy_vm(state: InstanceHandle) {
    if !state.is_null() {
        unsafe { drop(Box::from_raw(state.cast::<ServiceBundle>())) };
    }
}

unsafe extern "C" fn query(
    state: InstanceHandle,
    id: InterfaceId,
    version: u32,
    out: *mut AbiInterfaceRef,
) -> ComponentStatus {
    if out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = AbiInterfaceRef::NONE };
    if id != OptimizingEngineApi::ID || version != OptimizingEngineApi::VERSION {
        return ComponentStatus::UNAVAILABLE;
    }
    unsafe {
        *out = AbiInterfaceRef {
            api: &API.header,
            context: state,
        };
    }
    ComponentStatus::OK
}

static INTERFACES: [InterfaceSpec; 1] = [InterfaceSpec::of::<OptimizingEngineApi>()];

static DESCRIPTOR: ComponentDescriptor = ComponentDescriptor {
    header: ApiHeader::of::<ComponentDescriptor>(COMPONENT_ABI_VERSION),
    build_id: CABI_COMPONENT_BUILD_ID,
    id: Z42_COMPONENT_ID_JIT,
    dependencies: IdSpan::EMPTY,
    interfaces: InterfaceSpan {
        data: INTERFACES.as_ptr(),
        len: 1,
    },
    create_vm: Some(create_vm),
    destroy_vm: Some(destroy_vm),
    query_interface: Some(query),
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_jit_init() -> *const ComponentDescriptor {
    &DESCRIPTOR
}

#[cfg(test)]
#[path = "component_tests.rs"]
mod tests;
