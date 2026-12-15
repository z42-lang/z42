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
    assert_eq!(core::mem::offset_of!(JitCompilerApi, header), 0);
    assert_eq!(core::mem::offset_of!(ProfilerApi, header), 0);
    assert_eq!(core::mem::offset_of!(DebuggerApi, header), 0);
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
        InterfaceSpec::of::<JitCompilerApi>().size as usize,
        core::mem::size_of::<JitCompilerApi>()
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
