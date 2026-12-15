//! Synchronous block dispatch for dynamic and statically registered providers. No Rust value crosses the ABI.
use core::ffi::c_void;
use z42_abi::component::{
    ApiHeader, ComponentDescriptor, ComponentInterface, ComponentStatus, IdSpan, InstanceHandle,
    InterfaceId, InterfaceRef, InterfaceSpan, InterfaceSpec, InterpBlock, InterpreterApi, InterpreterSlices,
    ServiceLocator, VmHandle, CABI_COMPONENT_BUILD_ID, COMPONENT_ABI_VERSION, INTERP_COMPONENT, INTERP_STOP,
};

unsafe extern "C" fn execute(state: *mut c_void, block: usize, offset: usize, step: InterpBlock) {
    super::dispatch(block, offset, |pc, start| {
        // SAFETY: the activation and step belong to this synchronous call.
        match unsafe { step(state, pc, start) } {
            INTERP_STOP => Err(()),
            next => Ok(next),
        }
    })
}

static SLICES: InterpreterSlices = InterpreterSlices {
    header: ApiHeader::of::<InterpreterSlices>(InterpreterSlices::VERSION),
};

static API: InterpreterApi = InterpreterApi {
    header: ApiHeader::of::<InterpreterApi>(InterpreterApi::VERSION),
    execute,
};

unsafe extern "C" fn create_vm(
    runtime: *const ServiceLocator,
    _vm: VmHandle,
    out: *mut InstanceHandle,
) -> ComponentStatus {
    if runtime.is_null() || out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = core::ptr::null_mut(); }
    ComponentStatus::OK
}

unsafe extern "C" fn destroy_vm(_state: InstanceHandle) {}

unsafe extern "C" fn query(
    _state: InstanceHandle,
    id: InterfaceId,
    version: u32,
    out: *mut InterfaceRef,
) -> ComponentStatus {
    if out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = InterfaceRef::NONE; }
    let header = match (id, version) {
        (InterpreterApi::ID, InterpreterApi::VERSION) => &API.header,
        (InterpreterSlices::ID, InterpreterSlices::VERSION) => &SLICES.header,
        _ => return ComponentStatus::UNAVAILABLE,
    };
    unsafe {
        *out = InterfaceRef {
            api: header,
            context: core::ptr::null_mut(),
        };
    }
    ComponentStatus::OK
}

static INTERFACES: [InterfaceSpec; 2] = [
    InterfaceSpec::of::<InterpreterApi>(),
    InterfaceSpec::of::<InterpreterSlices>(),
];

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
    fn slices_are_negotiated_separately_from_single_block_execution() {
        assert_eq!(DESCRIPTOR.interfaces.len, INTERFACES.len());
        let mut iface = InterfaceRef::NONE;
        let status = unsafe { query(core::ptr::null_mut(), InterpreterSlices::ID, InterpreterSlices::VERSION, &mut iface) };
        assert_eq!(status, ComponentStatus::OK);
        assert!(core::ptr::eq(iface.api, &SLICES.header));
        let status = unsafe { query(core::ptr::null_mut(), InterpreterSlices::ID, InterpreterSlices::VERSION + 1, &mut iface) };
        assert_eq!(status, ComponentStatus::UNAVAILABLE);
        assert!(iface.api.is_null());
    }

    #[test]
    fn reject_wrong_version_and_resume_only_once() {
        let mut iface = InterfaceRef::NONE;
        let status = unsafe { query(core::ptr::null_mut(), InterpreterApi::ID, InterpreterApi::VERSION + 1, &mut iface) };
        assert_eq!(status, ComponentStatus::UNAVAILABLE);
        assert!(iface.api.is_null());
        unsafe extern "C" fn step(state: *mut c_void, pc: usize, start: usize) -> usize {
            let trace = unsafe { &mut *state.cast::<Vec<(usize, usize)>>() };
            trace.push((pc, start));
            match trace.len() { 1 => 7, 2 => 3, _ => INTERP_STOP }
        }
        let mut trace = Vec::<(usize, usize)>::new();
        unsafe { (API.execute)((&mut trace as *mut Vec<_>).cast(), 3, 4, step) };
        assert_eq!(trace, [(3, 4), (7, 0), (3, 0)]);
    }
}
