use super::*;

#[test]
fn descriptor_advertises_cabi_build_id_and_baseline_engine_api() {
    let desc = unsafe { &*z42_interp_init() };
    assert_eq!(desc.build_id, CABI_COMPONENT_BUILD_ID);
    assert_eq!(desc.id, Z42_COMPONENT_ID_INTERP);
    assert_eq!(desc.interfaces.len, INTERFACES.len());
    let spec = unsafe { &*desc.interfaces.data };
    assert_eq!(spec.id, BaselineEngineApi::ID);
    assert_eq!(spec.version, BaselineEngineApi::VERSION);
}

#[test]
fn query_returns_baseline_api_and_rejects_mismatched_version() {
    let mut iface = AbiInterfaceRef::NONE;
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
