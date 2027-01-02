//! Unit + integration tests for the embedding API.
//!
//! Spec: 变更 add-embedding-api/specs/embedding-host-api/spec.md
//!       (Requirement: 测试覆盖)
//!
//! All tests serialize on `HOST_TEST_LOCK` because the embedded VM is a
//! process singleton — concurrent tests would race on `session::HOST`.
//! The z42-test-fixtures feature consumes bytecode prepared by xtask.

use std::ffi::CStr;
#[cfg_attr(not(feature = "z42-test-fixtures"), allow(unused_imports))]
use std::ffi::CString;
use std::os::raw::{c_char, c_void};
use std::ptr;
use std::sync::Mutex;
#[cfg(feature = "z42-test-fixtures")]
use std::sync::OnceLock;
#[cfg(feature = "z42-test-fixtures")]
#[path = "../../tests/data/file_resolver.rs"]
mod file_resolver;


use super::{c_config, session};
use super::*;

/// Serializes all host-API tests in this binary so they don't trip over
/// each other's singleton state.
static HOST_TEST_LOCK: Mutex<()> = Mutex::new(());

/// Acquire the test lock. Poisoning is ignored — a panicking test still
/// leaves us free to run the rest of the suite (singleton is reset by
/// each test's setup phase).
fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    match HOST_TEST_LOCK.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn current_host() -> *mut Z42Host {
    session::current().unwrap_or(1) as *mut Z42Host
}

/// Force the singleton back to "uninitialized" so a test starts clean.
fn reset_host() {
    // Repeated shutdowns are fine; second one returns NotInit which we
    // simply ignore.
    let _ = unsafe { z42_host_shutdown(current_host()) };
}

fn default_config() -> Z42HostConfig {
    Z42HostConfig {
        abi_version: Z42_HOST_ABI_VERSION,
        struct_size: std::mem::size_of::<Z42HostConfig>() as u32,
        exec_mode: Z42ExecMode::Interp as i32,
        stdout_sink: None,
        stderr_sink: None,
        sink_user_data: ptr::null_mut(),
        file_resolver: None,
        file_resolver_user_data: ptr::null_mut(),
    }
}

#[test]
fn initialize_then_shutdown() {
    let _g = test_lock();
    reset_host();

    let cfg = default_config();
    let mut handle: *mut Z42Host = ptr::null_mut();
    let status = unsafe { z42_host_initialize(&cfg, &mut handle) };
    assert_eq!(status, Z42HostStatus::Ok);
    assert!(!handle.is_null());

    let status = unsafe { z42_host_shutdown(handle) };
    assert_eq!(status, Z42HostStatus::Ok);
}

#[test]
fn initialize_twice_returns_already_init() {
    let _g = test_lock();
    reset_host();

    let cfg = default_config();
    let mut h1: *mut Z42Host = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_initialize(&cfg, &mut h1) },
        Z42HostStatus::Ok
    );

    let mut h2: *mut Z42Host = ptr::null_mut();
    let status = unsafe { z42_host_initialize(&cfg, &mut h2) };
    assert_eq!(status, Z42HostStatus::AlreadyInit);
    assert!(h2.is_null(), "second initialize must not produce a handle");

    // Cleanup so subsequent tests start clean.
    assert_eq!(
        unsafe { z42_host_shutdown(h1) },
        Z42HostStatus::Ok
    );
}

fn assert_host_sinks_receive_output(capture: &StdoutCapture) {
    // The session's sinks are what every VM it loads writes to; a duplicate initialize
    // must have left the first session's sinks in place.
    let sinks = match session::current().ok().and_then(|token| session::sinks_for_test(token).ok()) {
        Some(sinks) => sinks,
        None => panic!("the session and its sinks must survive a duplicate initialize"),
    };
    sinks.get(false).unwrap().write(b"17\n");
    sinks.get(true).unwrap().write(b"23\n");
    assert_eq!(&*capture.bytes.lock().unwrap(), b"17\n23\n");
}

#[test]
fn duplicate_initialize_preserves_existing_stdout_and_stderr() {
    let _g = test_lock();
    reset_host();
    let capture = StdoutCapture { bytes: Mutex::new(Vec::new()) };
    let rejected = StdoutCapture { bytes: Mutex::new(Vec::new()) };
    let mut cfg = default_config();
    cfg.stdout_sink = Some(host_stdout_sink_callback);
    cfg.stderr_sink = Some(host_stdout_sink_callback);
    cfg.sink_user_data = &capture as *const _ as *mut c_void;
    let mut host = ptr::null_mut();
    assert_eq!(unsafe { z42_host_initialize(&cfg, &mut host) }, Z42HostStatus::Ok);
    cfg.sink_user_data = &rejected as *const _ as *mut c_void;
    let mut duplicate = ptr::null_mut();
    assert_eq!(unsafe { z42_host_initialize(&cfg, &mut duplicate) }, Z42HostStatus::AlreadyInit);
    assert!(duplicate.is_null());
    assert_host_sinks_receive_output(&capture);
    assert!(rejected.bytes.lock().unwrap().is_empty());
    assert_eq!(unsafe { z42_host_shutdown(host) }, Z42HostStatus::Ok);
}

#[test]
fn shutdown_then_reinitialize() {
    let _g = test_lock();
    reset_host();

    let cfg = default_config();
    let mut h: *mut Z42Host = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_initialize(&cfg, &mut h) },
        Z42HostStatus::Ok
    );
    assert_eq!(
        unsafe { z42_host_shutdown(h) },
        Z42HostStatus::Ok
    );

    // After shutdown, a fresh initialize must succeed.
    let mut h2: *mut Z42Host = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_initialize(&cfg, &mut h2) },
        Z42HostStatus::Ok
    );
    assert!(!h2.is_null());

    assert_eq!(
        unsafe { z42_host_shutdown(h2) },
        Z42HostStatus::Ok
    );
}

#[test]
fn shutdown_when_not_initialized_returns_not_init() {
    let _g = test_lock();
    reset_host();

    let status = unsafe { z42_host_shutdown(current_host()) };
    assert_eq!(status, Z42HostStatus::NotInit);
}

#[test]
fn null_config_returns_bad_config() {
    let _g = test_lock();
    reset_host();

    let mut handle: *mut Z42Host = ptr::null_mut();
    let status = unsafe { z42_host_initialize(ptr::null(), &mut handle) };
    assert_eq!(status, Z42HostStatus::BadConfig);
    assert!(handle.is_null());
}

#[test]
fn bad_abi_version_returns_bad_config() {
    let _g = test_lock();
    reset_host();

    let mut cfg = default_config();
    cfg.abi_version = Z42_HOST_ABI_VERSION - 1;

    let mut handle: *mut Z42Host = ptr::null_mut();
    let status = unsafe { z42_host_initialize(&cfg, &mut handle) };
    assert_eq!(status, Z42HostStatus::BadConfig);
    assert!(handle.is_null());

    let err = unsafe { z42_host_last_error(ptr::null_mut()) };
    assert_ne!(err.code, 0);
    let msg = unsafe { CStr::from_ptr(err.message) }.to_string_lossy();
    assert!(
        msg.contains("abi_version"),
        "expected abi_version detail, got {msg}"
    );
}

