//! C ABI for host sessions, program loading and managed invocation.

use super::{c_config, c_marshal, session};
#[cfg(all(target_arch = "wasm32", feature = "static-embedding"))]
use super::{Z42ExecMode, Z42FileRequest, Z42_HOST_ABI_VERSION, install_vfs};
#[cfg(all(target_arch = "wasm32", feature = "static-embedding"))]
use crate::pal::fs::Vfs;

use std::os::raw::{c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use super::c_error::{clear_error, set_error, snapshot_last_error};
use super::{
    Z42Entry, Z42Error, Z42FileWriter, Z42Host, Z42HostConfig, Z42HostStatus, Z42Module, Z42Value,
    Z42WriteSinkFn,
};

/// Wrap an extern "C" function body so a Rust panic becomes
/// `Z42_HOST_ERR_INTERNAL` with a stable message rather than UB.
fn guard<F>(f: F) -> Z42HostStatus
where
    F: FnOnce() -> Z42HostStatus,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(status) => status,
        Err(_) => set_error(
            Z42HostStatus::Internal,
            "z42_host: internal panic crossed FFI boundary",
        ),
    }
}

fn respond<T>(
    operation: &str,
    result: Result<T, session::Failure>,
    publish: impl FnOnce(T),
) -> Z42HostStatus {
    match result {
        Ok(value) => {
            publish(value);
            clear_error();
            Z42HostStatus::Ok
        }
        Err(error) => set_error(error.status, format!("{operation}: {}", error.message)),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_initialize(
    cfg: *const Z42HostConfig,
    out_host: *mut *mut Z42Host,
) -> Z42HostStatus {
    guard(|| {
        if out_host.is_null() {
            return set_error(
                Z42HostStatus::BadConfig,
                "z42_host_initialize: out_host pointer is NULL",
            );
        }
        unsafe { *out_host = ptr::null_mut() };
        let (config, sinks) = match unsafe { c_config::validate(cfg) } {
            Ok(resolved) => resolved,
            Err(error) => return classify_config_error(error),
        };
        respond(
            "z42_host_initialize",
            session::initialize(config, sinks),
            |token| {
                unsafe { *out_host = token as *mut Z42Host };
            },
        )
    })
}

#[unsafe(no_mangle)]
/// # Safety
/// out_host must point to writable handle storage.
pub unsafe extern "C" fn z42_host_initialize_desktop(out_host: *mut *mut Z42Host) -> Z42HostStatus {
    guard(|| {
        if out_host.is_null() {
            return set_error(Z42HostStatus::BadConfig, "desktop host: missing output handle");
        }
        unsafe { *out_host = ptr::null_mut() };
        let config = match super::desktop::configuration() {
            Ok(config) => config,
            Err(error) => return set_error(Z42HostStatus::BadConfig, format!("{error:#}")),
        };
        respond("z42_host_initialize_desktop", session::initialize(config, Default::default()),
            |token| unsafe { *out_host = token as *mut Z42Host })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_shutdown(host: *mut Z42Host) -> Z42HostStatus {
    guard(|| {
        if host.is_null() {
            return set_error(
                Z42HostStatus::BadConfig,
                "z42_host_shutdown: host handle is NULL",
            );
        }
        respond("z42_host_shutdown", session::shutdown(host as usize), |_| {})
    })
}

#[cfg(all(target_arch = "wasm32", feature = "static-embedding", feature = "debugger-hooks"))]
#[unsafe(no_mangle)]
unsafe extern "C" fn z42_web_breakpoint(host: *mut Z42Host, file: *const c_char, line: u32) -> Z42HostStatus {
    unsafe extern "C" fn notify(_: usize, file: *const u8, size: usize, line: u32, column: u32, name: *const u8, len: usize) {
        #[link(wasm_import_module = "z42")]
        unsafe extern "C" {
            fn debug_stop(file: *const u8, size: usize, line: u32, column: u32, name: *const u8, len: usize);
        }
        unsafe { debug_stop(file, size, line, column, name, len); }
    }
    unsafe { z42_host_add_breakpoint(host, file, line, Some(notify), 0) }
}

#[cfg(all(target_arch = "wasm32", feature = "static-embedding"))]
#[unsafe(no_mangle)]
extern "C" fn z42_web_set_clock(now: extern "C" fn() -> f64) {
    let _ = crate::pal::time::HOST_WALL_MS.set(now);
}

#[cfg(all(target_arch = "wasm32", feature = "static-embedding"))]
fn web_fs() -> &'static std::sync::Arc<crate::pal::fs::MemoryFs> {
    static FS: std::sync::OnceLock<std::sync::Arc<crate::pal::fs::MemoryFs>> = std::sync::OnceLock::new();
    FS.get_or_init(|| std::sync::Arc::new(crate::pal::fs::MemoryFs::with_directories()))
}

/// # Safety
/// The callback lives for the module lifetime, writes only the requested bytes
/// synchronously and accepts (null, 0) as a provider probe.
#[cfg(all(target_arch = "wasm32", feature = "static-embedding"))]
#[unsafe(no_mangle)]
unsafe extern "C" fn z42_web_set_random(fill: crate::pal::random::HostRandom) {
    // SAFETY: the Web adapter handles the probe without touching linear memory.
    if unsafe { fill(std::ptr::null_mut(), 0) } == 0 {
        let _ = crate::pal::random::HOST_RANDOM.set(fill);
    }
}

#[cfg(all(target_arch = "wasm32", feature = "static-embedding"))]
unsafe extern "C" fn web_resolve_file(
    req: *const Z42FileRequest,
    writer: *mut Z42FileWriter,
    ctx: *mut std::ffi::c_void,
) -> i32 {
    #[link(wasm_import_module = "z42")]
    unsafe extern "C" {
        fn resolve(req: *const Z42FileRequest, writer: *mut std::ffi::c_void, ctx: *mut std::ffi::c_void) -> i32;
    }
    // SAFETY: The JS resolver forwards this opaque writer only to z42_host_file_write.
    unsafe { resolve(req, writer.cast(), ctx) }
}

/// # Safety
/// `out` must be a valid writable pointer to a `*mut Z42Host`.
#[cfg(all(target_arch = "wasm32", feature = "static-embedding"))]
#[unsafe(no_mangle)]
unsafe extern "C" fn z42_web_open(out: *mut *mut Z42Host) -> Z42HostStatus {
    #[link(wasm_import_module = "z42")]
    unsafe extern "C" {
        fn stdout(data: *const c_char, len: usize, ctx: *mut std::ffi::c_void);
        fn stderr(data: *const c_char, len: usize, ctx: *mut std::ffi::c_void);
    }
    let cfg = Z42HostConfig {
        abi_version: Z42_HOST_ABI_VERSION,
        struct_size: size_of::<Z42HostConfig>() as u32,
        exec_mode: Z42ExecMode::Interp as i32,
        stdout_sink: Some(stdout),
        stderr_sink: Some(stderr),
        sink_user_data: std::ptr::null_mut(),
        file_resolver: Some(web_resolve_file),
        file_resolver_user_data: std::ptr::null_mut(),
    };
    let result = unsafe { z42_host_initialize(&cfg, out) };
    if result as i32 != 0 {
        return result;
    }
    let status = install_vfs(web_fs().clone());
    if status as i32 != 0 {
        unsafe {
            z42_host_shutdown(*out);
        }
    }
    status
}

// Return 8-byte aligned storage for Z42Value as well as byte arrays.
#[cfg(all(target_arch = "wasm32", feature = "static-embedding"))]
#[unsafe(no_mangle)]
extern "C" fn z42_web_alloc(n: usize) -> *mut u64 {
    Box::into_raw(vec![0u64; n.div_ceil(8)].into_boxed_slice()).cast()
}

/// # Safety
/// `p` must have been returned by `z42_web_alloc(n)` and not yet freed.
#[cfg(all(target_arch = "wasm32", feature = "static-embedding"))]
#[unsafe(no_mangle)]
unsafe extern "C" fn z42_web_free(p: *mut u64, n: usize) {
    unsafe {
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
            p,
            n.div_ceil(8),
        )))
    }
}

/// # Safety
/// `path` must be a NUL-terminated UTF-8 string; if `data` is non-null, it must be valid for `len` bytes.
#[cfg(all(target_arch = "wasm32", feature = "static-embedding"))]
#[unsafe(no_mangle)]
unsafe extern "C" fn z42_web_asset(
    path: *const c_char,
    data: *const u8,
    len: usize,
) -> i32 {
    #[link(wasm_import_module = "z42")]
    unsafe extern "C" {
        fn receive(data: *const u8, len: usize);
    }
    let Ok(name) = unsafe { std::ffi::CStr::from_ptr(path) }.to_str() else {
        return 3;
    };
    if data.is_null() {
        let Ok(bytes) = web_fs().read(name) else {
            return 30;
        };
        unsafe { receive(bytes.as_ptr(), bytes.len()) };
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        if web_fs().write_asset(name, bytes).is_err() {
            return 30;
        }
    }
    0
}

/// # Safety
/// Token must point to a NUL-terminated string valid for this call.
#[cfg(all(feature = "static-embedding", feature = "debugger-hooks", not(target_arch = "wasm32")))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_debug_connect(
    host: *mut Z42Host, port: u16, timeout_ms: u32, token: *const c_char,
) -> Z42HostStatus {
    guard(|| {
        if token.is_null() { return set_error(Z42HostStatus::BadConfig, "missing debug token"); }
        let Ok(secret) = unsafe { std::ffi::CStr::from_ptr(token) }.to_str() else {
            return set_error(Z42HostStatus::BadConfig, "invalid debug token");
        };
        let Ok(config) = crate::vm::program::RemoteDebug::new(port, timeout_ms, secret.to_owned()) else {
            return set_error(Z42HostStatus::BadConfig, "invalid debug port, timeout or token");
        };
        respond("z42_host_debug_connect", session::remote_debug(host as usize, config), |_| {})
    })
}

