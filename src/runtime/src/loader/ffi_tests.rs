use super::*;
#[test]
fn native_registration_is_lazy_and_does_not_touch_host_errors() {
    extern "C" fn entry() -> *const z42_abi::module::Z42NativeModule { panic!("registration must not invoke module entry") }
    crate::host::assert_preserves_last_error(|| unsafe {
        assert_eq!(z42_native_register_static(std::ptr::null(), Some(entry)), Z42_NATIVE_STATUS_ERROR);
        assert_eq!(z42_native_register_static(c"loader.ffi.test".as_ptr(), None), Z42_NATIVE_STATUS_ERROR);
        assert_eq!(z42_native_register_static(c"loader.ffi.test".as_ptr(), Some(entry)), Z42_NATIVE_STATUS_OK);
        assert_eq!(z42_native_register_static(c"loader.ffi.test".as_ptr(), Some(entry)), Z42_NATIVE_STATUS_OK);
        assert_eq!(z42_native_register_shared(c"loader.ffi.test".as_ptr(), Some(entry)), Z42_NATIVE_STATUS_ERROR);
        assert_eq!(z42_native_register_shared(c"loader.ffi.shared.test".as_ptr(), Some(entry)), Z42_NATIVE_STATUS_OK);
    });
}