#[test]
fn struct_size_smaller_than_required_prefix_returns_bad_config() {
    let _g = test_lock();
    reset_host();

    let mut cfg = default_config();
    cfg.struct_size = Z42_HOST_CONFIG_MIN_SIZE as u32 - 1;

    let mut handle: *mut Z42Host = ptr::null_mut();
    let status = unsafe { z42_host_initialize(&cfg, &mut handle) };
    assert_eq!(status, Z42HostStatus::BadConfig);
    assert!(handle.is_null());
    let msg = unsafe { CStr::from_ptr(z42_host_last_error(ptr::null_mut()).message) }.to_string_lossy();
    assert!(msg.contains("struct_size"), "expected struct_size detail, got {msg}");
}

#[test]
fn initialize_from_required_config_prefix() {
    use std::mem::{size_of, MaybeUninit};

    let _g = test_lock();
    reset_host();

    let mut cfg = default_config();
    cfg.struct_size = Z42_HOST_CONFIG_MIN_SIZE as u32;
    // Use an actual prefix-sized, pointer-aligned buffer, including its padding.
    let mut prefix = [MaybeUninit::<usize>::uninit();
        Z42_HOST_CONFIG_MIN_SIZE / size_of::<usize>()];
    let prefix_bytes = prefix.as_mut_ptr().cast::<u8>();
    unsafe {
        ptr::copy_nonoverlapping(
            ptr::from_ref(&cfg).cast::<u8>(), prefix_bytes, Z42_HOST_CONFIG_MIN_SIZE,
        );
    }
    let mut handle = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_initialize(prefix_bytes.cast(), &mut handle) },
        Z42HostStatus::Ok
    );
    assert_eq!(unsafe { z42_host_shutdown(handle) }, Z42HostStatus::Ok);
}

#[test]
fn last_error_clears_on_success() {
    let _g = test_lock();
    reset_host();

    // Trigger a failure to populate last_error.
    let mut cfg = default_config();
    cfg.abi_version = Z42_HOST_ABI_VERSION - 1;
    let mut h: *mut Z42Host = ptr::null_mut();
    let _ = unsafe { z42_host_initialize(&cfg, &mut h) };
    assert_ne!(
        unsafe { z42_host_last_error(ptr::null_mut()) }.code,
        0,
        "precondition: last_error should be set after the failed init"
    );

    // Now do a successful initialize and assert the slot was cleared.
    cfg.abi_version = Z42_HOST_ABI_VERSION;
    assert_eq!(
        unsafe { z42_host_initialize(&cfg, &mut h) },
        Z42HostStatus::Ok
    );
    assert_eq!(
        unsafe { z42_host_last_error(ptr::null_mut()) }.code,
        0,
        "successful call must clear thread-local last_error"
    );

    assert_eq!(
        unsafe { z42_host_shutdown(h) },
        Z42HostStatus::Ok
    );
}

#[test]
fn last_error_persists_on_failure() {
    let _g = test_lock();
    reset_host();

    let mut cfg = default_config();
    cfg.abi_version = 42;
    let mut h: *mut Z42Host = ptr::null_mut();
    let status = unsafe { z42_host_initialize(&cfg, &mut h) };
    assert_eq!(status, Z42HostStatus::BadConfig);

    // Read twice; both reads must see the same error without it being
    // implicitly cleared.
    let e1 = unsafe { z42_host_last_error(ptr::null_mut()) };
    let e2 = unsafe { z42_host_last_error(ptr::null_mut()) };
    assert_eq!(e1.code, e2.code);
    assert_ne!(e1.code, 0);

    let msg = unsafe { CStr::from_ptr(e1.message) }.to_string_lossy();
    assert!(msg.contains("abi_version"));
}

// ── Additional H1 coverage ──────────────────────────────────────────────

#[test]
fn unknown_exec_mode_returns_bad_config() {
    let _g = test_lock();
    reset_host();

    let mut cfg = default_config();
    cfg.exec_mode = 7; // not a valid Z42ExecMode discriminator
    let mut h: *mut Z42Host = ptr::null_mut();
    let status = unsafe { z42_host_initialize(&cfg, &mut h) };
    assert_eq!(status, Z42HostStatus::BadConfig);
    assert!(h.is_null());
}

#[test]
fn jit_mode_when_feature_off_returns_feature_off() {
    let _g = test_lock();
    reset_host();

    let mut cfg = default_config();
    cfg.exec_mode = Z42ExecMode::Jit as i32;
    let mut h: *mut Z42Host = ptr::null_mut();
    let status = unsafe { z42_host_initialize(&cfg, &mut h) };

    #[cfg(all(feature = "jit", z42_jit_supported))]
    {
        assert_eq!(status, Z42HostStatus::Ok);
        assert_eq!(
            unsafe { z42_host_shutdown(h) },
            Z42HostStatus::Ok
        );
    }
    #[cfg(not(all(feature = "jit", z42_jit_supported)))]
    {
        assert_eq!(status, Z42HostStatus::FeatureOff);
        assert!(h.is_null());
    }
}

#[test]
fn rust_and_c_accept_the_same_execution_modes() {
    use super::rust::{HostExecMode as RustMode, Host, HostConfig, HostError};
    let _guard = test_lock();
    reset_host();
    for (wire, rust, expected, supported) in [
        (Z42ExecMode::Default, RustMode::Default, None, true),
        (Z42ExecMode::Interp, RustMode::Interp, Some(ExecMode::Interp), true),
        (Z42ExecMode::Jit, RustMode::Jit, Some(ExecMode::Jit), cfg!(all(feature = "jit", z42_jit_supported))),
        (Z42ExecMode::Aot, RustMode::Aot, Some(ExecMode::Aot), cfg!(all(feature = "aot", z42_aot_supported))),
        (
            Z42ExecMode::AotJit,
            RustMode::AotJit,
            Some(ExecMode::AotJit),
            cfg!(all(feature = "aot", z42_aot_supported, feature = "jit", z42_jit_supported)),
        ),
        (
            Z42ExecMode::AotInterp,
            RustMode::AotInterp,
            Some(ExecMode::AotInterp),
            cfg!(all(feature = "aot", z42_aot_supported, feature = "interp")),
        ),
    ] {
        let mut config = default_config();
        config.exec_mode = wire as i32;
        let validated_c = unsafe { c_config::validate(&config) };
        let host = Host::new(HostConfig { exec_mode: rust, ..Default::default() });
        if supported {
            let (validated, _) = validated_c.unwrap();
            assert_eq!(validated.exec_mode, expected);
            assert_eq!(validated.load_options().mode, expected.unwrap_or_else(default_mode));
            host.unwrap();
        } else {
            assert!(matches!(validated_c, Err(c_config::ConfigError::FeatureOff { mode }) if mode == wire));
            assert!(matches!(host, Err(HostError::FeatureOff(message))
                if message == format!("z42_host_initialize: exec_mode {rust:?} requires a feature disabled at compile time")));
        }
    }
}

