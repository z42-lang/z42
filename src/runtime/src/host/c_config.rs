//! Host configuration: C ABI validation over `z42_abi::host` types.
//!
//! Spec: docs/internals/src/runtime/embedding.md §4.2.

use crate::pal::console::HostSinks;
use std::ffi::CString;
use std::os::raw::c_void;
use std::sync::Arc;
use z42_abi::host::{
    Z42ExecMode, Z42FileRequest, Z42FileResolverCallbackFn, Z42FileWriter, Z42HostConfig,
    Z42WriteSinkFn, Z42_FILE_STATUS_ERROR, Z42_FILE_STATUS_FOUND, Z42_FILE_STATUS_NOT_FOUND,
    Z42_HOST_ABI_VERSION, Z42_HOST_CONFIG_MIN_SIZE,
};

use super::{ExecMode, FileKind, FileResolver, session::{self, SessionConfig}};

/// Stack-owned byte destination backing an opaque `*mut Z42FileWriter` for one
/// synchronous file-resolver callback.
pub(super) struct HostFileWriter {
    bytes: Option<Vec<u8>>,
    failed: bool,
}

impl HostFileWriter {
    pub(super) fn submit(&mut self, bytes: Option<Vec<u8>>) -> bool {
        if self.failed || self.bytes.is_some() || bytes.is_none() {
            self.failed = true;
            return false;
        }
        self.bytes = bytes;
        true
    }
}

struct CFileResolver {
    callback: Z42FileResolverCallbackFn,
    user_data: usize,
}

impl FileResolver for CFileResolver {
    fn resolve(&self, name: &str, kind: FileKind) -> anyhow::Result<Option<Vec<u8>>> {
        let name = CString::new(name)?;
        let request = Z42FileRequest {
            struct_size: size_of::<Z42FileRequest>() as u32,
            kind: kind as u32,
            file_name: name.as_ptr(),
        };
        let mut writer = HostFileWriter { bytes: None, failed: false };
        let opaque_writer = (&mut writer as *mut HostFileWriter).cast::<Z42FileWriter>();
        // SAFETY: request and writer are valid through the synchronous callback.
        let result = unsafe { (self.callback)(&request, opaque_writer, self.user_data as *mut c_void) };
        match (result, writer.bytes, writer.failed) {
            (Z42_FILE_STATUS_FOUND, Some(bytes), false) => Ok(Some(bytes)),
            (Z42_FILE_STATUS_NOT_FOUND, None, false) => Ok(None),
            (Z42_FILE_STATUS_ERROR, _, _) => anyhow::bail!("host file resolver failed"),
            _ => anyhow::bail!("host file resolver returned an invalid status or byte submission"),
        }
    }
}

/// The caller supplies readable, unchanging bytes for the duration of this copy.
pub(super) unsafe fn copy_resolver_bytes(bytes: *const u8, length: usize) -> Option<Vec<u8>> {
    if bytes.is_null() || length == 0 { return None; }
    let mut copy = Vec::new();
    copy.try_reserve_exact(length).ok()?;
    // SAFETY: the caller guarantees readability, and reservation checked the length.
    copy.extend_from_slice(unsafe { std::slice::from_raw_parts(bytes, length) });
    Some(copy)
}

fn session_mode(mode: Z42ExecMode) -> Option<ExecMode> {
    match mode {
        Z42ExecMode::Default => None,
        Z42ExecMode::Interp => Some(ExecMode::Interp),
        Z42ExecMode::Jit => Some(ExecMode::Jit),
        Z42ExecMode::Aot => Some(ExecMode::Aot),
        Z42ExecMode::AotJit => Some(ExecMode::AotJit),
        Z42ExecMode::AotInterp => Some(ExecMode::AotInterp),
    }
}

/// Validation outcome. Caller maps `Err` to a `Z42HostStatus`.
#[derive(Debug)]
pub enum ConfigError {
    NullConfig,
    AbiVersionMismatch { expected: u32, got: u32 },
    StructTooSmall { min: usize, got: u32 },
    UnknownExecMode { raw: i32 },
    FeatureOff { mode: Z42ExecMode },
}

/// Validate a raw `*const Z42HostConfig` from the FFI boundary.
///
/// # Safety
/// Caller must ensure that, if `cfg` is non-null, it points to a valid
/// configuration prefix and the readable fields covered by its declared size.
pub(super) unsafe fn validate(
    cfg: *const Z42HostConfig,
) -> Result<(SessionConfig, crate::pal::console::HostSinks), ConfigError> {
    if cfg.is_null() {
        return Err(ConfigError::NullConfig);
    }
    // Read fields through the raw pointer. An older caller may provide only
    // the original prefix, which cannot be borrowed as the full current type.
    use std::ptr::addr_of;
    let abi_version = unsafe { addr_of!((*cfg).abi_version).read() };
    if abi_version != Z42_HOST_ABI_VERSION {
        return Err(ConfigError::AbiVersionMismatch {
            expected: Z42_HOST_ABI_VERSION,
            got: abi_version,
        });
    }
    let struct_size = unsafe { addr_of!((*cfg).struct_size).read() };
    if (struct_size as usize) < Z42_HOST_CONFIG_MIN_SIZE {
        return Err(ConfigError::StructTooSmall {
            min: Z42_HOST_CONFIG_MIN_SIZE,
            got: struct_size,
        });
    }
    let raw = unsafe { addr_of!((*cfg).exec_mode).read() };
    let exec_mode = Z42ExecMode::from_raw(raw)
        .ok_or(ConfigError::UnknownExecMode { raw })?;

    let mode = session_mode(exec_mode);
    if !session::mode_supported(mode) {
        return Err(ConfigError::FeatureOff { mode: exec_mode });
    }

    let file_resolver_end = std::mem::offset_of!(Z42HostConfig, file_resolver_user_data)
        + size_of::<*mut c_void>();
    let file_resolver = if struct_size as usize >= file_resolver_end {
        unsafe { addr_of!((*cfg).file_resolver).read() }.map(|callback| {
            Arc::new(CFileResolver {
                callback,
                user_data: unsafe { addr_of!((*cfg).file_resolver_user_data).read() } as usize,
            }) as Arc<dyn FileResolver>
        })
    } else {
        None
    };
    let resolved = SessionConfig {
        exec_mode: mode,
        file_resolver,
        vfs: crate::pal::fs::default_vfs(),
    };
    let sink_user_data = unsafe { addr_of!((*cfg).sink_user_data).read() };
    let sinks = HostSinks::new(
        output_sink(unsafe { addr_of!((*cfg).stdout_sink).read() }, sink_user_data),
        output_sink(unsafe { addr_of!((*cfg).stderr_sink).read() }, sink_user_data),
    );
    Ok((resolved, sinks))
}

pub(super) fn output_sink(
    callback: Z42WriteSinkFn, user_data: *mut c_void,
) -> Option<crate::pal::console::OutputSink> {
    use crate::pal::console::{HostSink, OutputSink};
    callback.map(|callback| OutputSink::c(HostSink { callback, user_data }))
}
