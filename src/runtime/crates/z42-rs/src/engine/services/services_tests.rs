use super::*;
use z42_abi::component::InterfaceSpec;

#[test]
fn all_domain_services_have_unique_ids_and_header_at_offset_zero() {
    let ids = [
        VmInfoService::ID,
        FrameService::ID,
        ObjectService::ID,
        ArrayService::ID,
        StructService::ID,
        DispatchService::ID,
        CodegenService::ID,
    ];
    for (i, a) in ids.iter().enumerate() {
        for (j, b) in ids.iter().enumerate() {
            if i != j {
                assert_ne!(a, b, "duplicate service InterfaceId at {i} and {j}");
            }
        }
    }
    assert_eq!(core::mem::offset_of!(VmInfoService, header), 0);
    assert_eq!(core::mem::offset_of!(FrameService, header), 0);
    assert_eq!(core::mem::offset_of!(ObjectService, header), 0);
    assert_eq!(core::mem::offset_of!(ArrayService, header), 0);
    assert_eq!(core::mem::offset_of!(StructService, header), 0);
    assert_eq!(core::mem::offset_of!(DispatchService, header), 0);
    assert_eq!(core::mem::offset_of!(CodegenService, header), 0);

    assert_eq!(InterfaceSpec::of::<FrameService>().size as usize, core::mem::size_of::<FrameService>());
    assert_eq!(InterfaceSpec::of::<ObjectService>().size as usize, core::mem::size_of::<ObjectService>());
    assert_eq!(InterfaceSpec::of::<ArrayService>().size as usize, core::mem::size_of::<ArrayService>());
    assert_eq!(InterfaceSpec::of::<StructService>().size as usize, core::mem::size_of::<StructService>());
    assert_eq!(InterfaceSpec::of::<DispatchService>().size as usize, core::mem::size_of::<DispatchService>());
    assert_eq!(InterfaceSpec::of::<CodegenService>().size as usize, core::mem::size_of::<CodegenService>());

    for id in ids {
        let len = id.0.iter().position(|&b| b == 0).unwrap_or(16);
        assert!(id.0[len..].iter().all(|&b| b == 0), "non-zero trailing padding: {:?}", id.0);
        let s = core::str::from_utf8(&id.0[..len]).expect("ASCII tag");
        assert!(s.starts_with("z42.") && s.ends_with(".v1"), "non-uniform ABI tag: {s:?}");
    }
}