#[test]
fn load_zbc_before_init_returns_not_init() {
    let _g = test_lock();
    reset_host();

    let mut out: *mut Z42Module = ptr::null_mut();
    let status = unsafe {
        z42_host_load_bytes(
            current_host(),
            ptr::null(),
            ptr::null(),
            0,
            &mut out,
        )
    };
    assert_eq!(status, Z42HostStatus::NotInit);
}

// ── End-to-end hello-world ──────────────────────────────────────────────

/// Captures bytes written through the host stdout sink. Pointer to this
/// struct is the `user_data` for `host_stdout_sink_callback`.
#[cfg_attr(not(feature = "z42-test-fixtures"), allow(dead_code))]
 struct StdoutCapture {
    bytes: Mutex<Vec<u8>>,
}

#[cfg_attr(not(feature = "z42-test-fixtures"), allow(dead_code))]
unsafe extern "C" fn host_stdout_sink_callback(
    bytes: *const c_char,
    length: usize,
    user_data: *mut c_void,
) {
    if user_data.is_null() {
        return;
    }
    let capture = unsafe { &*(user_data as *const StdoutCapture) };
    let slice = if bytes.is_null() || length == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(bytes as *const u8, length) }
    };
    if let Ok(mut guard) = capture.bytes.lock() {
        guard.extend_from_slice(slice);
    }
}

/// Project root under cargo, used to locate `artifacts/intermediate/libraries/flat/release/`.
fn project_root() -> std::path::PathBuf {
    std::path::Path::new(env!("Z42_RUNTIME_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[cfg(feature = "z42-test-fixtures")]
fn fixture_file_resolver() -> *mut c_void {
    static SOURCE: OnceLock<file_resolver::TestFileResolver> = OnceLock::new();
    let source = SOURCE.get_or_init(|| file_resolver::TestFileResolver {
        directory: env!("Z42_EMBEDDING_TEST_LIBS").into(),
        write: z42_host_file_write,
    });
    ptr::from_ref(source).cast_mut().cast()
}

#[test]
#[cfg(feature = "z42-test-fixtures")]
fn load_invoke_hello_world() {
    let _g = test_lock();
    reset_host();

    // Skip cleanly if `dotnet build` hasn't produced the corelib zpkg.
    let libs_dir = project_root().join("artifacts/intermediate/libraries/flat/release/z42.core.zbin");
    if !libs_dir.is_file() {
        eprintln!(
            "skipping load_invoke_hello_world: {} not found (run `xtask build stdlib`)",
            libs_dir.display()
        );
        return;
    }

    let capture = StdoutCapture {
        bytes: Mutex::new(Vec::new()),
    };
    let user_data = &capture as *const StdoutCapture as *mut c_void;


    let cfg = Z42HostConfig {
        stdout_sink: Some(host_stdout_sink_callback),
        sink_user_data: user_data,
        file_resolver: Some(file_resolver::resolve),
        file_resolver_user_data: fixture_file_resolver(),
        ..default_config()
    };

    let mut host: *mut Z42Host = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_initialize(&cfg, &mut host) },
        Z42HostStatus::Ok,
        "initialize must succeed; last_error={}",
        unsafe { CStr::from_ptr(z42_host_last_error(ptr::null_mut()).message) }.to_string_lossy()
    );
    assert!(!host.is_null());

    let zbc_bytes: &[u8] = include_bytes!(concat!(env!("Z42_TEST_FIXTURE_DIR"), "/embedding_hello.zbc"));
    let mut module: *mut Z42Module = ptr::null_mut();
    let load_status = unsafe {
        z42_host_load_bytes(host, ptr::null(), zbc_bytes.as_ptr(), zbc_bytes.len(), &mut module)
    };
    assert_eq!(
        load_status,
        Z42HostStatus::Ok,
        "load_zbc must succeed; last_error={}",
        unsafe { CStr::from_ptr(z42_host_last_error(ptr::null_mut()).message) }.to_string_lossy()
    );
    assert!(!module.is_null());

    let fqn = CString::new("Embedding.Hello.Main").unwrap();
    let mut entry: *mut Z42Entry = ptr::null_mut();
    let resolve_status =
        unsafe { z42_host_resolve_entry(host, module, fqn.as_ptr(), &mut entry) };
    assert_eq!(
        resolve_status,
        Z42HostStatus::Ok,
        "resolve_entry must succeed; last_error={}",
        unsafe { CStr::from_ptr(z42_host_last_error(ptr::null_mut()).message) }.to_string_lossy()
    );
    assert!(!entry.is_null());

    let mut result = z42_abi::Z42Value {
        tag: u32::MAX,
        reserved: 0,
        payload: 0,
    };
    let invoke_status = unsafe { z42_host_invoke(entry, ptr::null(), 0, &mut result) };
    assert_eq!(
        invoke_status,
        Z42HostStatus::Ok,
        "invoke must succeed; last_error={}",
        unsafe { CStr::from_ptr(z42_host_last_error(ptr::null_mut()).message) }.to_string_lossy()
    );
    // void return ⇒ NULL-tagged Z42Value.
    assert_eq!(result.tag, z42_abi::Z42_VALUE_TAG_NULL);

    let captured = String::from_utf8_lossy(&capture.bytes.lock().unwrap()).into_owned();
    assert_eq!(
        captured, "Hello, World!\n",
        "host stdout sink must receive the exact line emitted by Console.WriteLine"
    );

    assert_eq!(
        unsafe { z42_host_shutdown(host) },
        Z42HostStatus::Ok
    );
}

#[test]
fn host_poll_validates_session_and_module_handles() {
    let _guard = HOST_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut processed = 99u32;
    assert_eq!(
        unsafe { z42_host_poll(ptr::null_mut(), ptr::null_mut(), 8, &mut processed) },
        Z42HostStatus::NotInit
    );
    assert_eq!(processed, 0);

    let cfg = default_config();
    let mut host: *mut Z42Host = ptr::null_mut();
    assert_eq!(unsafe { z42_host_initialize(&cfg, &mut host) }, Z42HostStatus::Ok);
    assert_eq!(
        unsafe { z42_host_poll(host, ptr::null_mut(), 8, &mut processed) },
        Z42HostStatus::EntryNotFound
    );
    assert_eq!(processed, 0);
    assert_eq!(unsafe { z42_host_shutdown(host) }, Z42HostStatus::Ok);
}

// ── H3 error-path coverage ──────────────────────────────────────────────

/// Helper: run a host session against the embedding_hello fixture and
/// hand the closure a fully-initialised `(Host*, Module*)` tuple. The
/// session is shut down on the way out regardless of test outcome.
#[cfg(feature = "z42-test-fixtures")]
fn with_hello_session<R>(
    capture: &Mutex<Vec<u8>>,
    body: impl FnOnce(*mut Z42Host, *mut Z42Module) -> R,
) -> R {
    with_hello_session_mode(capture, Z42ExecMode::Interp, body)
}

#[cfg(feature = "z42-test-fixtures")]
fn with_hello_session_mode<R>(
    capture: &Mutex<Vec<u8>>, mode: Z42ExecMode,
    body: impl FnOnce(*mut Z42Host, *mut Z42Module) -> R,
) -> R {
    let user_data = capture as *const Mutex<Vec<u8>> as *mut c_void;
    let cfg = Z42HostConfig {
        exec_mode: mode as i32,
        stdout_sink: Some(host_simple_capture_sink),
        sink_user_data: user_data,
        file_resolver: Some(file_resolver::resolve),
        file_resolver_user_data: fixture_file_resolver(),
        ..default_config()
    };
    let mut host: *mut Z42Host = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_initialize(&cfg, &mut host) },
        Z42HostStatus::Ok
    );
    let zbc_bytes: &[u8] = include_bytes!(concat!(env!("Z42_TEST_FIXTURE_DIR"), "/embedding_hello.zbc"));
    let mut module: *mut Z42Module = ptr::null_mut();
    let load_status = unsafe {
        z42_host_load_bytes(host, ptr::null(), zbc_bytes.as_ptr(), zbc_bytes.len(), &mut module)
    };
    assert_eq!(load_status, Z42HostStatus::Ok);
    let result = body(host, module);
    assert_eq!(unsafe { z42_host_shutdown(host) }, Z42HostStatus::Ok);
    result
}

