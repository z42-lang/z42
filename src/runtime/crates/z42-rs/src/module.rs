//! VM-independent authoring helpers for native module registration and script calls.
use std::ffi::c_void;
pub use z42_abi::module as abi;

#[derive(Debug)]
pub enum Value {
    Void,
    Null,
    I64(i64),
    F64(f64),
    Bool(bool),
    Str(String),
    Bytes(Vec<u8>),
    Strings(Vec<String>),
}

#[derive(Debug)]
pub enum Error {
    Exception {
        class: &'static str,
        message: String,
    },
    ScriptThrown,
    Host,
}
impl Error {
    pub fn new(class: &'static str, message: impl Into<String>) -> Self {
        Self::Exception {
            class,
            message: message.into(),
        }
    }
    fn invalid(message: impl Into<String>) -> Self {
        Self::new("Std.InvalidMarshalException", message)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

/// Valid only inside dispatch. Providers must not save this object or its raw pointer.
pub struct Call<'a> {
    raw: &'a mut abi::Z42NativeCall,
}
impl Call<'_> {
    pub fn capabilities(&self) -> u64 {
        unsafe { (*self.raw.host).capabilities }
    }
    pub fn argument(&mut self, index: usize) -> Result<Value> {
        let mut value = abi::Z42NativeValue::null();
        let status = unsafe { ((*self.raw.host).argument)(self.raw, index, &mut value) };
        if status != abi::Z42_NATIVE_STATUS_OK {
            return Err(Error::invalid(format!(
                "cannot read native argument {index}"
            )));
        }
        unsafe { decode(&value) }
    }
    pub fn integer(&mut self, index: usize) -> Result<i64> {
        match self.argument(index)? {
            Value::I64(value) => Ok(value),
            _ => Err(Error::invalid("expected an integer")),
        }
    }
    pub fn text(&mut self, index: usize) -> Result<String> {
        match self.argument(index)? {
            Value::Str(value) => Ok(value),
            _ => Err(Error::invalid("expected a string")),
        }
    }
    pub fn optional_text(&mut self, index: usize) -> Result<Option<String>> {
        match self.argument(index)? {
            Value::Null => Ok(None),
            Value::Str(value) => Ok(Some(value)),
            _ => Err(Error::invalid("expected a nullable string")),
        }
    }
    pub fn bytes(&mut self, index: usize) -> Result<Vec<u8>> {
        match self.argument(index)? {
            Value::Bytes(value) => Ok(value),
            _ => Err(Error::invalid("expected bytes")),
        }
    }
    /// Borrow a byte-array argument directly from the host span for the duration of `f`
    /// without copying into an intermediate `Vec<u8>`.
    pub fn with_bytes<R>(&mut self, index: usize, f: impl FnOnce(&[u8]) -> Result<R>) -> Result<R> {
        let mut value = abi::Z42NativeValue::null();
        let status = unsafe { ((*self.raw.host).argument)(self.raw, index, &mut value) };
        if status != abi::Z42_NATIVE_STATUS_OK {
            return Err(Error::invalid(format!(
                "cannot read native argument {index}"
            )));
        }
        if value.kind != abi::Z42_NATIVE_VALUE_BYTES {
            return Err(Error::invalid("expected bytes"));
        }
        let slice = unsafe { span(value.data, value.len)? };
        f(slice)
    }
    /// Borrow a UTF-8 string argument directly from the host span for the duration of `f`
    /// without allocating an intermediate `String`.
    pub fn with_text<R>(&mut self, index: usize, f: impl FnOnce(&str) -> Result<R>) -> Result<R> {
        let mut value = abi::Z42NativeValue::null();
        let status = unsafe { ((*self.raw.host).argument)(self.raw, index, &mut value) };
        if status != abi::Z42_NATIVE_STATUS_OK {
            return Err(Error::invalid(format!(
                "cannot read native argument {index}"
            )));
        }
        if value.kind != abi::Z42_NATIVE_VALUE_STR {
            return Err(Error::invalid("expected a string"));
        }
        let slice = unsafe { span(value.data, value.len)? };
        let text =
            std::str::from_utf8(slice).map_err(|_| Error::invalid("native string is not UTF-8"))?;
        f(text)
    }
    pub fn boolean(&mut self, index: usize) -> Result<bool> {
        match self.argument(index)? {
            Value::Bool(value) => Ok(value),
            _ => Err(Error::invalid("expected a bool")),
        }
    }

