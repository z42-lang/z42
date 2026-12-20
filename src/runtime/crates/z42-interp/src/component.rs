//! Pure C ABI component entry point (`z42_interp_init`) exposing [`BaselineEngineApi`].

use core::ffi::c_void;

use z42_abi::component::{
    ApiHeader, BaselineEngineApi, ComponentDescriptor, ComponentInterface, ComponentStatus,
    IdSpan, InterfaceId, AbiInterfaceRef, InterfaceSpan, InterfaceSpec, ServiceLocator,
    CABI_COMPONENT_BUILD_ID, COMPONENT_ABI_VERSION, Z42_COMPONENT_ID_INTERP,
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
    refs: *const z42_abi::types::AbiRefWriteback,
    refs_len: usize,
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
    let refs = if refs_len == 0 {
        &[]
    } else if refs.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    } else {
        unsafe { core::slice::from_raw_parts(refs, refs_len) }
    };
    let outcome = unsafe {
        resume_entry(
            eng,
            thread,
            module,
            func,
            regs,
            refs,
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

unsafe extern "C" fn reclaim_plans(
    engine: EngineHandle,
    ir_ids_ptr: *const u64,
    ir_ids_len: usize,
) -> usize {
    if engine.is_null() || ir_ids_ptr.is_null() || ir_ids_len == 0 {
        return 0;
    }
    let eng = unsafe { &*engine.cast::<BaselineEngine>() };
    let ir_ids = unsafe { core::slice::from_raw_parts(ir_ids_ptr, ir_ids_len) };
    unsafe { eng.reclaim_plans(ir_ids) }
}

static API: BaselineEngineApi = BaselineEngineApi {
    header: ApiHeader::of::<BaselineEngineApi>(BaselineEngineApi::VERSION),
    create_engine,
    destroy_engine,
    invoke,
    resume_frame,
    reclaim_plans,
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
    if id == BaselineEngineApi::ID && version == BaselineEngineApi::VERSION {
        unsafe {
            *out = AbiInterfaceRef {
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
    id: Z42_COMPONENT_ID_INTERP,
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
#[path = "component_tests.rs"]
mod tests;
