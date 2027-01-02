//! Pure C ABI component entry point (`z42_jit_init`) exposing [`OptimizingEngineApi`]
//! (and [`AotCompilerApi`] when built with `feature = "aot-compiler"` on SDK hosts).

use core::ffi::c_void;

#[cfg(feature = "aot-compiler")]
use z42_abi::component::{AbiAotCompileUnit, AotBytesFn, AotCompilerApi, AotErrorFn};
use z42_abi::component::{
    AbiInterfaceRef, ApiHeader, ComponentDescriptor, ComponentInterface, ComponentStatus,
    EngineHandle, FuncHandle, IdSpan, InstanceHandle, InterfaceId, InterfaceSpan, InterfaceSpec,
    ModuleHandle, OptimizingEngineApi, ServiceLocator, ThreadHandle, VmHandle,
    CABI_COMPONENT_BUILD_ID, COMPONENT_ABI_VERSION, Z42_COMPONENT_ID_JIT,
};
#[cfg(feature = "aot-compiler")]
use z42_abi::types::AbiStr;
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOsrState, AbiTierConfig, AbiTierTargetKind,
    AbiTryStatus,
};
#[cfg(feature = "aot-compiler")]
use z42_rs::engine::layout::VmLayout;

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

#[cfg(feature = "aot-compiler")]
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

#[cfg(feature = "aot-compiler")]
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
        crate::aot_compiler::compile_object_bytes(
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
            let msg = "z42-jit panicked inside compile_object";
            unsafe { err_cb(err_ctx, msg.as_ptr(), msg.len()) };
            ComponentStatus::ERROR
        }
    }
}

#[cfg(feature = "aot-compiler")]
static COMPILER_API: AotCompilerApi = AotCompilerApi {
    header: ApiHeader::of::<AotCompilerApi>(AotCompilerApi::VERSION),
    compile_object,
};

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
    if id == OptimizingEngineApi::ID && version == OptimizingEngineApi::VERSION {
        unsafe {
            *out = AbiInterfaceRef {
                api: &API.header,
                context: state,
            };
        }
        return ComponentStatus::OK;
    }
    #[cfg(feature = "aot-compiler")]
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

#[cfg(not(feature = "aot-compiler"))]
static INTERFACES: [InterfaceSpec; 1] = [InterfaceSpec::of::<OptimizingEngineApi>()];

#[cfg(feature = "aot-compiler")]
static INTERFACES: [InterfaceSpec; 2] = [
    InterfaceSpec::of::<OptimizingEngineApi>(),
    InterfaceSpec::of::<AotCompilerApi>(),
];

static DESCRIPTOR: ComponentDescriptor = ComponentDescriptor {
    header: ApiHeader::of::<ComponentDescriptor>(COMPONENT_ABI_VERSION),
    build_id: CABI_COMPONENT_BUILD_ID,
    id: Z42_COMPONENT_ID_JIT,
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
pub unsafe extern "C" fn z42_jit_init() -> *const ComponentDescriptor {
    &DESCRIPTOR
}

#[cfg(test)]
#[path = "component_tests.rs"]
mod tests;