    /// Borrow this call only while invoking an existing synchronous C callback API.
    pub fn raw(&mut self) -> *mut abi::Z42NativeCall {
        self.raw
    }

    /// # Safety
    /// T must be the state created by this module's create_state entry, and may not escape.
    pub unsafe fn state<T>(&self) -> Result<&T> {
        unsafe { self.raw.state.cast::<T>().as_ref() }
            .ok_or_else(|| Error::invalid("missing native module state"))
    }

    pub fn invoke(&mut self, name: &str, arguments: &[Value]) -> Result<Value> {
        let encoded: Vec<_> = arguments.iter().map(Encoded::new).collect();
        let raw: Vec<_> = encoded.iter().map(|value| value.raw).collect();
        let mut output = abi::Z42NativeValue::null();
        let status = unsafe {
            ((*self.raw.host).invoke_script)(
                self.raw,
                abi::Z42NativeText::new(name),
                raw.as_ptr(),
                raw.len(),
                &mut output,
            )
        };
        match status {
            abi::Z42_NATIVE_STATUS_OK => unsafe { decode(&output) },
            abi::Z42_NATIVE_STATUS_THROWN => Err(Error::ScriptThrown),
            _ => Err(Error::new(
                "Std.Exception",
                format!("native callback `{name}` failed"),
            )),
        }
    }

    /// # Safety
    /// T must be the symbol's actual function-pointer type. The host retains its image.
    pub unsafe fn symbol<T: Copy>(&mut self, library: &str, symbol: &str) -> Result<T> {
        if std::mem::size_of::<T>() != std::mem::size_of::<*mut c_void>() {
            return Err(Error::invalid("native symbol type is not a pointer"));
        }
        let mut pointer = std::ptr::null_mut();
        let status = unsafe {
            ((*self.raw.host).resolve_symbol)(
                self.raw,
                abi::Z42NativeText::new(library),
                abi::Z42NativeText::new(symbol),
                &mut pointer,
            )
        };
        if status != abi::Z42_NATIVE_STATUS_OK || pointer.is_null() {
            return Err(Error::new(
                "Std.NotSupportedException",
                format!("native entry `{library}::{symbol}` is unavailable"),
            ));
        }
        Ok(unsafe { std::mem::transmute_copy(&pointer) })
    }
}

/// Catch Rust panics before crossing the C boundary; borrow the host only for this call.
///
/// # Safety
/// raw must refer to a live host call using the matching ABI for this synchronous span.
pub unsafe fn dispatch(
    raw: *mut abi::Z42NativeCall,
    body: impl FnOnce(&mut Call<'_>) -> Result<Value>,
) -> u32 {
    let Some(raw) = (unsafe { raw.as_mut() }) else {
        return abi::Z42_NATIVE_STATUS_ERROR;
    };
    if raw.host.is_null() {
        return abi::Z42_NATIVE_STATUS_ERROR;
    }
    let version = unsafe { raw.host.cast::<u32>().read() };
    let size = unsafe { raw.host.cast::<u32>().add(1).read() };
    if version != abi::Z42_NATIVE_MODULE_ABI_VERSION || size < std::mem::size_of::<abi::Z42NativeHostApi>() as u32 {
        return abi::Z42_NATIVE_STATUS_ERROR;
    }
    let host = unsafe { &*raw.host };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&mut Call { raw })));
    match result {
        Ok(Ok(value)) => {
            let encoded = Encoded::new(&value);
            unsafe { (host.return_value)(raw, &encoded.raw) }
        }
        Ok(Err(Error::ScriptThrown)) => abi::Z42_NATIVE_STATUS_THROWN,
        Ok(Err(Error::Host)) => abi::Z42_NATIVE_STATUS_ERROR,
        Ok(Err(Error::Exception { class, message })) => unsafe {
            (host.raise)(raw, abi::Z42NativeText::new(class), abi::Z42NativeText::new(&message))
        },
        Err(_) => unsafe {
            (host.raise)(
                raw,
                abi::Z42NativeText::new("Std.Exception"),
                abi::Z42NativeText::new("panic in native module"),
            )
        },
    }
}

