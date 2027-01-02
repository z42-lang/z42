use super::*;
use z42_abi::component::{aot_arch, aot_os, Z42AotFuncEntry};

fn valid_dummy_descriptor(
    helpers: &mut [*const c_void; HELPER_COUNT],
    satb_slot: &mut *const c_void,
    state_word: &mut u32,
) -> Z42AotImageDescriptor {
    Z42AotImageDescriptor {
        magic: Z42_AOT_IMAGE_MAGIC,
        abi_version: Z42_AOT_IMAGE_ABI_VERSION,
        vm_layout_version: VM_LAYOUT_VERSION,
        arch_id: aot_arch::X86_64,
        os_id: aot_os::LINUX,
        flags: 0,
        pkg_hash: [0x42; 16],
        pkg_name_ptr: b"demo".as_ptr(),
        pkg_name_len: 4,
        funcs_ptr: core::ptr::null(),
        funcs_len: 0,
        helpers_ptr: helpers.as_mut_ptr(),
        helpers_len: HELPER_COUNT,
        satb_marking_ptr_slot: satb_slot as *mut *const c_void,
        helpers_state_ptr: state_word as *mut u32,
    }
}

#[test]
fn validate_descriptor_rejects_every_corrupt_or_stale_header_field() {
    let mut helpers = [core::ptr::null(); HELPER_COUNT];
    let mut satb_slot: *const c_void = core::ptr::null();
    let mut state_word = 0u32;
    let hash = [0x42u8; 16];

    let base = valid_dummy_descriptor(&mut helpers, &mut satb_slot, &mut state_word);
    assert!(validate_descriptor(&base, &hash, aot_arch::X86_64, aot_os::LINUX).is_ok());

    // 1. Bad magic
    let mut bad = base;
    bad.magic = *b"BAD!";
    let (st, msg) = validate_descriptor(&bad, &hash, aot_arch::X86_64, aot_os::LINUX).unwrap_err();
    assert_eq!(st, ComponentStatus::ERROR);
    assert!(msg.contains("magic mismatch"), "{msg}");

    // 2. Bad ABI version
    let mut bad = base;
    bad.abi_version = Z42_AOT_IMAGE_ABI_VERSION + 1;
    let (st, msg) = validate_descriptor(&bad, &hash, aot_arch::X86_64, aot_os::LINUX).unwrap_err();
    assert_eq!(st, ComponentStatus::ERROR);
    assert!(msg.contains("ABI version mismatch"), "{msg}");

    // 3. Bad VmLayout version
    let mut bad = base;
    bad.vm_layout_version = VM_LAYOUT_VERSION + 1;
    let (st, msg) = validate_descriptor(&bad, &hash, aot_arch::X86_64, aot_os::LINUX).unwrap_err();
    assert_eq!(st, ComponentStatus::ERROR);
    assert!(msg.contains("VmLayout version mismatch"), "{msg}");

    // 4. Target arch mismatch
    let (st, msg) =
        validate_descriptor(&base, &hash, aot_arch::AARCH64, aot_os::LINUX).unwrap_err();
    assert_eq!(st, ComponentStatus::ERROR);
    assert!(msg.contains("architecture mismatch"), "{msg}");

    // 5. Target OS mismatch
    let (st, msg) =
        validate_descriptor(&base, &hash, aot_arch::X86_64, aot_os::MACOS).unwrap_err();
    assert_eq!(st, ComponentStatus::ERROR);
    assert!(msg.contains("OS mismatch"), "{msg}");

    // 6. Stale package BLAKE3-128 content hash
    let wrong_hash = [0x99u8; 16];
    let (st, msg) =
        validate_descriptor(&base, &wrong_hash, aot_arch::X86_64, aot_os::LINUX).unwrap_err();
    assert_eq!(st, ComponentStatus::ERROR);
    assert!(msg.contains("content hash mismatch"), "{msg}");

    // 7. Helper count skew
    let mut bad = base;
    bad.helpers_len = HELPER_COUNT - 1;
    let (st, msg) = validate_descriptor(&bad, &hash, aot_arch::X86_64, aot_os::LINUX).unwrap_err();
    assert_eq!(st, ComponentStatus::ERROR);
    assert!(msg.contains("helper table length mismatch"), "{msg}");

    // 8. Non-zero funcs_len with null funcs_ptr
    let mut bad = base;
    bad.funcs_len = core::mem::size_of::<Z42AotFuncEntry>();
    bad.funcs_ptr = core::ptr::null();
    let (st, _) = validate_descriptor(&bad, &hash, aot_arch::X86_64, aot_os::LINUX).unwrap_err();
    assert_eq!(st, ComponentStatus::INVALID_ARGUMENT);
}
