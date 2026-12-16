//! wasm32 host adapter. JS owns the buffers it requests, while callbacks borrow
//! guest memory only for the duration of the synchronous host call.
use std::{
    ffi::c_void,
    sync::{Arc, OnceLock},
};
use z42::{host::*, pal::fs::MemoryFs};

#[link(wasm_import_module = "z42")]
unsafe extern "C" {
    fn stdout(data: *const std::ffi::c_char, len: usize, ctx: *mut c_void);
    fn stderr(data: *const std::ffi::c_char, len: usize, ctx: *mut c_void);
    fn resolve(req: *const Z42FileRequest, writer: *mut c_void, ctx: *mut c_void) -> i32;
    fn receive(data: *const u8, len: usize);
}

fn fs() -> &'static Arc<MemoryFs> {
    static FS: OnceLock<Arc<MemoryFs>> = OnceLock::new();
    FS.get_or_init(|| Arc::new(MemoryFs::new()))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn z42_web_open(out: *mut *mut Z42Host) -> Z42HostStatus {
    let cfg = Z42HostConfig {
        abi_version: Z42_HOST_ABI_VERSION,
        struct_size: size_of::<Z42HostConfig>() as u32,
        exec_mode: Z42ExecMode::Interp as i32,
        stdout_sink: Some(stdout),
        stderr_sink: Some(stderr),
        sink_user_data: std::ptr::null_mut(),
        file_resolver: Some(resolve_file),
        file_resolver_user_data: std::ptr::null_mut(),
    };
    let result = unsafe { z42_host_initialize(&cfg, out) };
    if result as i32 != 0 {
        return result;
    }
    let status = install_vfs(fs().clone());
    if status as i32 != 0 {
        unsafe {
            z42_host_shutdown(*out);
        }
    }
    status
}

// Return 8-byte aligned storage for Z42Value as well as byte arrays.
#[unsafe(no_mangle)]
extern "C" fn z42_web_alloc(n: usize) -> *mut u64 {
    Box::into_raw(vec![0u64; n.div_ceil(8)].into_boxed_slice()).cast()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn z42_web_free(p: *mut u64, n: usize) {
    unsafe {
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
            p,
            n.div_ceil(8),
        )))
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn z42_web_asset(
    path: *const std::ffi::c_char,
    data: *const u8,
    len: usize,
) -> i32 {
    let Ok(name) = unsafe { std::ffi::CStr::from_ptr(path) }.to_str() else {
        return 3;
    };
    if data.is_null() {
        let Ok(bytes) = fs().read(name) else {
            return 30;
        };
        unsafe { receive(bytes.as_ptr(), bytes.len()) };
    } else {
        fs().mount(
            name,
            unsafe { std::slice::from_raw_parts(data, len) }.to_vec(),
        );
    }
    0
}

unsafe extern "C" fn resolve_file(
    req: *const Z42FileRequest,
    writer: *mut Z42FileWriter,
    ctx: *mut c_void,
) -> i32 {
    // SAFETY: The JS resolver forwards this opaque writer only to z42_host_file_write.
    unsafe { resolve(req, writer.cast(), ctx) }
}
