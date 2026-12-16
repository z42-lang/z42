use core::mem::{offset_of, size_of};

use super::{
    Z42ExecMode, Z42FileRequest, Z42HostConfig, Z42HostStatus, Z42_FILE_KIND_RUNTIME_CONFIG,
    Z42_FILE_KIND_ZBC, Z42_FILE_KIND_ZPKG, Z42_FILE_STATUS_ERROR, Z42_FILE_STATUS_FOUND,
    Z42_FILE_STATUS_NOT_FOUND, Z42_HOST_ABI_VERSION, Z42_HOST_CONFIG_MIN_SIZE,
};

#[test]
fn host_config_head_layout_and_min_size() {
    assert_eq!(offset_of!(Z42HostConfig, abi_version), 0);
    assert_eq!(offset_of!(Z42HostConfig, struct_size), 4);
    assert_eq!(Z42_HOST_CONFIG_MIN_SIZE, offset_of!(Z42HostConfig, file_resolver));
    assert!(size_of::<Z42HostConfig>() >= Z42_HOST_CONFIG_MIN_SIZE);
    assert_eq!(Z42_HOST_ABI_VERSION, 5);
}

#[test]
fn host_enums_are_32_bit_and_file_constants_match_header() {
    assert_eq!(size_of::<Z42ExecMode>(), size_of::<i32>());
    assert_eq!(size_of::<Z42HostStatus>(), size_of::<i32>());
    assert_eq!(offset_of!(Z42FileRequest, struct_size), 0);
    assert_eq!(Z42_FILE_KIND_ZPKG, 1);
    assert_eq!(Z42_FILE_KIND_ZBC, 2);
    assert_eq!(Z42_FILE_KIND_RUNTIME_CONFIG, 3);
    assert_eq!(Z42_FILE_STATUS_ERROR, -1);
    assert_eq!(Z42_FILE_STATUS_NOT_FOUND, 0);
    assert_eq!(Z42_FILE_STATUS_FOUND, 1);
}
