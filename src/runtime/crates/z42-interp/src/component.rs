//! Pure C ABI component entry point (`z42_interp_init`) exposing [`BaselineEngineApi`].

use core::ffi::c_void;

use z42_abi::component::{
    ApiHeader, BaselineEngineApi, ComponentDescriptor, ComponentInterface, ComponentStatus,
    IdSpan, InterfaceId, InterfaceRef, InterfaceSpan, InterfaceSpec, ServiceLocator,
    CABI_COMPONENT_BUILD_ID, COMPONENT_ABI_VERSION, INTERP_COMPONENT,
};
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiValue, EngineHandle, FuncHandle, InstanceHandle,
    ModuleHandle, ThreadHandle, VmHandle,
};

use crate::exec::{invoke_entry, resume_entry};
use crate::runtime::{BaselineEngine, ServiceBundle};

struct InterpInstance {
    services: ServiceBundle,
}

unsafe extern "C" fn create_vm(
    locator: *const ServiceLocator,
    vm: VmHandle,
    out: *mut InstanceHandle,
) -> ComponentStatus {
    if locator.is_null() || out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = core::ptr::null_mut() };
    let Some(services) = (unsafe { ServiceBundle::query(locator, vm) }) else {
        return ComponentStatus::UNAVAILABLE;
    };
    let inst = Box::new(InterpInstance { services });
    unsafe { *out = Box::into_raw(inst).cast::<c_void>() };
    ComponentStatus::OK
}

unsafe extern "C" fn destroy_vm(state: InstanceHandle) {
    if !state.is_null() {
        unsafe { drop(Box::from_raw(state.cast::<InterpInstance>())) };
    }
}

unsafe extern "C" fn create_engine(
    instance: InstanceHandle,
    config: *const z42_abi::component::AbiBaselineConfig,
    out_engine: *mut EngineHandle,
) -> ComponentStatus {
    if instance.is_null() || out_engine.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out_engine = core::ptr::null_mut() };
    let inst = unsafe { &*instance.cast::<InterpInstance>() };
    let fusion = if config.is_null() {
        crate::fusion::FusionKnobs::default()
    } else {
        crate::fusion::FusionKnobs::from(unsafe { *config })
    };
    let engine = Box::new(BaselineEngine::new(inst.services, fusion));
    unsafe { *out_engine = Box::into_raw(engine).cast::<c_void>() };
    ComponentStatus::OK
}

unsafe extern "C" fn destroy_engine(engine: EngineHandle) {
    if !engine.is_null() {
        unsafe { drop(Box::from_raw(engine.cast::<BaselineEngine>())) };
    }
}

unsafe extern "C" fn invoke(
    engine: EngineHandle,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    args: *const AbiCallArgs,
    mta: AbiOpaqueSpan,
    out_outcome: *mut AbiExecOutcome,
) -> ComponentStatus {
    if engine.is_null() || thread.is_null() || module.is_null() || func.is_null() || out_outcome.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let eng = unsafe { &*engine.cast::<BaselineEngine>() };
    let outcome = unsafe { invoke_entry(eng, thread, module, func, args, mta) };
    unsafe { *out_outcome = outcome };
    ComponentStatus::OK
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn resume_frame(
    engine: EngineHandle,
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    regs_ptr: *const AbiValue,
    regs_len: usize,
    frame_id: u32,
    mta: AbiOpaqueSpan,
    start_block: u32,
    start_instr: u32,
    is_throw: u8,
    thrown_val: AbiValue,
    out_outcome: *mut AbiExecOutcome,
) -> ComponentStatus {
    if engine.is_null() || thread.is_null() || module.is_null() || func.is_null() || out_outcome.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let eng = unsafe { &*engine.cast::<BaselineEngine>() };
    let regs = if regs_ptr.is_null() || regs_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(regs_ptr, regs_len) }
    };
    let outcome = unsafe {
        resume_entry(
            eng,
            thread,
            module,
            func,
            regs,
            frame_id,
            mta,
            start_block as usize,
            start_instr as usize,
            is_throw != 0,
            thrown_val,
        )
    };
    unsafe { *out_outcome = outcome };
    ComponentStatus::OK
}

static API: BaselineEngineApi = BaselineEngineApi {
    header: ApiHeader::of::<BaselineEngineApi>(BaselineEngineApi::VERSION),
    create_engine,
    destroy_engine,
    invoke,
    resume_frame,
};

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
    if id == BaselineEngineApi::ID && version == BaselineEngineApi::VERSION {
        unsafe {
            *out = InterfaceRef {
                api: &API.header,
                context: state,
            };
        }
        ComponentStatus::OK
    } else {
        ComponentStatus::UNAVAILABLE
    }
}

static INTERFACES: [InterfaceSpec; 1] = [InterfaceSpec::of::<BaselineEngineApi>()];

static DESCRIPTOR: ComponentDescriptor = ComponentDescriptor {
    header: ApiHeader::of::<ComponentDescriptor>(COMPONENT_ABI_VERSION),
    build_id: CABI_COMPONENT_BUILD_ID,
    id: INTERP_COMPONENT,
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
pub unsafe extern "C" fn z42_interp_init() -> *const ComponentDescriptor {
    &DESCRIPTOR
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_advertises_cabi_build_id_and_baseline_engine_api() {
        let desc = unsafe { &*z42_interp_init() };
        assert_eq!(desc.build_id, CABI_COMPONENT_BUILD_ID);
        assert_eq!(desc.id, INTERP_COMPONENT);
        assert_eq!(desc.interfaces.len, INTERFACES.len());
        let spec = unsafe { &*desc.interfaces.data };
        assert_eq!(spec.id, BaselineEngineApi::ID);
        assert_eq!(spec.version, BaselineEngineApi::VERSION);
    }

    #[test]
    fn query_returns_baseline_api_and_rejects_mismatched_version() {
        let mut iface = InterfaceRef::NONE;
        let status = unsafe {
            query(
                core::ptr::null_mut(),
                BaselineEngineApi::ID,
                BaselineEngineApi::VERSION,
                &mut iface,
            )
        };
        assert_eq!(status, ComponentStatus::OK);
        assert!(core::ptr::eq(iface.api, &API.header));

        let bad = unsafe {
            query(
                core::ptr::null_mut(),
                BaselineEngineApi::ID,
                BaselineEngineApi::VERSION + 1,
                &mut iface,
            )
        };
        assert_eq!(bad, ComponentStatus::UNAVAILABLE);
        assert!(iface.api.is_null());
    }

    #[test]
    fn create_engine_rejects_null_handles() {
        let mut out = core::ptr::null_mut();
        assert_eq!(
            unsafe { create_engine(core::ptr::null_mut(), core::ptr::null(), &mut out) },
            ComponentStatus::INVALID_ARGUMENT
        );
        assert_eq!(
            unsafe { create_engine(1usize as InstanceHandle, core::ptr::null(), core::ptr::null_mut()) },
            ComponentStatus::INVALID_ARGUMENT
        );
    }
}