/// Capture-only sink used by H3 tests that don't care about extra
/// formatting — the StdoutCapture in `load_invoke_hello_world` adds an
/// `[host]` prefix; here we keep raw bytes for ordering assertions.
#[cfg_attr(not(feature = "z42-test-fixtures"), allow(dead_code))]
unsafe extern "C" fn host_simple_capture_sink(
    bytes: *const c_char,
    length: usize,
    user_data: *mut c_void,
) {
    if user_data.is_null() {
        return;
    }
    let mu = unsafe { &*(user_data as *const Mutex<Vec<u8>>) };
    let slice = if bytes.is_null() || length == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(bytes as *const u8, length) }
    };
    if let Ok(mut g) = mu.lock() {
        g.extend_from_slice(slice);
    }
}

#[test]
#[cfg(feature = "z42-test-fixtures")]
fn resolve_entry_unknown_fqn_returns_entry_not_found() {
    let _g = test_lock();
    reset_host();
    if !project_root().join("artifacts/intermediate/libraries/flat/release/z42.core.zbin").is_file() {
        eprintln!("skipping: corelib zpkg not available");
        return;
    }

    let capture: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    with_hello_session(&capture, |host, module| {
        let fqn = CString::new("Embedding.Hello.NoSuchMethod").unwrap();
        let mut entry: *mut Z42Entry = ptr::null_mut();
        let status =
            unsafe { z42_host_resolve_entry(host, module, fqn.as_ptr(), &mut entry) };
        assert_eq!(status, Z42HostStatus::EntryNotFound);
        assert!(entry.is_null());
        let err = unsafe { z42_host_last_error(ptr::null_mut()) };
        let msg = unsafe { CStr::from_ptr(err.message) }.to_string_lossy();
        assert!(
            msg.contains("NoSuchMethod"),
            "expected message to mention the missing FQN, got {msg}"
        );
    });
}

#[test]
#[cfg(feature = "z42-test-fixtures")]
fn invoke_arg_count_mismatch_returns_arg_mismatch() {
    let _g = test_lock();
    reset_host();
    if !project_root().join("artifacts/intermediate/libraries/flat/release/z42.core.zbin").is_file() {
        eprintln!("skipping: corelib zpkg not available");
        return;
    }

    let capture: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    with_hello_session(&capture, |host, module| {
        let fqn = CString::new("Embedding.Hello.Main").unwrap();
        let mut entry: *mut Z42Entry = ptr::null_mut();
        assert_eq!(
            unsafe { z42_host_resolve_entry(host, module, fqn.as_ptr(), &mut entry) },
            Z42HostStatus::Ok
        );

        // Main() takes zero args; passing one i64 must fail with ArgMismatch.
        let bogus_args = [z42_abi::Z42Value {
            tag: z42_abi::Z42_VALUE_TAG_I64,
            reserved: 0,
            payload: 42,
        }];
        let mut result = z42_abi::Z42Value {
            tag: u32::MAX,
            reserved: 0,
            payload: 0,
        };
        let status = unsafe {
            z42_host_invoke(entry, bogus_args.as_ptr(), bogus_args.len(), &mut result)
        };
        assert_eq!(status, Z42HostStatus::ArgMismatch);
        let err = unsafe { z42_host_last_error(ptr::null_mut()) };
        let msg = unsafe { CStr::from_ptr(err.message) }.to_string_lossy();
        assert!(msg.contains("expects 0"), "expected expects-0 detail, got {msg}");
        assert!(msg.contains("got 1"), "expected got-1 detail, got {msg}");
    });
}

#[test]
#[cfg(feature = "z42-test-fixtures")]
fn z42_throw_escapes_as_vm_exception_with_message() {
    let _g = test_lock();
    reset_host();
    if !project_root().join("artifacts/intermediate/libraries/flat/release/z42.core.zbin").is_file() {
        eprintln!("skipping: corelib zpkg not available");
        return;
    }

    let capture: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    with_hello_session(&capture, |host, module| {
        let fqn = CString::new("Embedding.Hello.Boom").unwrap();
        let mut entry: *mut Z42Entry = ptr::null_mut();
        assert_eq!(
            unsafe { z42_host_resolve_entry(host, module, fqn.as_ptr(), &mut entry) },
            Z42HostStatus::Ok
        );

        let mut result = z42_abi::Z42Value {
            tag: u32::MAX,
            reserved: 0,
            payload: 0,
        };
        let status = unsafe { z42_host_invoke(entry, ptr::null(), 0, &mut result) };
        assert_eq!(
            status,
            Z42HostStatus::VmException,
            "z42 throw must surface as VmException"
        );
        let err = unsafe { z42_host_last_error(ptr::null_mut()) };
        let msg = unsafe { CStr::from_ptr(err.message) }.to_string_lossy();
        assert!(
            msg.contains("intentional embedding-test failure: arg-count-mismatch:"),
            "expected exception message to be propagated, got {msg}"
        );
    });
}

#[test]
#[cfg(feature = "z42-test-fixtures")]
fn named_startup_misses_do_not_read_application_vfs() {
    use std::sync::Arc;

    let _g = test_lock();
    reset_host();

    let files = Arc::new(super::rust::MapResolver::new());
    files.insert("z42.core.zbin", std::fs::read(
        std::path::Path::new(env!("Z42_EMBEDDING_TEST_LIBS")).join("z42.core.zbin")
    ).unwrap());

    let fs = Arc::new(crate::pal::fs::MemoryFs::new());
    fs.mount("hello.runtimeconfig.toml", vec![0xff]);
    let capture = Arc::new(Mutex::new(Vec::new()));
    let output = Arc::clone(&capture);
    let host = super::rust::Host::new(super::rust::HostConfig {
        exec_mode: super::rust::HostExecMode::Interp,
        vfs: Some(fs),
        file_resolver: Some(files),
        stdout: Some(Box::new(move |bytes| output.lock().unwrap().extend_from_slice(bytes))),
        ..Default::default()
    }).unwrap();
    let bytes = include_bytes!(concat!(env!("Z42_TEST_FIXTURE_DIR"), "/embedding_hello.zbc"));
    let module = host.load_bytes(Some("hello.zbc"), bytes).unwrap();
    let entry = host.resolve_entry(&module, "Embedding.Hello.Main").unwrap();
    host.invoke(&entry, &[]).unwrap();
    assert_eq!(capture.lock().unwrap().as_slice(), b"Hello, World!\n");
}

