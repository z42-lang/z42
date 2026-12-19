//! Script exports and unified self-registration entry (`z42_crypto_module`).
use z42_abi::module as abi;
#[cfg(feature = "backend")]
use std::ffi::c_void;
#[cfg(feature = "backend")]
use z42_rs::module::Value;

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

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_connect, |call| {
    let host = call.text(0)?;
    let port = call.integer(1)?;
    let timeout_ms = call.integer(2)?;
    let state = call.state::<crate::tls::TlsState>()?;
    Ok(Value::I64(crate::tls::connect(state, host, port, timeout_ms)?))
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_read, |call| {
    let slot = call.integer(0)?;
    let count = call.integer(1)?;
    let state = call.state::<crate::tls::TlsState>()?;
    Ok(Value::Bytes(crate::tls::read(state, slot, count)?))
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_write, |call| {
    let slot = call.integer(0)?;
    let state: *const crate::tls::TlsState = call.state::<crate::tls::TlsState>()?;
    call.with_bytes(1, |data| {
        // `native_fn!` dispatches inside an unsafe context; `state` outlives this call.
        crate::tls::write(&*state, slot, data)?;
        Ok(Value::Void)
    })
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_close, |call| {
    let slot = call.integer(0)?;
    let state = call.state::<crate::tls::TlsState>()?;
    crate::tls::close(state, slot);
    Ok(Value::Void)
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_set_read_timeout, |call| {
    let slot = call.integer(0)?;
    let millis = call.integer(1)?;
    let state = call.state::<crate::tls::TlsState>()?;
    Ok(Value::I64(crate::tls::set_read_timeout(state, slot, millis)?))
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_set_write_timeout, |call| {
    let slot = call.integer(0)?;
    let millis = call.integer(1)?;
    let state = call.state::<crate::tls::TlsState>()?;
    Ok(Value::I64(crate::tls::set_write_timeout(state, slot, millis)?))
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_last_error, |_call| {
    Ok(Value::Str(crate::error::take_last_error()))
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_codec_client_new, |call| {
    let state: *const crate::tls::TlsState = call.state::<crate::tls::TlsState>()?;
    let host = call.text(0)?;
    call.with_bytes(1, |ca_bytes| {
        Ok(Value::I64(crate::codec::client_new(
            &(&*state).codecs,
            &host,
            ca_bytes,
        )?))
    })
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_codec_server_new, |call| {
    let state: *const crate::tls::TlsState = call.state::<crate::tls::TlsState>()?;
    let cert_bytes = call.bytes(0)?;
    call.with_bytes(1, |key_bytes| {
        Ok(Value::I64(crate::codec::server_new(
            &(&*state).codecs,
            &cert_bytes,
            key_bytes,
        )?))
    })
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_codec_feed_cipher, |call| {
    let slot = call.integer(0)?;
    let offset = call.integer(2)?;
    let count = call.integer(3)?;
    let state: *const crate::tls::TlsState = call.state::<crate::tls::TlsState>()?;
    call.with_bytes(1, |data| {
        Ok(Value::I64(crate::codec::feed_cipher(
            &(&*state).codecs,
            slot,
            data,
            offset,
            count,
        )?))
    })
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_codec_pull_cipher, |call| {
    let slot = call.integer(0)?;
    let max_bytes = call.integer(1)?;
    let state = call.state::<crate::tls::TlsState>()?;
    Ok(Value::Bytes(crate::codec::pull_cipher(
        &state.codecs,
        slot,
        max_bytes,
    )?))
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_codec_write_plain, |call| {
    let slot = call.integer(0)?;
    let offset = call.integer(2)?;
    let count = call.integer(3)?;
    let state: *const crate::tls::TlsState = call.state::<crate::tls::TlsState>()?;
    call.with_bytes(1, |data| {
        Ok(Value::I64(crate::codec::write_plain(
            &(&*state).codecs,
            slot,
            data,
            offset,
            count,
        )?))
    })
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_codec_read_plain, |call| {
    let slot = call.integer(0)?;
    let max_bytes = call.integer(1)?;
    let state = call.state::<crate::tls::TlsState>()?;
    Ok(Value::Bytes(crate::codec::read_plain(
        &state.codecs,
        slot,
        max_bytes,
    )?))
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_codec_state, |call| {
    let slot = call.integer(0)?;
    let state = call.state::<crate::tls::TlsState>()?;
    Ok(Value::I64(crate::codec::state_bits(&state.codecs, slot)?))
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_codec_send_close_notify, |call| {
    let slot = call.integer(0)?;
    let state = call.state::<crate::tls::TlsState>()?;
    crate::codec::send_close_notify(&state.codecs, slot)?;
    Ok(Value::Void)
});

#[cfg(feature = "backend")]
z42_rs::native_fn!(tls_codec_close, |call| {
    let slot = call.integer(0)?;
    let state = call.state::<crate::tls::TlsState>()?;
    state.codecs.remove(slot);
    Ok(Value::Void)
});

z42_rs::native_descriptors! {
    decl: DECLARATION_FUNCTIONS,
    impl: IMPLEMENTATION_FUNCTIONS,
    backend_cfg: cfg(feature = "backend"),
    entries: {
        tls_connect                 => ("__tls_connect",                 [abi::Z42_NATIVE_VALUE_STR, abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64], abi::Z42_NATIVE_VALUE_I64,   abi::Z42_NATIVE_FLAG_BLOCKING),
        tls_read                    => ("__tls_read",                    [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64],           abi::Z42_NATIVE_VALUE_BYTES, abi::Z42_NATIVE_FLAG_BLOCKING),
        tls_write                   => ("__tls_write",                   [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_BYTES],         abi::Z42_NATIVE_VALUE_VOID,  abi::Z42_NATIVE_FLAG_BLOCKING),
        tls_close                   => ("__tls_close",                   [abi::Z42_NATIVE_VALUE_I64],                     abi::Z42_NATIVE_VALUE_VOID,  0),
        tls_set_read_timeout        => ("__tls_set_read_timeout",        [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64],           abi::Z42_NATIVE_VALUE_I64,   0),
        tls_set_write_timeout       => ("__tls_set_write_timeout",       [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64],           abi::Z42_NATIVE_VALUE_I64,   0),
        tls_last_error              => ("__tls_last_error",              [],                             abi::Z42_NATIVE_VALUE_STR,   0),
        tls_codec_client_new        => ("__tls_codec_client_new",        [abi::Z42_NATIVE_VALUE_STR, abi::Z42_NATIVE_VALUE_BYTES],         abi::Z42_NATIVE_VALUE_I64,   0),
        tls_codec_server_new        => ("__tls_codec_server_new",        [abi::Z42_NATIVE_VALUE_BYTES, abi::Z42_NATIVE_VALUE_BYTES],       abi::Z42_NATIVE_VALUE_I64,   0),
        tls_codec_feed_cipher       => ("__tls_codec_feed_cipher",       [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_BYTES, abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64], abi::Z42_NATIVE_VALUE_I64, 0),
        tls_codec_pull_cipher       => ("__tls_codec_pull_cipher",       [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64],           abi::Z42_NATIVE_VALUE_BYTES, 0),
        tls_codec_write_plain       => ("__tls_codec_write_plain",       [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_BYTES, abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64], abi::Z42_NATIVE_VALUE_I64, 0),
        tls_codec_read_plain        => ("__tls_codec_read_plain",        [abi::Z42_NATIVE_VALUE_I64, abi::Z42_NATIVE_VALUE_I64],           abi::Z42_NATIVE_VALUE_BYTES, 0),
        tls_codec_state             => ("__tls_codec_state",             [abi::Z42_NATIVE_VALUE_I64],                     abi::Z42_NATIVE_VALUE_I64,   0),
        tls_codec_send_close_notify => ("__tls_codec_send_close_notify", [abi::Z42_NATIVE_VALUE_I64],                     abi::Z42_NATIVE_VALUE_VOID,  0),
        tls_codec_close             => ("__tls_codec_close",             [abi::Z42_NATIVE_VALUE_I64],                     abi::Z42_NATIVE_VALUE_VOID,  0),
    }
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
