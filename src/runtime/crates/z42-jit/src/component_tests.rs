use super::*;

#[test]
fn descriptor_advertises_cabi_build_id_and_optimizing_engine_api() {
    let desc = unsafe { &*z42_jit_init() };
    assert_eq!(desc.build_id, CABI_COMPONENT_BUILD_ID);
    assert_eq!(desc.id, Z42_COMPONENT_ID_JIT);
    #[cfg(feature = "aot-compiler")]
    {
        assert_eq!(desc.interfaces.len, 2);
        let aot_iface = unsafe { *desc.interfaces.data.add(1) };
        assert_eq!(aot_iface.id, AotCompilerApi::ID);
        assert_eq!(aot_iface.version, AotCompilerApi::VERSION);
        let mut comp_out = AbiInterfaceRef::NONE;
        let st_comp = unsafe {
            query(
                core::ptr::null_mut(),
                AotCompilerApi::ID,
                AotCompilerApi::VERSION,
                &mut comp_out,
            )
        };
        assert_eq!(st_comp, ComponentStatus::OK);
        assert!(!comp_out.api.is_null());
    }
    #[cfg(not(feature = "aot-compiler"))]
    {
        assert_eq!(desc.interfaces.len, 1);
    }
    let iface = unsafe { *desc.interfaces.data };
    assert_eq!(iface.id, OptimizingEngineApi::ID);
    assert_eq!(iface.version, OptimizingEngineApi::VERSION);
}

#[test]
fn query_returns_optimizing_engine_api_and_rejects_mismatched_version() {
    let mut iface = AbiInterfaceRef::NONE;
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
    use z42_rs::engine::services::CodegenService;
    let mut state = core::ptr::dangling_mut();
    let st = unsafe { create_vm(core::ptr::null(), core::ptr::null_mut(), &mut state) };
    assert_eq!(st, ComponentStatus::INVALID_ARGUMENT);
    assert!(state.is_null());

    unsafe extern "C" fn get(
        vm: VmHandle, id: InterfaceId, version: u32, out: *mut AbiInterfaceRef,
    ) -> ComponentStatus {
        if id != CodegenService::ID || version != CodegenService::VERSION {
            return ComponentStatus::ERROR;
        }
        unsafe { (*out).api = vm.cast(); }
        ComponentStatus::OK
    }
    unsafe extern "C" fn peer(
        _: VmHandle, _: z42_abi::component::ComponentId, _: InterfaceId, _: u32, _: *mut AbiInterfaceRef,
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