#[test]
#[cfg(feature = "z42-test-fixtures")]
fn resolver_both_unset_load_zbc_succeeds_if_zbc_self_contained() {
    let _g = test_lock();
    reset_host();

    // No resolver. load_zbc should still succeed
    // because corelib miss is silent — the runtime only complains
    // when user code actually references a missing symbol at invoke.
    let cfg = Z42HostConfig {
        ..default_config()
    };
    let mut host: *mut Z42Host = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_initialize(&cfg, &mut host) },
        Z42HostStatus::Ok
    );

    let zbc_bytes: &[u8] = include_bytes!(concat!(env!("Z42_TEST_FIXTURE_DIR"), "/embedding_hello.zbc"));
    let mut module: *mut Z42Module = ptr::null_mut();
    let status = unsafe {
        z42_host_load_bytes(host, ptr::null(), zbc_bytes.as_ptr(), zbc_bytes.len(), &mut module)
    };
    assert_eq!(
        status,
        Z42HostStatus::Ok,
        "load_zbc must succeed even without corelib; only invoke fails"
    );
    assert!(!module.is_null());

    // Resolve also succeeds — the entry symbol is defined in the user .zbc.
    let fqn = CString::new("Embedding.Hello.Main").unwrap();
    let mut entry: *mut Z42Entry = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_resolve_entry(host, module, fqn.as_ptr(), &mut entry) },
        Z42HostStatus::Ok
    );

    assert_eq!(unsafe { z42_host_shutdown(host) }, Z42HostStatus::Ok);
}

#[test]
#[cfg(feature = "z42-test-fixtures")]
fn resolver_corelib_miss_then_console_writeline_fails_at_invoke() {
    let _g = test_lock();
    reset_host();

    let cfg = Z42HostConfig {
        ..default_config()
    };
    let mut host: *mut Z42Host = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_initialize(&cfg, &mut host) },
        Z42HostStatus::Ok
    );

    let zbc_bytes: &[u8] = include_bytes!(concat!(env!("Z42_TEST_FIXTURE_DIR"), "/embedding_hello.zbc"));
    let mut module: *mut Z42Module = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_load_bytes(host, ptr::null(), zbc_bytes.as_ptr(), zbc_bytes.len(), &mut module) },
        Z42HostStatus::Ok
    );

    let fqn = CString::new("Embedding.Hello.Main").unwrap();
    let mut entry: *mut Z42Entry = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_resolve_entry(host, module, fqn.as_ptr(), &mut entry) },
        Z42HostStatus::Ok
    );

    // Invoke hits Console.WriteLine, which is now undefined.
    let status = unsafe { z42_host_invoke(entry, ptr::null(), 0, ptr::null_mut()) };
    assert_eq!(
        status,
        Z42HostStatus::VmException,
        "missing corelib must surface as VmException at invoke, not Internal"
    );
    let err = unsafe { z42_host_last_error(ptr::null_mut()) };
    let msg = unsafe { CStr::from_ptr(err.message) }.to_string_lossy();
    assert!(
        msg.contains("undefined function") || msg.contains("Console"),
        "expected undefined-function diagnostic, got {msg}"
    );

    assert_eq!(unsafe { z42_host_shutdown(host) }, Z42HostStatus::Ok);
}

/// Resolve + invoke a zero-arg `Embedding.Hello.<name>` and return the raw result.
#[cfg(feature = "z42-test-fixtures")]
fn invoke_hello_fn(host: *mut Z42Host, module: *mut Z42Module, name: &str) -> z42_abi::Z42Value {
    let fqn = CString::new(format!("Embedding.Hello.{name}")).unwrap();
    let mut entry: *mut Z42Entry = ptr::null_mut();
    assert_eq!(
        unsafe { z42_host_resolve_entry(host, module, fqn.as_ptr(), &mut entry) },
        Z42HostStatus::Ok
    );
    let mut result = z42_abi::Z42Value { tag: u32::MAX, reserved: 0, payload: 0 };
    let status = unsafe { z42_host_invoke(entry, ptr::null(), 0, &mut result) };
    assert_eq!(
        status,
        Z42HostStatus::Ok,
        "invoke {name} must succeed; last_error={}",
        unsafe { CStr::from_ptr(z42_host_last_error(ptr::null_mut()).message) }.to_string_lossy()
    );
    result
}

/// fix-host-static-init: `z42_host_load_bytes` + `invoke` never ran `__static_init__`, so a
/// static field with an initializer read back as its type default (0) instead of an error —
/// for fields in merged stdlib packages (`OSKind.Wasm`) and in the user module alike.
/// First seen on wasm (`Platform.IsWasm()` always false) but the path is shared by every
/// embedding. Also pins "once per module": a second invoke must not re-run the initializers.
#[test]
#[cfg(feature = "z42-test-fixtures")]
fn invoke_sees_initialized_static_fields() {
    let _g = test_lock();
    reset_host();
    if !project_root().join("artifacts/intermediate/libraries/flat/release/z42.core.zbin").is_file() {
        eprintln!("skipping: corelib zpkg not available");
        return;
    }

    let capture: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    with_hello_session(&capture, |host, module| {
        let core = invoke_hello_fn(host, module, "CoreStatic");
        assert_eq!((core.tag, core.payload), (z42_abi::Z42_VALUE_TAG_I64, 6), "OSKind.Wasm");
        let user = invoke_hello_fn(host, module, "UserStatic");
        assert_eq!((user.tag, user.payload), (z42_abi::Z42_VALUE_TAG_I64, 42), "Counter.Start");
        let again = invoke_hello_fn(host, module, "CoreStatic");
        assert_eq!(again.payload, 6, "second invoke keeps the initialized value");
    });
}

/// Sink that shuts the host down from inside the callback — a host reacting
/// to program output by tearing the VM down.
#[cfg(feature = "z42-test-fixtures")]
unsafe extern "C" fn host_shutdown_sink(_bytes: *const c_char, _length: usize, _user_data: *mut c_void) {
    let _ = unsafe { z42_host_shutdown(current_host()) };
}