/// # Safety
/// Pass a NUL-terminated UTF-8 file name and a thread-safe callback valid
/// until all program invocations have finished and the host is shut down.
#[cfg(all(feature = "static-embedding", feature = "debugger-hooks"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_add_breakpoint(
    host: *mut Z42Host, file: *const c_char, line: u32,
    callback: Option<session::BreakpointCallback>, cookie: usize,
) -> Z42HostStatus {
    guard(|| {
        if file.is_null() { return set_error(Z42HostStatus::BadConfig, "missing source file"); }
        // SAFETY: The binding owns the input allocation until this function returns.
        let Ok(file) = unsafe { std::ffi::CStr::from_ptr(file) }.to_str() else {
            return set_error(Z42HostStatus::BadConfig, "invalid UTF-8 source file");
        };
        let Some(callback) = callback else { return set_error(Z42HostStatus::BadConfig, "missing breakpoint callback"); };
        respond("z42_host_add_breakpoint", session::breakpoint(host as usize, file, line, callback, cookie), |_| {})
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_load_bytes(
    host: *mut Z42Host,
    name: *const c_char,
    bytes: *const u8,
    length: usize,
    out_module: *mut *mut Z42Module,
) -> Z42HostStatus {
    guard(|| {
        if !out_module.is_null() {
            unsafe { *out_module = ptr::null_mut() };
        }
        let name = if name.is_null() {
            None
        } else {
            match unsafe { std::ffi::CStr::from_ptr(name) }.to_str() {
                Ok(name) if !name.is_empty() => Some(name),
                _ => return set_error(Z42HostStatus::BadConfig, "expected a nonempty UTF-8 file name"),
            }
        };
        let token = host as usize;
        if !matches!(session::current(), Ok(current) if current == token) {
            return set_error(
                Z42HostStatus::NotInit,
                "z42_host_load_bytes: VM is not initialized",
            );
        }
        let bytes = if length == 0 {
            &[]
        } else if bytes.is_null() {
            return set_error(
                Z42HostStatus::BadZbc,
                "z42_host_load_bytes: bytes pointer is NULL but length is non-zero",
            );
        } else {
            unsafe { std::slice::from_raw_parts(bytes, length) }
        };
        respond("z42_host_load_bytes", session::load(token, name, bytes), |module| {
            if !out_module.is_null() {
                unsafe { *out_module = module as *mut Z42Module };
            }
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_file_write(
    writer: *mut Z42FileWriter,
    bytes: *const u8,
    length: usize,
) -> Z42HostStatus {
    let Some(writer) = (unsafe { writer.cast::<c_config::HostFileWriter>().as_mut() }) else {
        return Z42HostStatus::BadConfig;
    };
    let bytes = if length == 0 {
        Some(Vec::new())
    } else {
        unsafe { c_config::copy_resolver_bytes(bytes, length) }
    };
    if writer.submit(bytes) {
        Z42HostStatus::Ok
    } else {
        Z42HostStatus::BadConfig
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_resolve_entry(
    host: *mut Z42Host,
    module: *mut Z42Module,
    fqn: *const c_char,
    out_entry: *mut *mut Z42Entry,
) -> Z42HostStatus {
    guard(|| {
        let token = host as usize;
        if !matches!(session::current(), Ok(current) if current == token) {
            return set_error(
                Z42HostStatus::NotInit,
                "z42_host_resolve_entry: VM is not initialized",
            );
        }
        if !out_entry.is_null() {
            unsafe { *out_entry = ptr::null_mut() };
        }
        if fqn.is_null() {
            return set_error(
                Z42HostStatus::BadConfig,
                "z42_host_resolve_entry: fqn pointer is NULL",
            );
        }
        if module.is_null() {
            return set_error(
                Z42HostStatus::EntryNotFound,
                "z42_host_resolve_entry: module handle is NULL",
            );
        }
        let Ok(fqn) = (unsafe { std::ffi::CStr::from_ptr(fqn) }).to_str() else {
            return set_error(
                Z42HostStatus::BadConfig,
                "z42_host_resolve_entry: fqn is not valid UTF-8",
            );
        };
        respond(
            "z42_host_resolve_entry",
            session::resolve(token, module as usize, fqn),
            |entry| {
                if !out_entry.is_null() {
                    unsafe { *out_entry = entry as *mut Z42Entry };
                }
            },
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_invoke(
    entry: *mut Z42Entry,
    args: *const Z42Value,
    argc: usize,
    out_result: *mut Z42Value,
) -> Z42HostStatus {
    guard(|| {
        let token = match session::current() {
            Ok(token) => token,
            Err(error) => {
                return set_error(error.status, format!("z42_host_invoke: {}", error.message));
            }
        };
        if entry.is_null() {
            return set_error(
                Z42HostStatus::EntryNotFound,
                "z42_host_invoke: entry handle is NULL",
            );
        }
        let args = if argc == 0 {
            &[]
        } else if args.is_null() {
            return set_error(
                Z42HostStatus::ArgMismatch,
                "z42_host_invoke: args pointer is NULL but n is non-zero",
            );
        } else {
            unsafe { std::slice::from_raw_parts(args, argc) }
        };
        let result = c_marshal::invoke(token, entry as usize, args.iter());
        respond("z42_host_invoke", result, |value| {
            if !out_result.is_null() {
                unsafe { *out_result = value };
            }
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_poll(
    host: *mut Z42Host,
    module: *mut Z42Module,
    budget: u32,
    out_processed: *mut u32,
) -> Z42HostStatus {
    guard(|| {
        if !out_processed.is_null() {
            unsafe { *out_processed = 0 };
        }
        let token = host as usize;
        if !matches!(session::current(), Ok(current) if current == token) {
            return set_error(
                Z42HostStatus::NotInit,
                "z42_host_poll: VM is not initialized",
            );
        }
        if module.is_null() {
            return set_error(
                Z42HostStatus::EntryNotFound,
                "z42_host_poll: module handle is NULL",
            );
        }
        respond("z42_host_poll", session::poll(token, module as usize, budget), |n| {
            if !out_processed.is_null() {
                unsafe { *out_processed = n };
            }
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_set_stdout_sink(
    host: *mut Z42Host,
    sink: Z42WriteSinkFn,
    user_data: *mut c_void,
) -> Z42HostStatus {
    guard(|| {
        respond(
            "z42_host_set_stdout_sink",
            session::set_sink(host as usize, false, c_config::output_sink(sink, user_data)),
            |_| {},
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_set_stderr_sink(
    host: *mut Z42Host,
    sink: Z42WriteSinkFn,
    user_data: *mut c_void,
) -> Z42HostStatus {
    guard(|| {
        respond(
            "z42_host_set_stderr_sink",
            session::set_sink(host as usize, true, c_config::output_sink(sink, user_data)),
            |_| {},
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_last_error(_host: *mut Z42Host) -> Z42Error {
    snapshot_last_error()
}

#[cfg(test)]
pub(crate) fn assert_preserves_last_error(operation: impl FnOnce()) {
    let status = unsafe { z42_host_initialize(ptr::null(), ptr::null_mut()) };
    assert_eq!(status, Z42HostStatus::BadConfig);
    let before = unsafe { z42_host_last_error(ptr::null_mut()) };
    assert_eq!(before.code, status.as_code());
    operation();
    let after = unsafe { z42_host_last_error(ptr::null_mut()) };
    assert_eq!((after.code, after.message), (before.code, before.message));
    clear_error();
}

// ── Helpers ─────────────────────────────────────────────────────────────

fn classify_config_error(e: c_config::ConfigError) -> Z42HostStatus {
    use c_config::ConfigError as CE;
    match e {
        CE::NullConfig => set_error(
            Z42HostStatus::BadConfig,
            "z42_host_initialize: cfg pointer is NULL",
        ),
        CE::AbiVersionMismatch { expected, got } => set_error(
            Z42HostStatus::BadConfig,
            format!("z42_host_initialize: abi_version mismatch (expected {expected}, got {got})"),
        ),
        CE::StructTooSmall { min, got } => set_error(
            Z42HostStatus::BadConfig,
            format!(
                "z42_host_initialize: struct_size {got} is smaller than the required configuration prefix ({min} bytes); set it to sizeof(Z42HostConfig)"
            ),
        ),
        CE::UnknownExecMode { raw } => set_error(
            Z42HostStatus::BadConfig,
            format!("z42_host_initialize: unknown exec_mode {raw}"),
        ),
        CE::FeatureOff { mode } => set_error(
            Z42HostStatus::FeatureOff,
            format!(
                "z42_host_initialize: exec_mode {mode:?} requires a feature disabled at compile time"
            ),
        ),
    }
}

/// Run a packed application whose logical name is resolved by the session.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn z42_host_run_app(
    host: *mut Z42Host,
    name: *const c_char,
    entry: *const c_char,
    argc: usize,
    argv: *const *const c_char,
) -> Z42HostStatus {
    guard(|| {
        let bad_input = |message| set_error(Z42HostStatus::BadConfig, message);
        if name.is_null() || argc > isize::MAX as usize / std::mem::size_of::<*const c_char>()
            || (argc != 0 && argv.is_null())
        {
            return bad_input("expected an application name and a valid argument array");
        }
        let Ok(name) = (unsafe { std::ffi::CStr::from_ptr(name) }).to_str() else {
            return bad_input("application name must be UTF-8");
        };
        let entry = if entry.is_null() {
            None
        } else {
            let Ok(entry) = (unsafe { std::ffi::CStr::from_ptr(entry) }).to_str() else {
                return bad_input("entry name must be UTF-8");
            };
            Some(entry)
        };
        let args = if argc == 0 { &[] } else { unsafe { std::slice::from_raw_parts(argv, argc) } };
        let mut arguments = Vec::new();
        if arguments.try_reserve_exact(argc).is_err() {
            return bad_input("too many application arguments");
        }
        for &arg in args {
            if arg.is_null() {
                return bad_input("application arguments must not be NULL");
            }
            let Ok(arg) = (unsafe { std::ffi::CStr::from_ptr(arg) }).to_str() else {
                return bad_input("application arguments must be UTF-8");
            };
            arguments.push(arg.to_owned());
        }
        respond("z42_host_run_app", session::run_app(host as usize, name, entry, arguments), |_| {})
    })
}