/// Encode a value into its ABI wire form plus the backing STR_ARRAY elements.
/// The returned vector must stay alive while `raw` is read (its buffer must not
/// be dropped or reallocated); `raw` borrows from both the input and it.
pub fn encode_parts(value: &Value) -> (abi::Z42NativeValue, Vec<abi::Z42NativeValue>) {
    let mut strings = Vec::new();
    let mut raw = abi::Z42NativeValue::null();
    match value {
        Value::Void => raw.kind = abi::Z42_NATIVE_VALUE_VOID,
        Value::Null => {}
        Value::I64(value) => raw = abi::Z42NativeValue::scalar(abi::Z42_NATIVE_VALUE_I64, *value as u64),
        Value::F64(value) => raw = abi::Z42NativeValue::scalar(abi::Z42_NATIVE_VALUE_F64, value.to_bits()),
        Value::Bool(value) => raw = abi::Z42NativeValue::scalar(abi::Z42_NATIVE_VALUE_BOOL, u64::from(*value)),
        Value::Str(value) => {
            raw.kind = abi::Z42_NATIVE_VALUE_STR;
            raw.data = value.as_ptr();
            raw.len = value.len();
        }
        Value::Bytes(value) => {
            raw.kind = abi::Z42_NATIVE_VALUE_BYTES;
            raw.data = value.as_ptr();
            raw.len = value.len();
        }
        Value::Strings(values) => {
            strings = values
                .iter()
                .map(|value| abi::Z42NativeValue {
                    kind: abi::Z42_NATIVE_VALUE_STR,
                    reserved: 0,
                    bits: 0,
                    data: value.as_ptr(),
                    len: value.len(),
                })
                .collect();
            raw.kind = abi::Z42_NATIVE_VALUE_STR_ARRAY;
            raw.data = strings.as_ptr().cast();
            raw.len = strings.len();
        }
    }
    (raw, strings)
}

struct Encoded {
    raw: abi::Z42NativeValue,
    // Keep the C array backing alive while the host copies it.
    _strings: Vec<abi::Z42NativeValue>,
}
impl Encoded {
    fn new(value: &Value) -> Self {
        let (raw, _strings) = encode_parts(value);
        Self { raw, _strings }
    }
}

unsafe fn span<'a, T>(data: *const T, len: usize) -> Result<&'a [T]> {
    unsafe { abi::checked_span(data, len) }.map_err(|_| Error::invalid("invalid native value span"))
}

/// Copy a host value during the synchronous call that owns its spans.
///
/// # Safety
/// Every nonempty span must point to live readable data for its declared kind.
pub unsafe fn decode(value: &abi::Z42NativeValue) -> Result<Value> {
    match value.kind {
        abi::Z42_NATIVE_VALUE_VOID => Ok(Value::Void),
        abi::Z42_NATIVE_VALUE_NULL => Ok(Value::Null),
        abi::Z42_NATIVE_VALUE_I64 => Ok(Value::I64(value.bits as i64)),
        abi::Z42_NATIVE_VALUE_F64 => Ok(Value::F64(f64::from_bits(value.bits))),
        abi::Z42_NATIVE_VALUE_BOOL => Ok(Value::Bool(value.bits != 0)),
        abi::Z42_NATIVE_VALUE_STR => Ok(Value::Str(
            std::str::from_utf8(unsafe { span(value.data, value.len)? })
                .map_err(|_| Error::invalid("native string is not UTF-8"))?
                .to_owned(),
        )),
        abi::Z42_NATIVE_VALUE_BYTES => Ok(Value::Bytes(
            unsafe { span(value.data, value.len)? }.to_vec(),
        )),
        abi::Z42_NATIVE_VALUE_STR_ARRAY => {
            let mut output = Vec::new();
            for item in unsafe { span(value.data.cast::<abi::Z42NativeValue>(), value.len)? } {
                if item.kind != abi::Z42_NATIVE_VALUE_STR {
                    return Err(Error::invalid("expected string array element"));
                }
                match unsafe { decode(item)? } {
                    Value::Str(text) => output.push(text),
                    _ => return Err(Error::invalid("expected string array element")),
                }
            }
            Ok(Value::Strings(output))
        }
        _ => Err(Error::invalid(format!(
            "unknown native value kind {}",
            value.kind
        ))),
    }
}

/// Define a C-ABI native module entry wrapper that dispatches through [`dispatch`].
#[macro_export]
macro_rules! native_fn {
    ($entry:ident, $body:expr) => {
        unsafe extern "C" fn $entry(call: *mut $crate::module::abi::Z42NativeCall) -> u32 {
            unsafe { $crate::module::dispatch(call, $body) }
        }
    };
}

#[cfg(test)]
#[path = "module_tests.rs"]
mod tests;
