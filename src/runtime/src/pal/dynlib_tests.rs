#[test]
fn file_name_wraps_the_stem() {
    let f = super::file_name("z42_repl");
    assert!(f.contains("z42_repl"));
    assert!(f.ends_with(std::env::consts::DLL_SUFFIX));
}

#[cfg(all(feature = "native-interop", unix))]
#[test]
fn open_reports_the_path() {
    let err = unsafe { super::Library::open(std::path::Path::new("/nonexistent/libz42_none.so")) }
        .err()
        .expect("opening a missing file fails");
    assert!(
        err.to_string().contains("/nonexistent/libz42_none.so"),
        "{err}"
    );
}

#[test]
fn extension_capability_rejects_unsupported_before_loading() {
    assert!(super::check_supported(true).is_ok());
    assert_eq!(super::check_supported(false).unwrap_err().kind(), std::io::ErrorKind::Unsupported);
    assert_eq!(super::is_supported(), cfg!(feature = "component-loading") && crate::pal::system::OS_CAPS.native_extensions);
    #[cfg(any(target_os = "ios", target_arch = "wasm32"))]
    assert!(!super::is_supported());
}
