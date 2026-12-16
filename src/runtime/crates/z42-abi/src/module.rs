//! Module registration and script-call ABI mirroring `include/z42_native.h`.
//! All spans are borrowed. Module descriptors remain immutable while their code is retained;
//! call values are valid only for the synchronous, same-thread call that supplied them.
use core::ffi::c_void;

pub const Z42_NATIVE_MODULE_ABI_VERSION: u32 = 1;

/// Native module invocation / registration status (`Z42NativeStatus`).
pub type Z42NativeStatus = u32;

pub const Z42_NATIVE_STATUS_OK: Z42NativeStatus = 0;
pub const Z42_NATIVE_STATUS_ERROR: Z42NativeStatus = 1;
pub const Z42_NATIVE_STATUS_THROWN: Z42NativeStatus = 2;

pub const Z42_NATIVE_VALUE_NULL: u32 = 0;
pub const Z42_NATIVE_VALUE_I64: u32 = 1;
pub const Z42_NATIVE_VALUE_F64: u32 = 2;
pub const Z42_NATIVE_VALUE_BOOL: u32 = 3;
pub const Z42_NATIVE_VALUE_STR: u32 = 4;
pub const Z42_NATIVE_VALUE_OPT_STR: u32 = 5;
pub const Z42_NATIVE_VALUE_BYTES: u32 = 6;
pub const Z42_NATIVE_VALUE_STR_ARRAY: u32 = 7;
pub const Z42_NATIVE_VALUE_VOID: u32 = 8;

pub const Z42_NATIVE_FLAG_PURE: u32 = 1;
pub const Z42_NATIVE_FLAG_BLOCKING: u32 = 2;
pub const Z42_NATIVE_FLAG_REENTERS: u32 = 4;

pub const Z42_NATIVE_CAP_LOADING: u64 = 1;
pub const Z42_NATIVE_CAP_TERMINAL: u64 = 2;
pub const Z42_NATIVE_CAP_FILESYSTEM: u64 = 4;
pub const Z42_NATIVE_CAP_CONSOLE_INPUT: u64 = 8;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Z42NativeText {
    pub data: *const u8,
    pub len: usize,
}
impl Z42NativeText {
    pub const fn new(text: &str) -> Self {
        Self {
            data: text.as_ptr(),
            len: text.len(),
        }
    }
}

/// STR/BYTES use data/len; STR_ARRAY uses a data pointer to len Z42NativeValues.
/// Scalars use bits. NULL and VOID are distinct and carry no payload.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Z42NativeValue {
    pub kind: u32,
    pub reserved: u32,
    pub bits: u64,
    pub data: *const u8,
    pub len: usize,
}
impl Z42NativeValue {
    pub const fn scalar(kind: u32, bits: u64) -> Self {
        Self {
            kind,
            reserved: 0,
            bits,
            data: core::ptr::null(),
            len: 0,
        }
    }
    pub const fn null() -> Self {
        Self::scalar(Z42_NATIVE_VALUE_NULL, 0)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Z42NativeParameters {
    pub data: *const u32,
    pub len: usize,
}
impl Z42NativeParameters {
    pub const fn new(kinds: &[u32]) -> Self {
        Self {
            data: kinds.as_ptr(),
            len: kinds.len(),
        }
    }
}

/// The host owns context; the module owns state. Neither pointer may escape this call.
#[repr(C)]
pub struct Z42NativeCall {
    pub host: *const Z42NativeHostApi,
    pub context: *mut c_void,
    pub state: *mut c_void,
}

pub type Z42NativeInvokeFn = unsafe extern "C" fn(*mut Z42NativeCall) -> Z42NativeStatus;

#[repr(C)]
pub struct Z42NativeFunction {
    pub name: Z42NativeText,
    pub parameters: Z42NativeParameters,
    pub result: u32,
    pub flags: u32,
    pub invoke: Option<Z42NativeInvokeFn>,
}

/// Both the native image entry and static linkage return this same descriptor.
#[repr(C)]
pub struct Z42NativeModule {
    pub abi_version: u32,
    pub struct_size: u32,
    pub name: Z42NativeText,
    pub functions: *const Z42NativeFunction,
    pub function_count: usize,
    pub create_state: Option<unsafe extern "C" fn() -> *mut c_void>,
    pub destroy_state: Option<unsafe extern "C" fn(*mut c_void)>,
}
pub type Z42NativeModuleEntryFn = unsafe extern "C" fn() -> *const Z42NativeModule;

/// A span failed validation: null or misaligned pointer, or a length that
/// overflows `isize` when scaled by the element size. Produced by
/// [`checked_span`]; callers map it to their own error vocabulary.
#[derive(Debug)]
pub struct InvalidSpan;

/// Validate a C-provided `(pointer, length)` pair and borrow it as a slice.
/// Empty spans are always valid (a null pointer with length zero is legal).
///
/// # Safety
/// Nonempty spans must point to `len` initialized, readable elements that stay
/// live for `'a`.
pub unsafe fn checked_span<'a, T>(
    data: *const T,
    len: usize,
) -> Result<&'a [T], InvalidSpan> {
    if len == 0 {
        return Ok(&[]);
    }
    if data.is_null()
        || (data as usize) % core::mem::align_of::<T>() != 0
        || len > isize::MAX as usize / core::mem::size_of::<T>()
    {
        return Err(InvalidSpan);
    }
    Ok(unsafe { core::slice::from_raw_parts(data, len) })
}

/// Host services never retain borrowed provider buffers. return_value copies data before
/// returning; managed allocation happens after the native blocking span ends. invoke_script
/// temporarily resumes the mutator and returns copied C-layout values in a call-owned arena.
#[repr(C)]
pub struct Z42NativeHostApi {
    pub abi_version: u32,
    pub struct_size: u32,
    pub capabilities: u64,
    pub argument: unsafe extern "C" fn(*mut Z42NativeCall, usize, *mut Z42NativeValue) -> Z42NativeStatus,
    pub return_value: unsafe extern "C" fn(*mut Z42NativeCall, *const Z42NativeValue) -> Z42NativeStatus,
    pub raise: unsafe extern "C" fn(*mut Z42NativeCall, Z42NativeText, Z42NativeText) -> Z42NativeStatus,
    pub invoke_script: unsafe extern "C" fn(
        *mut Z42NativeCall,
        Z42NativeText,
        *const Z42NativeValue,
        usize,
        *mut Z42NativeValue,
    ) -> Z42NativeStatus,
    pub resolve_symbol: unsafe extern "C" fn(
        *mut Z42NativeCall,
        Z42NativeText,
        Z42NativeText,
        *mut *mut c_void,
    ) -> Z42NativeStatus,
}

// Descriptor spans point to immutable data retained with their module image.
unsafe impl Sync for Z42NativeText {}
unsafe impl Sync for Z42NativeParameters {}
unsafe impl Sync for Z42NativeFunction {}
unsafe impl Sync for Z42NativeModule {}
unsafe impl Sync for Z42NativeHostApi {}

#[cfg(test)]
#[path = "module_tests.rs"]
mod tests;