/// `z42_host_invoke` used to run user code under the `HOST` read lock and the
/// sink callback under the sink slot's read lock; a callback calling back into
/// an API that takes either write lock (`shutdown` takes both) deadlocked.
#[test]
#[cfg(feature = "z42-test-fixtures")]
fn sink_callback_can_shut_down_the_host_mid_invoke() {
    let _g = test_lock();
    reset_host();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut cfg = default_config();
        cfg.stdout_sink = Some(host_shutdown_sink);
        cfg.file_resolver = Some(file_resolver::resolve);
        cfg.file_resolver_user_data = fixture_file_resolver();
        let mut host: *mut Z42Host = ptr::null_mut();
        assert_eq!(unsafe { z42_host_initialize(&cfg, &mut host) }, Z42HostStatus::Ok);
        let zbc_bytes: &[u8] = include_bytes!(concat!(env!("Z42_TEST_FIXTURE_DIR"), "/embedding_hello.zbc"));
        let mut module: *mut Z42Module = ptr::null_mut();
        assert_eq!(
            unsafe { z42_host_load_bytes(host, ptr::null(), zbc_bytes.as_ptr(), zbc_bytes.len(), &mut module) },
            Z42HostStatus::Ok
        );
        let fqn = CString::new("Embedding.Hello.MultiLine").unwrap();
        let mut entry: *mut Z42Entry = ptr::null_mut();
        assert_eq!(
            unsafe { z42_host_resolve_entry(host, module, fqn.as_ptr(), &mut entry) },
            Z42HostStatus::Ok
        );
        let mut result = z42_abi::Z42Value { tag: u32::MAX, reserved: 0, payload: 0 };
        let status = unsafe { z42_host_invoke(entry, ptr::null(), 0, &mut result) };
        let _ = tx.send(status);
    });
    let status = rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("invoke deadlocked: a sink callback re-entering the host API never returned");
    // The module stays alive for the rest of the call; the host is gone after it.
    assert_eq!(status, Z42HostStatus::Ok);
    assert_eq!(unsafe { z42_host_shutdown(current_host()) }, Z42HostStatus::NotInit);
}

/// runtime-audit P0-4: unbounded recursion is a fatal VM error. `z42_host_invoke`
/// returns `Z42_HOST_ERR_FATAL` with the report; the z42 `catch` / `finally` around
/// the recursion never run.
#[test]
#[cfg(feature = "z42-test-fixtures")]
fn invoke_deep_recursion_is_fatal() {
    let _g = test_lock();
    reset_host();
    let other = crate::vm::VmContext::new();
    let _ = crate::exec::stack_guard::fatal_error(&other, "independent VM");

    let capture: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    with_hello_session(&capture, |host, module| {
        let fqn = CString::new("Embedding.Hello.Deep").unwrap();
        let mut entry: *mut Z42Entry = ptr::null_mut();
        assert_eq!(
            unsafe { z42_host_resolve_entry(host, module, fqn.as_ptr(), &mut entry) },
            Z42HostStatus::Ok
        );
        let mut result = z42_abi::Z42Value { tag: u32::MAX, reserved: 0, payload: 0 };
        let status = unsafe { z42_host_invoke(entry, ptr::null(), 0, &mut result) };
        assert_eq!(status, Z42HostStatus::Fatal);
        let msg = unsafe { CStr::from_ptr(z42_host_last_error(ptr::null_mut()).message) }
            .to_string_lossy()
            .into_owned();
        assert!(msg.contains("stack overflow"), "unexpected message: {msg}");
        assert!(msg.contains("Embedding.Hello.Down"), "no z42 frames in: {msg}");
    });
    let out = String::from_utf8_lossy(&capture.lock().unwrap()).into_owned();
    assert!(!out.contains("caught") && !out.contains("finally"), "a handler ran: {out}");
    assert!(crate::exec::stack_guard::take_report(&other).unwrap().contains("independent VM"));
}

#[test]
fn load_cannot_publish_after_resolver_replaces_the_session() {
    let _g = test_lock();
    reset_host();
    unsafe extern "C" fn restart(
        _: *const super::Z42FileRequest, _: *mut super::Z42FileWriter, _: *mut c_void,
    ) -> i32 {
        assert_eq!(unsafe { z42_host_shutdown(current_host()) }, Z42HostStatus::Ok);
        start_host(&default_config());
        0
    }

    let cfg = Z42HostConfig { file_resolver: Some(restart), ..default_config() };
    let handle = start_host(&cfg);
    let bytes = crate::loader::test_support::empty_zbc();
    let mut module = ptr::null_mut();
    let status = unsafe { z42_host_load_bytes(handle, ptr::null(), bytes.as_ptr(), bytes.len(), &mut module) };
    assert_eq!(status, Z42HostStatus::NotInit);
    assert!(module.is_null());
    let new_host = current_host();
    assert_ne!(handle, new_host);
    assert_eq!(unsafe { z42_host_load_bytes(new_host, ptr::null(), bytes.as_ptr(), bytes.len(), &mut module) }, Z42HostStatus::Ok);
    assert_eq!(unsafe { z42_host_shutdown(new_host) }, Z42HostStatus::Ok);
}

fn start_host(cfg: &Z42HostConfig) -> *mut Z42Host {
    let mut host = ptr::null_mut();
    assert_eq!(unsafe { z42_host_initialize(cfg, &mut host) }, Z42HostStatus::Ok);
    host
}

#[test]
fn a_module_handle_does_not_alias_a_reinitialized_session() {
    let _g = test_lock();
    reset_host();
    let cfg = default_config();
    let old = start_host(&cfg);
    let bytes = crate::loader::test_support::empty_zbc();
    let mut module = ptr::null_mut();
    assert_eq!(unsafe { z42_host_load_bytes(old, ptr::null(), bytes.as_ptr(), bytes.len(), &mut module) }, Z42HostStatus::Ok);
    assert_eq!(unsafe { z42_host_shutdown(old) }, Z42HostStatus::Ok);

    let new = start_host(&cfg);
    let mut new_module = ptr::null_mut();
    assert_eq!(unsafe { z42_host_load_bytes(new, ptr::null(), bytes.as_ptr(), bytes.len(), &mut new_module) }, Z42HostStatus::Ok);
    assert_ne!(module, new_module);
    let fqn = CString::new("Missing.Main").unwrap();
    assert_eq!(unsafe { z42_host_resolve_entry(new, module, fqn.as_ptr(), ptr::null_mut()) }, Z42HostStatus::NotInit);
    assert_eq!(unsafe { z42_host_shutdown(old) }, Z42HostStatus::NotInit);
    assert_eq!(unsafe { z42_host_shutdown(new) }, Z42HostStatus::Ok);
}

#[test]
#[cfg(feature = "z42-test-fixtures")]
fn an_entry_handle_does_not_alias_a_reinitialized_session() {
    let _g = test_lock();
    reset_host();
    let capture = Mutex::new(Vec::new());
    let fqn = CString::new("Embedding.Hello.Main").unwrap();
    let resolve = |host, module| {
        let mut entry = ptr::null_mut();
        assert_eq!(
            unsafe { z42_host_resolve_entry(host, module, fqn.as_ptr(), &mut entry) },
            Z42HostStatus::Ok
        );
        entry
    };
    let old_entry = with_hello_session(&capture, resolve);
    with_hello_session(&capture, |host, module| {
        let new_entry = resolve(host, module);
        assert_ne!(old_entry, new_entry);
        assert_eq!(
            unsafe { z42_host_invoke(old_entry, ptr::null(), 0, ptr::null_mut()) },
            Z42HostStatus::NotInit
        );
        assert_eq!(
            unsafe { z42_host_invoke(new_entry, ptr::null(), 0, ptr::null_mut()) },
            Z42HostStatus::Ok
        );
    });
}

