//! Host embedding C ABI types and constants mirroring `include/z42_host.h`.
//!
//! `z42-abi` is the single Rust source of truth for the host C ABI surface.
//! Runtime session implementation and `#[unsafe(no_mangle)]` entry points live
//! in `z42::host`.

use core::ffi::{c_char, c_void};

/// Wire-compatible version of `Z42_HOST_ABI_VERSION` from `include/z42_host.h`.
pub const Z42_HOST_ABI_VERSION: u32 = 5;

// ── Opaque handles ──────────────────────────────────────────────────────────

/// Opaque token for the currently initialized embedding session (`struct Z42Host`).
#[repr(C)]
pub struct Z42Host {
    _private: [u8; 0],
}

/// Opaque loaded-module token (`struct Z42Module`).
#[repr(C)]
pub struct Z42Module {
    _private: [u8; 0],
}

/// Opaque resolved-entry token (`struct Z42Entry`).
#[repr(C)]
pub struct Z42Entry {
    _private: [u8; 0],
}

/// Opaque byte writer passed into `Z42FileResolverFn` (`struct Z42FileWriter`).
#[repr(C)]
pub struct Z42FileWriter {
    _private: [u8; 0],
}

pub type Z42HostRef = *mut Z42Host;
pub type Z42ModuleRef = *mut Z42Module;
pub type Z42EntryRef = *mut Z42Entry;

// ── Execution mode ──────────────────────────────────────────────────────────

/// Execution tier selection (`enum Z42ExecMode`).
#[repr(i32)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Z42ExecMode {
    Default = 0,
    Interp = 1,
    Jit = 2,
    Aot = 3,
    AotJit = 4,
    AotInterp = 5,
}

impl Z42ExecMode {
    /// Convert from a raw C enum value (`i32`). Unknown values map to `None`.
    pub const fn from_raw(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::Default),
            1 => Some(Self::Interp),
            2 => Some(Self::Jit),
            3 => Some(Self::Aot),
            4 => Some(Self::AotJit),
            5 => Some(Self::AotInterp),
            _ => None,
        }
    }
}

// ── File resolver protocol ──────────────────────────────────────────────────

/// Logical file kinds for `Z42FileRequest.kind`.
pub const Z42_FILE_KIND_ZPKG: u32 = 1;
pub const Z42_FILE_KIND_ZBC: u32 = 2;
pub const Z42_FILE_KIND_RUNTIME_CONFIG: u32 = 3;

/// Return statuses from `Z42FileResolverFn`.
pub const Z42_FILE_STATUS_ERROR: i32 = -1;
pub const Z42_FILE_STATUS_NOT_FOUND: i32 = 0;
pub const Z42_FILE_STATUS_FOUND: i32 = 1;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct Z42FileRequest {
    pub struct_size: u32,
    pub kind: u32,
    pub file_name: *const c_char,
}

// ── Callbacks ───────────────────────────────────────────────────────────────

/// Non-null stdout / stderr write sink function pointer.
pub type Z42WriteSinkCallbackFn =
    unsafe extern "C" fn(bytes: *const c_char, length: usize, user_data: *mut c_void);

/// Nullable `Z42WriteSinkFn` callback (`None` selects the host default stream).
pub type Z42WriteSinkFn = Option<Z42WriteSinkCallbackFn>;

/// Non-null file resolver function pointer.
pub type Z42FileResolverCallbackFn = unsafe extern "C" fn(
    request: *const Z42FileRequest,
    writer: *mut Z42FileWriter,
    user_data: *mut c_void,
) -> i32;

/// Nullable `Z42FileResolverFn` callback.
pub type Z42FileResolverFn = Option<Z42FileResolverCallbackFn>;

/// Static-embedding breakpoint notification callback (`Z42BreakpointFn`).
pub type Z42BreakpointFn = unsafe extern "C" fn(
    cookie: usize,
    file: *const u8,
    file_len: usize,
    line: u32,
    column: u32,
    function_name: *const u8,
    function_len: usize,
);

// ── Configuration ───────────────────────────────────────────────────────────

/// C ABI layout of `Z42HostConfig` (`abi_version` fixed at offset 0).
///
/// `struct_size` is `sizeof(Z42HostConfig)` as compiled by the caller.
/// Required fields end at `sink_user_data`; trailing optional fields are read
/// only when covered by `struct_size`.
#[repr(C)]
pub struct Z42HostConfig {
    pub abi_version: u32,
    pub struct_size: u32,

    pub exec_mode: i32,
    pub stdout_sink: Z42WriteSinkFn,
    pub stderr_sink: Z42WriteSinkFn,
    pub sink_user_data: *mut c_void,

    pub file_resolver: Z42FileResolverFn,
    pub file_resolver_user_data: *mut c_void,
}

/// Required configuration prefix size (`Z42_HOST_CONFIG_MIN_SIZE`).
pub const Z42_HOST_CONFIG_MIN_SIZE: usize = core::mem::offset_of!(Z42HostConfig, file_resolver);

// ── Status codes ────────────────────────────────────────────────────────────

/// Status code returned from every `z42_host_*` entry point (`enum Z42HostStatus`).
#[repr(i32)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Z42HostStatus {
    Ok = 0,

    AlreadyInit = 1,
    NotInit = 2,
    BadConfig = 3,
    FeatureOff = 4,

    BadZbc = 10,

    EntryNotFound = 20,
    ArgMismatch = 21,

    VmException = 30,
    /// Fatal VM error (stack overflow): not catchable by z42 code; the VM must
    /// be shut down.
    Fatal = 31,

    Internal = 99,
}

impl Z42HostStatus {
    /// Numeric code surfaced through `Z42Error.code`.
    pub const fn as_code(self) -> u32 {
        self as i32 as u32
    }
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
