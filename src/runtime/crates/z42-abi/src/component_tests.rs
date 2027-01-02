use super::*;

#[test]
fn component_wire_headers_and_ids_have_fixed_shapes() {
    assert_eq!(core::mem::size_of::<ComponentId>(), 16);
    assert_eq!(core::mem::size_of::<InterfaceId>(), 16);
    assert_eq!(core::mem::size_of::<ComponentStatus>(), 4);
    assert_eq!(core::mem::size_of::<ApiHeader>(), 8);
    assert_eq!(core::mem::offset_of!(ComponentDescriptor, header), 0);
    assert_eq!(core::mem::offset_of!(ServiceLocator, header), 0);
    assert_eq!(core::mem::offset_of!(VmInfoService, header), 0);
    assert_eq!(core::mem::offset_of!(BaselineEngineApi, header), 0);
    assert_eq!(core::mem::offset_of!(OptimizingEngineApi, header), 0);
    assert_eq!(core::mem::offset_of!(AotEngineApi, header), 0);
    assert_eq!(core::mem::offset_of!(AotCompilerApi, header), 0);
    assert_eq!(core::mem::offset_of!(ProfilerApi, header), 0);
    assert_eq!(core::mem::offset_of!(DebuggerApi, header), 0);
    assert_eq!(core::mem::offset_of!(Z42AotImageDescriptor, magic), 0);
    assert_eq!(core::mem::offset_of!(Z42AotImageDescriptor, abi_version), 4);
    assert_eq!(Z42_AOT_IMAGE_MAGIC, *b"ZAOT");
    assert_eq!(
        InterfaceSpec::of::<VmInfoService>().size as usize,
        core::mem::size_of::<VmInfoService>()
    );
    assert_eq!(
        InterfaceSpec::of::<BaselineEngineApi>().size as usize,
        core::mem::size_of::<BaselineEngineApi>()
    );
    assert_eq!(
        InterfaceSpec::of::<OptimizingEngineApi>().size as usize,
        core::mem::size_of::<OptimizingEngineApi>()
    );
    assert_eq!(
        InterfaceSpec::of::<AotEngineApi>().size as usize,
        core::mem::size_of::<AotEngineApi>()
    );
    assert_eq!(
        InterfaceSpec::of::<AotCompilerApi>().size as usize,
        core::mem::size_of::<AotCompilerApi>()
    );
    assert_eq!(
        InterfaceSpec::of::<DebuggerApi>().size as usize,
        core::mem::size_of::<DebuggerApi>()
    );
    assert_eq!(
        InterfaceSpec::of::<ProfilerApi>().size as usize,
        core::mem::size_of::<ProfilerApi>()
    );
    assert_eq!(core::mem::size_of::<ProfilerNodeKind>(), 1);
    assert_eq!(core::mem::size_of::<ProfilerEdgeKind>(), 1);
    assert_eq!(core::mem::size_of::<ProfilerRetainerKind>(), 1);
    assert_eq!(core::mem::size_of::<ProfilerRootKind>(), 1);
    assert_eq!(core::mem::size_of::<DebugStopReasonCode>(), 4);
    assert_eq!(core::mem::size_of::<DebugStepModeCode>(), 4);
    assert_eq!(DebugSourceLine::NONE.line, 0);
    assert!(DebugSourceLine::NONE.file_ptr.is_null());
    assert_ne!(CABI_COMPONENT_BUILD_ID, [0u8; 32]);
    assert_eq!(ComponentId::new(1).0[15], 1);
    assert_ne!(ComponentStatus(u32::MAX), ComponentStatus::OK);
    assert_ne!(ComponentStatus::THROWN, ComponentStatus::OK);
    assert_ne!(ComponentStatus::SUSPENDED, ComponentStatus::THROWN);
}

#[test]
fn all_component_and_interface_ids_are_uniform_ascii_v1() {
    let assert_v1 = |bytes: [u8; 16]| {
        let len = bytes.iter().position(|&b| b == 0).unwrap_or(16);
        assert!(bytes[len..].iter().all(|&b| b == 0), "non-zero trailing padding: {bytes:?}");
        let s = core::str::from_utf8(&bytes[..len]).expect("ASCII tag");
        assert!(s.starts_with("z42.") && s.ends_with(".v1"), "non-uniform ABI tag: {s:?}");
    };
    for id in [
        Z42_COMPONENT_ID_INTERP.0,
        Z42_COMPONENT_ID_JIT.0,
        Z42_COMPONENT_ID_AOT.0,
        Z42_COMPONENT_ID_PROFILER.0,
        Z42_COMPONENT_ID_DEBUGGER.0,
        VmInfoService::ID.0,
        OptimizingEngineApi::ID.0,
        AotEngineApi::ID.0,
        AotCompilerApi::ID.0,
        BaselineEngineApi::ID.0,
        ProfilerApi::ID.0,
        DebuggerApi::ID.0,
    ] {
        assert_v1(id);
    }
}
