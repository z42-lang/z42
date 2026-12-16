//! Pure C ABI component entry point (`z42_jit_init`) exposing [`OptimizingEngineApi`].

use core::ffi::c_void;

use z42_abi::component::{
    ApiHeader, ComponentDescriptor, ComponentInterface, ComponentStatus, EngineHandle, FuncHandle,
    IdSpan, InstanceHandle, InterfaceId, InterfaceRef, InterfaceSpan, InterfaceSpec, ModuleHandle,
    OptimizingEngineApi, ServiceLocator, ThreadHandle, VmHandle, CABI_COMPONENT_BUILD_ID,
    COMPONENT_ABI_VERSION, JIT_COMPONENT,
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
    match unsafe { ServiceBundle::query_from(locator_ref, vm) } {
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
    out: *mut InterfaceRef,
) -> ComponentStatus {
    if out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = InterfaceRef::NONE };
    if id != OptimizingEngineApi::ID || version != OptimizingEngineApi::VERSION {
        return ComponentStatus::UNAVAILABLE;
    }
    unsafe {
        *out = InterfaceRef {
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
    id: JIT_COMPONENT,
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
mod tests {
    use super::*;

    #[test]
    fn descriptor_advertises_cabi_build_id_and_optimizing_engine_api() {
        let desc = unsafe { &*z42_jit_init() };
        assert_eq!(desc.build_id, CABI_COMPONENT_BUILD_ID);
        assert_eq!(desc.id, JIT_COMPONENT);
        assert_eq!(desc.interfaces.len, 1);
        let iface = unsafe { *desc.interfaces.data };
        assert_eq!(iface.id, OptimizingEngineApi::ID);
        assert_eq!(iface.version, OptimizingEngineApi::VERSION);
    }

    #[test]
    fn query_returns_optimizing_engine_api_and_rejects_mismatched_version() {
        let mut iface = InterfaceRef::NONE;
        let st = unsafe {
            query(
                core::ptr::null_mut(),
                OptimizingEngineApi::ID,
                OptimizingEngineApi::VERSION,
                &mut iface,
            )
        };
        assert_eq!(st, ComponentStatus::OK);
        assert!(!iface.api.is_null());

        for version in [0, OptimizingEngineApi::VERSION + 1] {
            let st_bad = unsafe {
                query(
                    core::ptr::null_mut(),
                    OptimizingEngineApi::ID,
                    version,
                    &mut iface,
                )
            };
            assert_eq!(st_bad, ComponentStatus::UNAVAILABLE);
            assert!(iface.api.is_null());
        }
    }

    #[test]
    fn create_engine_rejects_null_handles() {
        let mut handle: EngineHandle = core::ptr::null_mut();
        let cfg = AbiTierConfig {
            threshold: 2,
            osr_threshold: 1000,
            interp_tierup: 0,
            profile: 0,
            debug_promote: 0,
            _pad: [0; 2],
        };
        let st = unsafe {
            create_engine(
                core::ptr::null_mut(),
                core::ptr::null(),
                core::ptr::null(),
                cfg,
                &mut handle,
            )
        };
        assert_eq!(st, ComponentStatus::INVALID_ARGUMENT);
    }

    #[test]
    fn vm_rejects_wrong_or_truncated_codegen_table_before_binding() {
        use z42_abi::services::CodegenService;
        let mut state = core::ptr::dangling_mut();
        let st = unsafe { create_vm(core::ptr::null(), core::ptr::null_mut(), &mut state) };
        assert_eq!(st, ComponentStatus::INVALID_ARGUMENT);
        assert!(state.is_null());

        unsafe extern "C" fn get(
            vm: VmHandle, id: InterfaceId, version: u32, out: *mut InterfaceRef,
        ) -> ComponentStatus {
            if id != CodegenService::ID || version != CodegenService::VERSION {
                return ComponentStatus::ERROR;
            }
            unsafe { (*out).api = vm.cast(); }
            ComponentStatus::OK
        }
        unsafe extern "C" fn peer(
            _: VmHandle, _: z42_abi::component::ComponentId, _: InterfaceId, _: u32, _: *mut InterfaceRef,
        ) -> ComponentStatus { ComponentStatus::UNAVAILABLE }
        let locator = ServiceLocator {
            header: ApiHeader::of::<ServiceLocator>(COMPONENT_ABI_VERSION),
            get_service: get, query_component: peer,
        };
        for mut header in [
            ApiHeader::of::<CodegenService>(CodegenService::VERSION + 1),
            ApiHeader::of::<ApiHeader>(CodegenService::VERSION),
        ] {
            let mut state = core::ptr::dangling_mut();
            let status = unsafe { create_vm(&locator, core::ptr::from_mut(&mut header).cast(), &mut state) };
            assert_eq!(status, ComponentStatus::UNAVAILABLE);
            assert!(state.is_null());
        }
    }
}
