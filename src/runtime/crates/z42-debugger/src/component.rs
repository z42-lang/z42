//! Static and dynamic entry for the same debugger implementation.

use core::ffi::c_void;
use core::ptr;
use z42::components::abi::*;
use z42::components::bridge::{core_identity, VmContext, CORE_ABI};

unsafe extern "C" fn identity() -> ExecutionIdentity {
    ExecutionIdentity {
        image: core_identity(),
        abi: CORE_ABI,
    }
}

unsafe extern "C" fn attach(vm: *const c_void) -> ComponentStatus {
    if vm.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    let result = std::panic::catch_unwind(|| {
        // The Core validates the descriptor and retains its code before attach.
        let ctx = unsafe { &*vm.cast::<VmContext>() };
        unsafe { super::session::install(ctx) }
    });
    match result {
        Ok(Ok(())) => ComponentStatus::OK,
        _ => ComponentStatus::ERROR,
    }
}

static API: DebuggerApi = DebuggerApi {
    header: ApiHeader::of::<DebuggerApi>(DebuggerApi::VERSION),
    core_identity: identity,
    attach,
};

unsafe extern "C" fn create(
    runtime: *const RuntimeApi,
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
    out: *mut InterfaceRef,
) -> ComponentStatus {
    if out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = InterfaceRef::NONE };
    if id != DebuggerApi::ID || version != DebuggerApi::VERSION {
        return ComponentStatus::UNAVAILABLE;
    }
    unsafe {
        *out = InterfaceRef {
            api: &API.header,
            context: ptr::null_mut(),
        }
    };
    ComponentStatus::OK
}

static INTERFACES: [InterfaceSpec; 1] = [InterfaceSpec::of::<DebuggerApi>()];
static DESCRIPTOR: ComponentDescriptor = ComponentDescriptor {
    header: ApiHeader::of::<ComponentDescriptor>(COMPONENT_ABI_VERSION),
    build_id: COMPONENT_BUILD_ID,
    id: DEBUGGER_COMPONENT,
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
