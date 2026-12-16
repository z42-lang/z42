//! Static and dynamic pure C ABI entry for the debugger component.

use core::ptr;
use z42_abi::component::{
    ApiHeader, ComponentDescriptor, ComponentInterface, ComponentStatus, DebuggerApi, IdSpan,
    InstanceHandle, InterfaceId, AbiInterfaceRef, InterfaceSpan, InterfaceSpec, ServiceLocator, VmHandle,
    CABI_COMPONENT_BUILD_ID, COMPONENT_ABI_VERSION, Z42_COMPONENT_ID_DEBUGGER,
};

use super::session;

static API: DebuggerApi = DebuggerApi {
    header: ApiHeader::of::<DebuggerApi>(DebuggerApi::VERSION),
    create_backend: session::create_backend,
    connect_remote: session::connect_remote,
    remote_stop: session::remote_stop,
    destroy_backend: session::destroy_backend,
    controller_create: session::open_session,
    is_enabled: session::is_enabled,
    stop_reason: session::stop_reason,
    stopped: session::stopped,
    execution_started: session::execution_started,
    execution_finished: session::execution_finished,
    controller_destroy: session::controller_destroy,
    controller_set_breakpoints: session::controller_set_breakpoints,
    controller_request_pause: session::controller_request_pause,
    controller_request_pause_all: session::controller_request_pause_all,
    controller_wait_until_all_paused: session::controller_wait_until_all_paused,
    controller_resume_all: session::controller_resume_all,
    controller_threads: session::controller_threads,
    controller_request_thread_pause: session::controller_request_thread_pause,
    controller_wait_for_stop: session::controller_wait_for_stop,
    stop_destroy: session::stop_destroy,
    stop_snapshot: session::stop_snapshot,
    stop_reason_get: session::stop_reason_get,
    stop_thread_id: session::stop_thread_id,
    stop_arm_step: session::stop_arm_step,
};

unsafe extern "C" fn create(
    runtime: *const ServiceLocator,
    _vm: VmHandle,
    out: *mut InstanceHandle,
) -> ComponentStatus {
    if runtime.is_null() || out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = ptr::null_mut() };
    ComponentStatus::OK
}

unsafe extern "C" fn destroy(_state: InstanceHandle) {}

unsafe extern "C" fn query(
    _state: InstanceHandle,
    id: InterfaceId,
    version: u32,
    out: *mut AbiInterfaceRef,
) -> ComponentStatus {
    if out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = AbiInterfaceRef::NONE };
    if id != DebuggerApi::ID || version != DebuggerApi::VERSION {
        return ComponentStatus::UNAVAILABLE;
    }
    unsafe {
        *out = AbiInterfaceRef {
            api: &API.header,
            context: ptr::null_mut(),
        }
    };
    ComponentStatus::OK
}

static INTERFACES: [InterfaceSpec; 1] = [InterfaceSpec::of::<DebuggerApi>()];
static DESCRIPTOR: ComponentDescriptor = ComponentDescriptor {
    header: ApiHeader::of::<ComponentDescriptor>(COMPONENT_ABI_VERSION),
    build_id: CABI_COMPONENT_BUILD_ID,
    id: Z42_COMPONENT_ID_DEBUGGER,
    dependencies: IdSpan {
        data: ptr::null(),
        len: 0,
    },
    interfaces: InterfaceSpan {
        data: INTERFACES.as_ptr(),
        len: 1,
    },
    create_vm: Some(create),
    destroy_vm: Some(destroy),
    query_interface: Some(query),
};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_debugger_init() -> *const ComponentDescriptor {
    &DESCRIPTOR
}
