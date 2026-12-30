//! Pure C ABI component entry point (`z42_aot_init`) exposing [`AotEngineApi`]
//! (and [`AotCompilerApi`] when built with `feature = "compiler"`).

use core::ffi::c_void;

#[cfg(feature = "compiler")]
use z42_abi::component::{AbiAotCompileUnit, AotBytesFn, AotCompilerApi};
use z42_abi::component::{
    AbiAotBoundFunc, AbiInterfaceRef, AotEngineApi, AotErrorFn, ApiHeader, ComponentDescriptor,
    ComponentInterface, ComponentStatus, EngineHandle, FuncHandle, IdSpan, InstanceHandle,
    InterfaceId, InterfaceSpan, InterfaceSpec, ModuleHandle, ServiceLocator, ThreadHandle,
    VmHandle, Z42AotImageDescriptor, CABI_COMPONENT_BUILD_ID, COMPONENT_ABI_VERSION,
    Z42_COMPONENT_ID_AOT,
};
#[cfg(feature = "compiler")]
use z42_abi::types::AbiStr;
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOsrState, AbiTierTargetKind, AbiTryStatus,
};
use z42_codegen::services::ServiceBundle;
#[cfg(feature = "compiler")]
use z42_rs::engine::layout::VmLayout;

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

#[cfg(feature = "compiler")]
unsafe fn abi_str_to_utf8<'a>(s: AbiStr) -> Result<&'a str, &'static str> {
    if s.len == 0 {
        return Ok("");
    }
    if s.ptr.is_null() {
        return Err("null AbiStr pointer with non-zero length");
    }
    let bytes = unsafe { core::slice::from_raw_parts(s.ptr, s.len) };
    core::str::from_utf8(bytes).map_err(|_| "invalid UTF-8 in AbiStr")
}

#[cfg(feature = "compiler")]
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn compile_object(
    target: AbiStr,
    pkg_name: AbiStr,
    pkg_symbol_slug: AbiStr,
    export_generic_symbol: u8,
    pkg_hash: *const u8,
    layout_ptr: *const c_void,
    units_ptr: *const AbiAotCompileUnit,
    units_len: usize,
    out_cb: AotBytesFn,
    out_ctx: *mut c_void,
    err_cb: AotErrorFn,
    err_ctx: *mut c_void,
) -> ComponentStatus {
    if pkg_hash.is_null() || layout_ptr.is_null() || (units_len > 0 && units_ptr.is_null()) {
        let msg = "compile_object received null pkg_hash, layout_ptr, or units_ptr";
        unsafe { err_cb(err_ctx, msg.as_ptr(), msg.len()) };
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let target_str = match unsafe { abi_str_to_utf8(target) } {
        Ok(s) => s,
        Err(msg) => {
            unsafe { err_cb(err_ctx, msg.as_ptr(), msg.len()) };
            return ComponentStatus::INVALID_ARGUMENT;
        }
    };
    let pkg_name_str = match unsafe { abi_str_to_utf8(pkg_name) } {
        Ok(s) => s,
        Err(msg) => {
            unsafe { err_cb(err_ctx, msg.as_ptr(), msg.len()) };
            return ComponentStatus::INVALID_ARGUMENT;
        }
    };
    let slug_str = match unsafe { abi_str_to_utf8(pkg_symbol_slug) } {
        Ok(s) => s,
        Err(msg) => {
            unsafe { err_cb(err_ctx, msg.as_ptr(), msg.len()) };
            return ComponentStatus::INVALID_ARGUMENT;
        }
    };
    let hash = unsafe { &*pkg_hash.cast::<[u8; 16]>() };
    let layout = unsafe { &*layout_ptr.cast::<VmLayout>() };
    let units = if units_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(units_ptr, units_len) }
    };

    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        crate::offline::compile_object_bytes(
            target_str,
            pkg_name_str,
            slug_str,
            export_generic_symbol != 0,
            hash,
            layout,
            units,
        )
    })) {
        Ok(Ok(bytes)) => {
            unsafe { out_cb(out_ctx, bytes.as_ptr(), bytes.len()) };
            ComponentStatus::OK
        }
        Ok(Err(msg)) => {
            unsafe { err_cb(err_ctx, msg.as_ptr(), msg.len()) };
            ComponentStatus::ERROR
        }
        Err(_) => {
            let msg = "z42-aot panicked inside compile_object";
            unsafe { err_cb(err_ctx, msg.as_ptr(), msg.len()) };
            ComponentStatus::ERROR
        }
    }
}

#[cfg(feature = "compiler")]
static COMPILER_API: AotCompilerApi = AotCompilerApi {
    header: ApiHeader::of::<AotCompilerApi>(AotCompilerApi::VERSION),
    compile_object,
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
    #[cfg(feature = "compiler")]
    if id == AotCompilerApi::ID && version == AotCompilerApi::VERSION {
        unsafe {
            *out = AbiInterfaceRef {
                api: &COMPILER_API.header,
                context: core::ptr::null_mut(),
            };
        }
        return ComponentStatus::OK;
    }
    ComponentStatus::UNAVAILABLE
}

#[cfg(not(feature = "compiler"))]
static INTERFACES: [InterfaceSpec; 1] = [InterfaceSpec::of::<AotEngineApi>()];

#[cfg(feature = "compiler")]
static INTERFACES: [InterfaceSpec; 2] = [
    InterfaceSpec::of::<AotEngineApi>(),
    InterfaceSpec::of::<AotCompilerApi>(),
];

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
