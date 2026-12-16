use super::*;

#[derive(Default)]
struct Host {
    result: Option<Value>,
    error: Option<(String, String)>,
}
unsafe fn host<'a>(call: *mut abi::Z42NativeCall) -> &'a mut Host {
    unsafe { &mut *(*call).context.cast() }
}
unsafe extern "C" fn argument(_: *mut abi::Z42NativeCall, _: usize, _: *mut abi::Z42NativeValue) -> u32 {
    abi::Z42_NATIVE_STATUS_ERROR
}
unsafe extern "C" fn returned(call: *mut abi::Z42NativeCall, value: *const abi::Z42NativeValue) -> u32 {
    unsafe { host(call) }.result = Some(unsafe { decode(&*value) }.unwrap());
    abi::Z42_NATIVE_STATUS_OK
}
unsafe extern "C" fn raised(call: *mut abi::Z42NativeCall, class: abi::Z42NativeText, message: abi::Z42NativeText) -> u32 {
    let text = |value: abi::Z42NativeText| {
        String::from_utf8(unsafe { span(value.data, value.len) }.unwrap().to_vec()).unwrap()
    };
    unsafe { host(call) }.error = Some((text(class), text(message)));
    abi::Z42_NATIVE_STATUS_ERROR
}
unsafe extern "C" fn invoke(
    _: *mut abi::Z42NativeCall,
    _: abi::Z42NativeText,
    _: *const abi::Z42NativeValue,
    _: usize,
    _: *mut abi::Z42NativeValue,
) -> u32 {
    abi::Z42_NATIVE_STATUS_THROWN
}
unsafe extern "C" fn resolve(
    _: *mut abi::Z42NativeCall,
    _: abi::Z42NativeText,
    _: abi::Z42NativeText,
    _: *mut *mut c_void,
) -> u32 {
    abi::Z42_NATIVE_STATUS_ERROR
}
const fn api() -> abi::Z42NativeHostApi {
    abi::Z42NativeHostApi {
        abi_version: 1,
        struct_size: std::mem::size_of::<abi::Z42NativeHostApi>() as u32,
        capabilities: 0,
        argument,
        return_value: returned,
        raise: raised,
        invoke_script: invoke,
        resolve_symbol: resolve,
    }
}
static API: abi::Z42NativeHostApi = api();
fn call(host: &mut Host) -> abi::Z42NativeCall {
    abi::Z42NativeCall {
        host: &API,
        context: (host as *mut Host).cast(),
        state: std::ptr::null_mut(),
    }
}

#[test]
fn dispatch_copies_owned_results_and_preserves_unicode_and_scalar_bits() {
    let mut host = Host::default();
    let mut raw = call(&mut host);
    let status = unsafe {
        dispatch(&mut raw, |_| {
            Ok(Value::Strings(vec!["中文".into(), "".into()]))
        })
    };
    assert_eq!(status, abi::Z42_NATIVE_STATUS_OK);
    assert!(matches!(host.result.take(), Some(Value::Strings(values)) if values == ["中文", ""]));
    for value in [
        Value::Void,
        Value::Null,
        Value::I64(i64::MIN),
        Value::F64(-0.0),
        Value::Bool(true),
        Value::Bytes(vec![0, 255]),
    ] {
        let encoded = Encoded::new(&value);
        let decoded = unsafe { decode(&encoded.raw) }.unwrap();
        match (value, decoded) {
            (Value::Void, Value::Void) | (Value::Null, Value::Null) => {}
            (Value::I64(left), Value::I64(right)) => assert_eq!(left, right),
            (Value::F64(left), Value::F64(right)) => assert_eq!(left.to_bits(), right.to_bits()),
            (Value::Bool(left), Value::Bool(right)) => assert_eq!(left, right),
            (Value::Bytes(left), Value::Bytes(right)) => assert_eq!(left, right),
            other => panic!("roundtrip changed value: {other:?}"),
        }
    }
}

#[test]
fn malformed_values_are_rejected_without_reading_bad_spans() {
    let mut raw = abi::Z42NativeValue::scalar(abi::Z42_NATIVE_VALUE_STR, 0);
    raw.len = 1;
    assert!(unsafe { decode(&raw) }.is_err());
    raw.len = usize::MAX;
    assert!(unsafe { decode(&raw) }.is_err());
    raw.data = [0xff].as_ptr();
    raw.len = 1;
    assert!(unsafe { decode(&raw) }.is_err());
    let nested = abi::Z42NativeValue::scalar(abi::Z42_NATIVE_VALUE_STR_ARRAY, 0);
    raw.kind = abi::Z42_NATIVE_VALUE_STR_ARRAY;
    raw.data = (&nested as *const abi::Z42NativeValue).cast();
    assert!(
        unsafe { decode(&raw) }.is_err(),
        "nested arrays must be rejected before recursion"
    );
    raw.kind = 999;
    assert!(unsafe { decode(&raw) }.is_err());
}

#[test]
fn dispatch_contains_panics_preserves_script_exceptions_and_validates_host_abi() {
    let mut host = Host::default();
    let mut raw = call(&mut host);
    assert_eq!(
        unsafe { dispatch(&mut raw, |_| panic!("provider panic")) },
        abi::Z42_NATIVE_STATUS_ERROR
    );
    assert_eq!(host.error.take().unwrap().1, "panic in native module");
    assert_eq!(
        unsafe {
            dispatch(&mut raw, |_| {
                Err(Error::new("Std.IO.IOException", "native error"))
            })
        },
        abi::Z42_NATIVE_STATUS_ERROR
    );
    assert_eq!(
        host.error.take().unwrap(),
        ("Std.IO.IOException".into(), "native error".into())
    );
    assert_eq!(
        unsafe { dispatch(&mut raw, |call| call.invoke("Script.Throw", &[])) },
        abi::Z42_NATIVE_STATUS_THROWN
    );
    let mut invalid = api();
    invalid.abi_version = 999;
    raw.host = &invalid;
    assert_eq!(
        unsafe { dispatch(&mut raw, |_| panic!("must not invoke")) },
        abi::Z42_NATIVE_STATUS_ERROR
    );
    let prefix = [999_u32, 8];
    raw.host = prefix.as_ptr().cast();
    assert_eq!(
        unsafe { dispatch(&mut raw, |_| panic!("truncated host must be rejected")) },
        abi::Z42_NATIVE_STATUS_ERROR
    );
}