#[test]
fn rust_host_uses_the_shared_session_and_its_own_error_channel() {
    use super::rust::{HostExecMode, Host, HostConfig, HostError};
    let _g = test_lock();
    reset_host();
    let host = Host::new(HostConfig { exec_mode: HostExecMode::Interp, ..Default::default() }).unwrap();
    let mut c_host = ptr::null_mut();
    assert_eq!(unsafe { z42_host_initialize(&default_config(), &mut c_host) }, Z42HostStatus::AlreadyInit);
    let module = host.load_zbc(&crate::loader::test_support::empty_zbc()).unwrap();
    assert!(matches!(host.resolve_entry(&module, "Missing.Main"), Err(HostError::EntryNotFound(_))));
    let c_error = unsafe { z42_host_last_error(ptr::null_mut()) };
    assert_eq!(c_error.code, Z42HostStatus::AlreadyInit.as_code());
    drop(host);
    let new = start_host(&default_config());
    assert_eq!(unsafe { z42_host_shutdown(new) }, Z42HostStatus::Ok);
}

fn packed_zpkg(name: &str, dependencies: &[&str]) -> Vec<u8> {
    use crate::zpkg::format::{ZPKG_MAGIC, ZPKG_VERSION_MAJOR, ZPKG_VERSION_MINOR};

    let mut meta = Vec::new();
    for field in [name, "0.1", ""] {
        meta.extend_from_slice(&(field.len() as u16).to_le_bytes());
        meta.extend_from_slice(field.as_bytes());
    }
    // Each fixture string uses one dictionary segment. Shared is pool slot zero.
    let pool: Vec<_> = std::iter::once("Shared").chain(dependencies.iter().copied()).collect();
    let mut strs = (pool.len() as u32).to_le_bytes().to_vec();
    for name in &pool {
        strs.push(name.len() as u8);
        strs.extend_from_slice(name.as_bytes());
    }
    strs.extend_from_slice(&(pool.len() as u32).to_le_bytes());
    for index in 0..pool.len() {
        strs.extend([1, index as u8]);
    }

    let mut deps = (dependencies.len() as u32).to_le_bytes().to_vec();
    for index in 1..=dependencies.len() {
        deps.extend_from_slice(&(index as u32).to_le_bytes());
        deps.extend_from_slice(&0u32.to_le_bytes()); // no symbols
    }
    let nspc = b"\x01\0\0\0\0\0\0\0";
    // One empty module (6-byte MODS header: ns u32 + fn_count u16)
    // with a four-byte FUNC section containing a zero count.
    let mut mods = 1u32.to_le_bytes().to_vec();
    mods.extend_from_slice(&[0; 6]);
    mods.extend_from_slice(&4u32.to_le_bytes());
    mods.extend_from_slice(&[0; 16]);
    let sections: [(&[u8; 4], &[u8]); 5] = [
        (b"META", &meta), (b"STRS", &strs), (b"NSPC", nspc), (b"DEPS", &deps), (b"MODS", &mods),
    ];
    let mut bytes = ZPKG_MAGIC.to_vec();
    bytes.extend_from_slice(&ZPKG_VERSION_MAJOR.to_le_bytes());
    bytes.extend_from_slice(&ZPKG_VERSION_MINOR.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&(sections.len() as u16).to_le_bytes());
    bytes.extend_from_slice(&[0; 4]);
    let mut offset = 16 + sections.len() as u32 * 12;
    for (tag, data) in sections {
        bytes.extend_from_slice(tag);
        bytes.extend_from_slice(&offset.to_le_bytes());
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in sections {
        bytes.extend_from_slice(data);
    }
    bytes
}

#[test]
fn managed_package_load_resolves_new_dependencies_through_the_host() {
    use std::sync::Arc;

    #[derive(Default)]
    struct Files(Mutex<Vec<String>>);

    impl super::FileResolver for Files {
        fn resolve(&self, name: &str, kind: super::FileKind) -> anyhow::Result<Option<Vec<u8>>> {
            assert_eq!(kind, super::FileKind::Zpkg);
            self.0.lock().unwrap().push(name.into());
            let bytes = match name {
                "z42.core.zbin" => packed_zpkg("z42.core", &[]),
                "late.zbin" => packed_zpkg("late", &["shared.zbin"]),
                "shared.zbin" => packed_zpkg("shared", &[]),
                _ => return Ok(None),
            };
            Ok(Some(bytes))
        }
    }

    let files = Arc::new(Files::default());
    let fs = Arc::new(crate::pal::fs::MemoryFs::new());
    fs.mount("/tests/plugin.zbin", packed_zpkg("plugin", &["late.zbin"]));
    fs.mount("/tests/absent.zbin", b"must not read from the VFS".to_vec());
    let program = super::LoadedProgram::load_bytes(
        &packed_zpkg("app", &[]),
        super::LoadOptions {
            mode: crate::zpkg::ExecMode::Interp,
            vfs: fs,
            file_resolver: Some(files.clone()),
            ..Default::default()
        },
    ).unwrap();
    let loader = program.context().loader();

    loader.load_module_into_vm("/tests/plugin.zbin").unwrap();
    loader.load_module_bytes_into_vm(&packed_zpkg("another", &["late.zbin", "absent.zbin"])).unwrap();

    assert!(loader.search_dirs_snapshot().is_empty());
    assert_eq!(
        files.0.lock().unwrap().as_slice(),
        ["z42.core.zbin", "late.zbin", "shared.zbin", "absent.zbin"],
    );
}

#[test]
fn file_resolver_loads_configs_and_same_namespace_packages_by_name() {
    unsafe extern "C" fn resolve_file(
        request: *const Z42FileRequest,
        writer: *mut Z42FileWriter,
        context: *mut c_void,
    ) -> i32 {
        let request = unsafe { &*request };
        let name = unsafe { CStr::from_ptr(request.file_name) }.to_str().unwrap();
        let calls = unsafe { &mut *context.cast::<Vec<(String, u32)>>() };
        calls.push((name.to_owned(), request.kind));
        let mut bytes = match name {
            "entry.runtimeconfig.toml" => b"[properties]".to_vec(),
            "z42.core.zbin" => packed_zpkg("z42.core", &[]),
            "a.zbin" => packed_zpkg("a", &["extra.zbin"]),
            "b.zbin" => packed_zpkg("b", &["extra.zbin"]),
            "extra.zbin" => packed_zpkg("extra", &[]),
            "bad.runtimeconfig.toml" => vec![0xff],
            _ => return 0,
        };
        let write = unsafe { z42_host_file_write(writer, bytes.as_ptr(), bytes.len()) };
        bytes.fill(0);
        std::hint::black_box(bytes);
        if write == Z42HostStatus::Ok { 1 } else { -1 }
    }

    let _guard = test_lock();
    reset_host();
    let mut config = default_config();
    let mut calls = Vec::<(String, u32)>::new();
    config.file_resolver = Some(resolve_file);
    config.file_resolver_user_data = (&mut calls as *mut Vec<_>).cast();
    config.struct_size = std::mem::offset_of!(Z42HostConfig, file_resolver_user_data) as u32;
    let (validated, _) = unsafe { c_config::validate(&config) }.unwrap();
    assert!(validated.file_resolver.is_none());
    config.struct_size = std::mem::size_of::<Z42HostConfig>() as u32;

    let mut host = ptr::null_mut();
    assert_eq!(unsafe { z42_host_initialize(&config, &mut host) }, Z42HostStatus::Ok);
    let mut module = ptr::null_mut();
    let entry = packed_zpkg("entry", &["a.zbin", "b.zbin"]);
    let status = unsafe {
        z42_host_load_bytes(host, c"entry.zbin".as_ptr(), entry.as_ptr(), entry.len(), &mut module)
    };
    let error = unsafe { z42_host_last_error(host) };
    assert_eq!(status, Z42HostStatus::Ok, "{}", if error.message.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(error.message) }.to_string_lossy().into_owned()
    });
    let expected = [
        ("entry.runtimeconfig.toml", FileKind::RuntimeConfig),
        ("z42.core.zbin", FileKind::Zpkg),
        ("a.zbin", FileKind::Zpkg),
        ("b.zbin", FileKind::Zpkg),
        ("extra.zbin", FileKind::Zpkg),
    ];
    assert_eq!(calls, expected.map(|(name, kind)| (name.to_owned(), kind as u32)));

    let status = unsafe {
        z42_host_load_bytes(host, c"bad.zbin".as_ptr(), entry.as_ptr(), entry.len(), &mut module)
    };
    assert_eq!(status, Z42HostStatus::BadZbc);
    assert!(module.is_null());
    assert_eq!(unsafe { z42_host_shutdown(host) }, Z42HostStatus::Ok);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn resolver_sidecars_belong_to_each_vm() {
    use std::process::Command;
    use crate::corelib::core::{appprops, runtime_config as queries};
    use crate::gc::GcMode;

    unsafe extern "C" fn resolve(
        request: *const Z42FileRequest, writer: *mut Z42FileWriter, _: *mut std::ffi::c_void,
    ) -> i32 {
        let request = unsafe { &*request };
        let name = unsafe { CStr::from_ptr(request.file_name) }.to_str().unwrap();
        let data: &[u8] = match (name, request.kind) {
            ("first.zbin" | "second.zbin" | "default.zbin" | "invalid.zbin", kind)
                if kind == FileKind::Zpkg as u32 =>
            {
                include_bytes!("../../../compiler/z42.binary/tests/fixtures/zpkg-format/packed-minimal/source.zbin")
            }
            ("first.runtimeconfig.toml", kind) if kind == FileKind::RuntimeConfig as u32 => {
                b"[runtime]\nthread-stack-bytes = 12582912\ngc-mode = \"stw\"\nno-fusion = true\n[properties]\nlabel = \"first\"\n"
            }
            ("second.runtimeconfig.toml", kind) if kind == FileKind::RuntimeConfig as u32 => {
                b"[runtime]\nthread-stack-bytes = 8388608\ngc-mode = \"generational\"\nno-fusion = false\n[properties]\nlabel = \"second\"\n"
            }
            ("invalid.runtimeconfig.toml", kind) if kind == FileKind::RuntimeConfig as u32 => {
                b"[runtime"
            }
            _ => return 0,
        };
        if unsafe { super::z42_host_file_write(writer, data.as_ptr(), data.len()) } == Z42HostStatus::Ok { 1 } else { -1 }
    }

    const CHILD: &str = "Z42_EMBEDDED_SIDECAR_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let config = Z42HostConfig {
            file_resolver: Some(resolve),
            ..default_config()
        };
        let (validated, sinks) = unsafe { c_config::validate(&config) }.unwrap();
        let default_stack = crate::config::runtime_config().vm_thread_stack_size();
        let cache = crate::loader::ImageCache::default();
        let load = |name| {
            LoadedProgram::load_resolved_app(name, validated.load_options(), &cache, &sinks)
        };
        let first = load("first.zbin").unwrap();
        let error = load("invalid.zbin").err().expect("invalid sidecar must fail loading");
        assert!(format!("{error:#}").contains("invalid.runtimeconfig.toml"));
        let second = load("second.zbin").unwrap();
        let default = load("default.zbin").unwrap();
        let check = |program: &LoadedProgram, label: &str, mode, size, no_fusion| {
            let ctx = program.context();
            assert_eq!(appprops::app_prop(ctx, "label").as_deref(), Some(label));
            assert_eq!(ctx.heap().mode(), mode);
            assert_eq!(program.thread_stack_size(), size);
            assert_eq!(queries::cfg_get(ctx, "no-fusion").as_deref(), Some(no_fusion));
            assert_eq!(queries::cfg_source(ctx, "thread-stack-bytes"), "app-config");
        };
        check(&first, "first", GcMode::StwMarkSweep, 12 * 1024 * 1024, "true");
        check(&second, "second", GcMode::GenerationalMarkSweep, 8 * 1024 * 1024, "false");
        assert_eq!(appprops::app_props_toml(default.context()), None);
        assert_eq!(default.thread_stack_size(), default_stack);
        assert_eq!(cache.len(), 1);
        assert!(std::sync::Arc::ptr_eq(
            &first.module().functions[0].shared_definition(),
            &second.module().functions[0].shared_definition(),
        ));
        let core = first.context().core_arc();
        std::thread::spawn(move || {
            let worker = crate::vm::VmContext::new_with_core(core);
            assert_eq!(appprops::app_prop(&worker, "label").as_deref(), Some("first"));
            assert_eq!(queries::cfg_source(&worker, "thread-stack-bytes"), "app-config");
            assert_eq!(worker.heap().mode(), GcMode::StwMarkSweep);
        }).join().unwrap();

        let mut host = ptr::null_mut();
        assert_eq!(unsafe { super::z42_host_initialize(&config, &mut host) }, Z42HostStatus::Ok);
        let status = unsafe {
            super::z42_host_run_app(
                host, c"second.zbin".as_ptr(), c"Missing.Main".as_ptr(), 0, ptr::null(),
            )
        };
        assert_eq!(status, Z42HostStatus::EntryNotFound);
        assert_eq!(crate::config::runtime_config().vm_thread_stack_size(), default_stack);
        assert_eq!(unsafe { super::z42_host_shutdown(host) }, Z42HostStatus::Ok);
        return;
    }

    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "host::embedding_tests::resolver_sidecars_belong_to_each_vm",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env_remove("Z42_CONFIG")
        .env_remove("Z42_APP_CONFIG")
        .env_remove("Z42_THREAD_STACK_BYTES")
        .env_remove("Z42_GC_MODE")
        .env_remove("Z42_NO_FUSION")
        .env_remove("Z42_SAMPLE_HZ")
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
}

#[test]
fn aot_exec_mode_matches_build_capability() {
    assert_eq!(
        super::session::mode_supported(Some(super::ExecMode::Aot)),
        cfg!(all(feature = "aot", z42_aot_supported))
    );
}
