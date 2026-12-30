use super::*;

#[test]
fn descriptor_advertises_aot_component_and_stateless_compiler_query() {
    let desc = unsafe { &*z42_aot_init() };
    assert_eq!(desc.id, Z42_COMPONENT_ID_AOT);
    assert_eq!(desc.header.abi_version, COMPONENT_ABI_VERSION);
    let query_fn = desc.query_interface.expect("query_interface");

    // Engine interface requires a live VM state handle.
    let mut out = AbiInterfaceRef::NONE;
    let st_null_engine = unsafe {
        query_fn(
            core::ptr::null_mut(),
            AotEngineApi::ID,
            AotEngineApi::VERSION,
            &mut out,
        )
    };
    assert_eq!(st_null_engine, ComponentStatus::INVALID_ARGUMENT);

    let fake_state = core::ptr::dangling_mut::<c_void>();
    let st_engine =
        unsafe { query_fn(fake_state, AotEngineApi::ID, AotEngineApi::VERSION, &mut out) };
    assert_eq!(st_engine, ComponentStatus::OK);
    assert!(!out.api.is_null());

    #[cfg(feature = "compiler")]
    {
        assert_eq!(desc.interfaces.len, 2);
        let mut comp_out = AbiInterfaceRef::NONE;
        let st_comp = unsafe {
            query_fn(
                core::ptr::null_mut(),
                AotCompilerApi::ID,
                AotCompilerApi::VERSION,
                &mut comp_out,
            )
        };
        assert_eq!(st_comp, ComponentStatus::OK);
        assert!(!comp_out.api.is_null());
    }
    #[cfg(not(feature = "compiler"))]
    {
        assert_eq!(desc.interfaces.len, 1);
    }
}
