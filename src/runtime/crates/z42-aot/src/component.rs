//! Pure C ABI component entry point (`z42_aot_init`) exposing [`AotEngineApi`].

use core::ffi::c_void;

use z42_abi::component::{
    AbiAotBoundFunc, AbiInterfaceRef, AotEngineApi, AotErrorFn, ApiHeader, ComponentDescriptor,
    ComponentInterface, ComponentStatus, EngineHandle, FuncHandle, IdSpan, InstanceHandle,
    InterfaceId, InterfaceSpan, InterfaceSpec, ModuleHandle, ServiceLocator, ThreadHandle,
    VmHandle, Z42AotImageDescriptor, CABI_COMPONENT_BUILD_ID, COMPONENT_ABI_VERSION,
    Z42_COMPONENT_ID_AOT,
};
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOsrState, AbiTierTargetKind, AbiTryStatus,
};
use z42_rs::engine::native::services::ServiceBundle;

use crate::runtime::{query_aot_services, AotRuntime};

unsafe extern "C" fn create_engine(
    instance: InstanceHandle,
    _thread: ThreadHandle,
    module: ModuleHandle,
    out_engine: *mut EngineHandle,
) -> ComponentStatus {
    if instance.is_null() || module.is_null() || out_engine.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out_engine = core::ptr::null_mut() };
    let services = unsafe { *instance.cast::<ServiceBundle>() };
    let rt = AotRuntime::new(services, module);
    let raw = Box::into_raw(Box::new(rt)).cast::<c_void>();
    unsafe { *out_engine = raw };
    ComponentStatus::OK
}

unsafe extern "C" fn destroy_engine(engine: EngineHandle) {
    if !engine.is_null() {
        unsafe { drop(Box::from_raw(engine.cast::<AotRuntime>())) };
    }
}

unsafe extern "C" fn module_of(engine: EngineHandle) -> ModuleHandle {
    if engine.is_null() {
        return core::ptr::null();
    }
    unsafe { (*engine.cast::<AotRuntime>()).module }
}

unsafe extern "C" fn noop_err_cb(_ctx: *mut c_void, _ptr: *const u8, _len: usize) {}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn attach_image(
    engine: EngineHandle,
    thread: ThreadHandle,
    expected_pkg_hash: *const u8,
    desc: *const Z42AotImageDescriptor,
    bound_funcs_ptr: *const AbiAotBoundFunc,
    bound_funcs_len: usize,
    err_cb: AotErrorFn,
    err_ctx: *mut c_void,
) -> ComponentStatus {
    if engine.is_null()
        || expected_pkg_hash.is_null()
        || desc.is_null()
        || (bound_funcs_len > 0 && bound_funcs_ptr.is_null())
    {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let rt = unsafe { &*engine.cast::<AotRuntime>() };
    let hash = unsafe { &*expected_pkg_hash.cast::<[u8; 16]>() };
    let desc_ref = unsafe { &*desc };
    let bound = if bound_funcs_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(bound_funcs_ptr, bound_funcs_len) }
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        rt.attach_image(thread, hash, desc_ref, bound, err_cb, err_ctx)
    })) {
        Ok(st) => st,
        Err(_) => {
            let msg = "z42-aot panicked inside attach_image";
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                err_cb(err_ctx, msg.as_ptr(), msg.len());
            }));
            let _ = noop_err_cb;
            ComponentStatus::ERROR
        }
    }
}

unsafe extern "C" fn try_invoke_entry(
    engine: EngineHandle,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    args: *const AbiCallArgs,
    out_outcome: *mut AbiExecOutcome,
) -> AbiTryStatus {
    if engine.is_null()
        || thread.is_null()
        || module.is_null()
        || func.is_null()
        || out_outcome.is_null()
    {
        return AbiTryStatus::Fallthrough;
    }
    let rt = unsafe { &*engine.cast::<AotRuntime>() };
    let call_args = if args.is_null() {
        AbiCallArgs::values(core::ptr::null(), 0)
    } else {
        unsafe { *args }
    };
    let out = unsafe { &mut *out_outcome };
    unsafe { rt.try_invoke_entry(thread, module, func, &call_args, out) }
}

#[allow(clippy::too_many_arguments)]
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
    let rt = unsafe { &*engine.cast::<AotRuntime>() };
    let call_args = if args.is_null() {
        AbiCallArgs::values(core::ptr::null(), 0)
    } else {
        unsafe { *args }
    };
    let out = unsafe { &mut *out_outcome };
    unsafe { rt.try_invoke_tiered(thread, target_kind, site_id, func, &call_args, mta, out) }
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
    if engine.is_null()
        || thread.is_null()
        || func.is_null()
        || state.is_null()
        || out_outcome.is_null()
    {
        return AbiTryStatus::Fallthrough;
    }
    let rt = unsafe { &*engine.cast::<AotRuntime>() };
    let osr_state = unsafe { &*state };
    let out = unsafe { &mut *out_outcome };
    unsafe { rt.try_resume_frame(thread, func, resume_block, resume_instr, osr_state, out) }
}

static ENGINE_API: AotEngineApi = AotEngineApi {
    header: ApiHeader::of::<AotEngineApi>(AotEngineApi::VERSION),
    create_engine,
    destroy_engine,
    module_of,
    attach_image,
    try_invoke_entry,
    try_invoke_tiered,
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
    match unsafe { query_aot_services(locator_ref, vm) } {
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
    if id == AotEngineApi::ID && version == AotEngineApi::VERSION {
        if state.is_null() {
            return ComponentStatus::INVALID_ARGUMENT;
        }
        unsafe {
            *out = AbiInterfaceRef {
                api: &ENGINE_API.header,
                context: state,
            };
        }
        return ComponentStatus::OK;
    }
    ComponentStatus::UNAVAILABLE
}

static INTERFACES: [InterfaceSpec; 1] = [InterfaceSpec::of::<AotEngineApi>()];

static DESCRIPTOR: ComponentDescriptor = ComponentDescriptor {
    header: ApiHeader::of::<ComponentDescriptor>(COMPONENT_ABI_VERSION),
    build_id: CABI_COMPONENT_BUILD_ID,
    id: Z42_COMPONENT_ID_AOT,
    dependencies: IdSpan::EMPTY,
    interfaces: InterfaceSpan {
        data: INTERFACES.as_ptr(),
        len: INTERFACES.len(),
    },
    create_vm: Some(create_vm),
    destroy_vm: Some(destroy_vm),
    query_interface: Some(query),
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_aot_init() -> *const ComponentDescriptor {
    &DESCRIPTOR
}

#[cfg(test)]
#[path = "component_tests.rs"]
mod tests;
