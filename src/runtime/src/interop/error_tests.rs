use super::*;

#[test]
fn clear_and_set_round_trip() {
    clear();
    assert_eq!(last().code, 0);
    set(906, "ABI version mismatch: expected 1, got 2");
    let e = last();
    assert_eq!(e.code, 906);
    let msg = unsafe { std::ffi::CStr::from_ptr(e.message) }.to_string_lossy();
    assert!(msg.contains("ABI version mismatch"));
}

#[test]
fn native_panic_forwarder_reports_on_the_calling_thread() {
    clear();
    install_native_panic_forwarder();
    std::thread::spawn(|| {
        z42_rs::native_helpers::set_panic("Counter::inc panicked");
        let error = last();
        assert_eq!(error.code, TYPE_REGISTRATION_FAILURE);
        assert_eq!(unsafe { std::ffi::CStr::from_ptr(error.message) }.to_bytes(),
                   b"native shim panic: Counter::inc panicked");
    }).join().unwrap();
    assert_eq!(last().code, 0);
}

#[test]
fn clear_resets_to_no_error() {
    set(905, "stale");
    clear();
    assert_eq!(last().code, 0);
    assert!(last().message.is_null());
}
