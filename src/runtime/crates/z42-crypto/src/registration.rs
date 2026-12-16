//! Script exports and unified self-registration entry (`z42_crypto_module`).
use z42_abi::module as abi;
#[cfg(feature = "backend")]
use std::ffi::c_void;
#[cfg(feature = "backend")]
use z42_rs::module::{self as sdk, Value};

#[cfg(feature = "backend")]
unsafe extern "C" fn create_state() -> *mut c_void {
    Box::into_raw(Box::new(crate::tls::TlsState::default())).cast()
}

#[cfg(feature = "backend")]
unsafe extern "C" fn destroy_state(state: *mut c_void) {
    if !state.is_null() {
        drop(unsafe { Box::from_raw(state.cast::<crate::tls::TlsState>()) });
    }
}

macro_rules! function {
    ($entry:ident, $body:expr) => {
        #[cfg(feature = "backend")]
        unsafe extern "C" fn $entry(call: *mut abi::Z42NativeCall) -> u32 {
            unsafe { sdk::dispatch(call, $body) }
        }
    };
}

function!(tls_connect, |call| {
    let host = call.text(0)?;
    let port = call.integer(1)?;
    let timeout_ms = call.integer(2)?;
    let state = call.state::<crate::tls::TlsState>()?;
    Ok(Value::I64(crate::tls::connect(state, host, port, timeout_ms)?))
});

function!(tls_read, |call| {
    let slot = call.integer(0)?;
    let count = call.integer(1)?;
    let state = call.state::<crate::tls::TlsState>()?;
    Ok(Value::Bytes(crate::tls::read(state, slot, count)?))
});

function!(tls_write, |call| {
    let slot = call.integer(0)?;
    let data = call.bytes(1)?;
    let state = call.state::<crate::tls::TlsState>()?;
    crate::tls::write(state, slot, &data)?;
    Ok(Value::Void)
});

function!(tls_close, |call| {
    let slot = call.integer(0)?;
    let state = call.state::<crate::tls::TlsState>()?;
    crate::tls::close(state, slot);
    Ok(Value::Void)
});

function!(tls_set_read_timeout, |call| {
    let slot = call.integer(0)?;
    let millis = call.integer(1)?;
    let state = call.state::<crate::tls::TlsState>()?;
    Ok(Value::I64(crate::tls::set_read_timeout(state, slot, millis)?))
});

function!(tls_set_write_timeout, |call| {
    let slot = call.integer(0)?;
    let millis = call.integer(1)?;
    let state = call.state::<crate::tls::TlsState>()?;
    Ok(Value::I64(crate::tls::set_write_timeout(state, slot, millis)?))
});

function!(tls_last_error, |_call| {
    Ok(Value::Str(crate::error::take_last_error()))
});

macro_rules! descriptors {
    ($($entry:ident => ($name:literal, [$($parameter:expr),*], $result:expr, $flags:expr)),* $(,)?) => {
        static DECLARATION_FUNCTIONS: &[abi::Z42NativeFunction] = &[$(abi::Z42NativeFunction {
            name: abi::Z42NativeText::new($name),
            parameters: abi::Z42NativeParameters::new(&[$($parameter),*]),
            result: $result,
            flags: $flags,
            invoke: None,
        }),*];
        #[cfg(feature = "backend")]
        static IMPLEMENTATION_FUNCTIONS: &[abi::Z42NativeFunction] = &[$(abi::Z42NativeFunction {
            name: abi::Z42NativeText::new($name),
            parameters: abi::Z42NativeParameters::new(&[$($parameter),*]),
            result: $result,
            flags: $flags,
            invoke: Some($entry),
        }),*];
    };
}

descriptors! {
    tls_connect           => ("__tls_connect",           [abi::Z42_NATIVE_VALUE_STR, abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64], abi::Z42_NATIVE_VALUE_I64,   abi::Z42_NATIVE_FLAG_BLOCKING),
    tls_read              => ("__tls_read",              [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64],           abi::Z42_NATIVE_VALUE_BYTES, abi::Z42_NATIVE_FLAG_BLOCKING),
    tls_write             => ("__tls_write",             [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_BYTES],         abi::Z42_NATIVE_VALUE_VOID,  abi::Z42_NATIVE_FLAG_BLOCKING),
    tls_close             => ("__tls_close",             [abi::Z42_NATIVE_VALUE_I64],                     abi::Z42_NATIVE_VALUE_VOID,  0),
    tls_set_read_timeout  => ("__tls_set_read_timeout",  [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64],           abi::Z42_NATIVE_VALUE_I64,   0),
    tls_set_write_timeout => ("__tls_set_write_timeout", [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64],           abi::Z42_NATIVE_VALUE_I64,   0),
    tls_last_error        => ("__tls_last_error",        [],                             abi::Z42_NATIVE_VALUE_STR,   0),
}

static DECLARATION: abi::Z42NativeModule = abi::Z42NativeModule {
    abi_version: abi::Z42_NATIVE_MODULE_ABI_VERSION,
    struct_size: std::mem::size_of::<abi::Z42NativeModule>() as u32,
    name: abi::Z42NativeText::new("z42_crypto"),
    functions: DECLARATION_FUNCTIONS.as_ptr(),
    function_count: DECLARATION_FUNCTIONS.len(),
    create_state: None,
    destroy_state: None,
};

#[cfg(feature = "backend")]
static IMPLEMENTATION: abi::Z42NativeModule = abi::Z42NativeModule {
    abi_version: abi::Z42_NATIVE_MODULE_ABI_VERSION,
    struct_size: std::mem::size_of::<abi::Z42NativeModule>() as u32,
    name: abi::Z42NativeText::new("z42_crypto"),
    functions: IMPLEMENTATION_FUNCTIONS.as_ptr(),
    function_count: IMPLEMENTATION_FUNCTIONS.len(),
    create_state: Some(create_state),
    destroy_state: Some(destroy_state),
};

/// Declaration-only descriptor (matching signatures, no invoke pointers).
pub fn declaration() -> &'static abi::Z42NativeModule {
    &DECLARATION
}

/// Unified native module self-registration entry (`z42_<short>_module`).
#[cfg(feature = "backend")]
#[unsafe(no_mangle)]
pub extern "C" fn z42_crypto_module() -> *const abi::Z42NativeModule {
    &IMPLEMENTATION
}
