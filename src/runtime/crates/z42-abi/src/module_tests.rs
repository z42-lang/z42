use super::*;
use core::mem::{offset_of, size_of};

#[test]
fn descriptor_layout_keeps_version_prefix_and_c_pointer_fields() {
    let pointer = size_of::<*const ()>();
    assert_eq!(size_of::<Z42NativeText>(), 2 * pointer);
    assert_eq!(size_of::<Z42NativeParameters>(), 2 * pointer);
    assert_eq!(size_of::<Z42NativeCall>(), 3 * pointer);
    assert_eq!(offset_of!(Z42NativeModule, abi_version), 0);
    assert_eq!(offset_of!(Z42NativeModule, struct_size), 4);
    assert_eq!(offset_of!(Z42NativeModule, name), 8);
    assert_eq!(size_of::<Z42NativeModule>(), 8 + 6 * pointer);
    assert_eq!(offset_of!(Z42NativeFunction, result), 4 * pointer);
    assert_eq!(offset_of!(Z42NativeFunction, invoke), 4 * pointer + 8);
    assert_eq!(offset_of!(Z42NativeHostApi, abi_version), 0);
    assert_eq!(offset_of!(Z42NativeHostApi, struct_size), 4);
    assert_eq!(offset_of!(Z42NativeHostApi, capabilities), 8);
    assert_eq!(offset_of!(Z42NativeHostApi, argument), 16);
    assert_eq!(offset_of!(Z42NativeValue, bits), 8);
    assert_eq!(offset_of!(Z42NativeValue, data), 16);
    assert_eq!(size_of::<Option<Z42NativeInvokeFn>>(), pointer);
    assert_ne!(Z42_NATIVE_VALUE_VOID, Z42_NATIVE_VALUE_NULL);
}
