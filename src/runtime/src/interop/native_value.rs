//! Copies at the native boundary keep all provider buffers independent of GC movement.
use crate::exec::builtin_abi::{ArgAt, BuiltinError, CallResult, FromArg, IntoRet};
use crate::{vm::VmContext, object::Value};
use z42_abi::module as abi;
pub(crate) use z42_rs::module::Value as Owned;

pub(crate) fn from_vm(
    value: &Value,
    kind: u32,
    function: &'static str,
    index: usize,
) -> Result<Owned, BuiltinError> {
    let at = ArgAt {
        builtin: function,
        index,
        param: "argument",
        receiver: None,
    };
    Ok(match kind {
        abi::Z42_NATIVE_VALUE_I64 => Owned::I64(i64::from_arg(value, &at)?),
        abi::Z42_NATIVE_VALUE_F64 => Owned::F64(f64::from_arg(value, &at)?),
        abi::Z42_NATIVE_VALUE_BOOL => Owned::Bool(bool::from_arg(value, &at)?),
        abi::Z42_NATIVE_VALUE_STR => Owned::Str(String::from_arg(value, &at)?),
        abi::Z42_NATIVE_VALUE_OPT_STR => match Option::<String>::from_arg(value, &at)? {
            Some(text) => Owned::Str(text),
            None => Owned::Null,
        },
        abi::Z42_NATIVE_VALUE_BYTES => Owned::Bytes(Vec::<u8>::from_arg(value, &at)?),
        abi::Z42_NATIVE_VALUE_STR_ARRAY => Owned::Strings(Vec::<String>::from_arg(value, &at)?),
        _ => {
            return Err(BuiltinError::Internal(
                "invalid registered native parameter kind".into(),
            ));
        }
    })
}

pub(crate) fn to_vm(ctx: &VmContext, value: Owned) -> CallResult {
    match value {
        Owned::Void => Ok(None),
        Owned::Null => Ok(Some(Value::Null)),
        Owned::I64(value) => value.into_ret(ctx),
        Owned::F64(value) => value.into_ret(ctx),
        Owned::Bool(value) => value.into_ret(ctx),
        Owned::Str(value) => value.into_ret(ctx),
        Owned::Bytes(value) => value.into_ret(ctx),
        Owned::Strings(value) => value.into_ret(ctx),
    }
}

pub(crate) fn from_callback(value: &Value) -> Result<Owned, BuiltinError> {
    let kind = match value {
        Value::Null => return Ok(Owned::Null),
        Value::I64(_) => abi::Z42_NATIVE_VALUE_I64,
        Value::F64(_) => abi::Z42_NATIVE_VALUE_F64,
        Value::Bool(_) => abi::Z42_NATIVE_VALUE_BOOL,
        Value::Str(_) => abi::Z42_NATIVE_VALUE_STR,
        Value::Array(_) => abi::Z42_NATIVE_VALUE_STR_ARRAY,
        _ => {
            return Err(BuiltinError::InvalidCast(
                "native callback returned an unsupported value".into(),
            ));
        }
    };
    from_vm(value, kind, "native callback", 0)
}

pub(crate) fn error(error: z42_rs::module::Error) -> BuiltinError {
    match error {
        z42_rs::module::Error::Exception { class, message } => {
            BuiltinError::Exception { class, message }
        }
        other => BuiltinError::Internal(format!("unexpected native codec error: {other:?}")),
    }
}

#[derive(Default)]
pub(crate) struct NativeValueArena {
    owned: Vec<Box<Owned>>,
    arrays: Vec<Box<[abi::Z42NativeValue]>>,
}
impl NativeValueArena {
    pub fn insert(&mut self, value: Owned) -> abi::Z42NativeValue {
        let value = Box::new(value);
        let raw = encode(&value, &mut self.arrays);
        self.owned.push(value);
        raw
    }
    pub fn view(&mut self, value: &Owned) -> abi::Z42NativeValue {
        encode(value, &mut self.arrays)
    }
}
fn encode(value: &Owned, arrays: &mut Vec<Box<[abi::Z42NativeValue]>>) -> abi::Z42NativeValue {
    // Encoder lives once in z42-rs; this side only keeps the backing alive.
    let (raw, strings) = z42_rs::module::encode_parts(value);
    if raw.kind == abi::Z42_NATIVE_VALUE_STR_ARRAY {
        arrays.push(strings.into_boxed_slice());
    }
    raw
}

