//! Runtime value equality and conversion fallbacks backed by `z42_rs::engine::scalar`.
//!
//! Pure primitive arithmetic, comparison, and numeric conversion live exclusively
//! in `z42_rs::engine::scalar`. This module only handles managed `Value` forms that cross
//! the heap boundary (widening equality fallback for `Value::PartialEq`, boxed
//! primitive unboxing, and managed exception formatting on hard-cast failures).

use z42_rs::engine::scalar::{convert_primitive, ScalarError};
use z42_abi::types::AbiValue;

use crate::exec::ops::object::error::{INVALID_CAST_EXC, NULL_REF_EXC};
use crate::exec::ops::object::OpError;
use crate::object::{
    value_kind_name, Value, TAG_ARRAY, TAG_BOOL, TAG_CHAR, TAG_F32, TAG_F64, TAG_I16, TAG_I32,
    TAG_I64, TAG_I8, TAG_OBJECT, TAG_STR, TAG_U16, TAG_U32, TAG_U64, TAG_U8,
};

/// Equality with numeric/char widening matching `z42_rs::engine::scalar::eval_eq_primitive`;
/// non-numeric values fall back to `Value::PartialEq`.
pub(crate) fn numeric_eq(va: &Value, vb: &Value) -> bool {
    match (va, vb) {
        (Value::F64(x), Value::I64(y)) => *x == (*y as f64),
        (Value::I64(x), Value::F64(y)) => (*x as f64) == *y,
        (Value::Char(x), Value::I64(y)) => (*x as u32 as i64) == *y,
        (Value::I64(x), Value::Char(y)) => *x == (*y as u32 as i64),
        _ => va == vb,
    }
}

/// Convert `v` to the target IR type tag, unboxing primitive `BoxedStruct` values
/// and delegating numeric casts to [`z42_rs::engine::scalar::convert_primitive`].
pub(crate) fn convert_value(v: Value, to_tag: u8) -> Result<Value, OpError> {
    if let Value::BoxedStruct(gc) = &v {
        if let Some(scalar) = gc.borrow().boxed_scalar() {
            return convert_value(scalar, to_tag);
        }
    }
    let abi_prim = match v {
        Value::I64(x) => Some(AbiValue::from_i64(x)),
        Value::F64(f) => Some(AbiValue::from_f64(f)),
        Value::Char(c) => Some(AbiValue::from_char(c)),
        _ => None,
    };
    if let Some(abi) = abi_prim {
        return match convert_primitive(abi, to_tag, false) {
            Ok(out) => Ok(match out.tag {
                z42_abi::types::value_tag::I64 => Value::I64(out.payload as i64),
                z42_abi::types::value_tag::F64 => Value::F64(f64::from_bits(out.payload)),
                z42_abi::types::value_tag::CHAR => {
                    Value::Char(char::from_u32(out.payload as u32).unwrap_or('\0'))
                }
                _ => return Err(hard_cast_failure(&v, to_tag)),
            }),
            Err(ScalarError::InvalidUnicodeScalar) => {
                let raw = match v {
                    Value::I64(x) => x as u32,
                    Value::F64(f) => f as u32,
                    Value::Char(c) => c as u32,
                    _ => 0,
                };
                Err(OpError::throw(
                    INVALID_CAST_EXC,
                    format!("0x{raw:X} not a valid Unicode scalar"),
                ))
            }
            Err(ScalarError::UnknownTargetTag) => {
                Err(anyhow::anyhow!("unknown conversion target tag 0x{to_tag:02X}").into())
            }
            Err(_) => Err(hard_cast_failure(&v, to_tag)),
        };
    }
    match (&v, to_tag) {
        (Value::Str(_), TAG_STR)
        | (Value::Array(_), TAG_ARRAY)
        | (Value::Object(_), TAG_OBJECT)
        | (Value::Bool(_), TAG_BOOL)
        | (Value::Null, TAG_STR | TAG_OBJECT | TAG_ARRAY) => Ok(v),
        _ => Err(hard_cast_failure(&v, to_tag)),
    }
}

fn tag_name(to_tag: u8) -> &'static str {
    match to_tag {
        TAG_BOOL => "bool",
        TAG_CHAR => "char",
        TAG_I8 => "sbyte",
        TAG_I16 => "short",
        TAG_I32 => "int",
        TAG_I64 => "long",
        TAG_U8 => "byte",
        TAG_U16 => "ushort",
        TAG_U32 => "uint",
        TAG_U64 => "ulong",
        TAG_F32 => "float",
        TAG_F64 => "double",
        TAG_STR => "string",
        TAG_OBJECT => "object",
        TAG_ARRAY => "数组",
        _ => "目标类型",
    }
}

#[cold]
fn hard_cast_failure(v: &Value, to_tag: u8) -> OpError {
    if !matches!(to_tag, TAG_BOOL..=TAG_STR | TAG_OBJECT | TAG_ARRAY) {
        return anyhow::anyhow!("unknown conversion target tag 0x{to_tag:02X}").into();
    }
    if matches!(v, Value::Null) {
        OpError::throw(NULL_REF_EXC, format!("cannot unbox null to `{}`", tag_name(to_tag)))
    } else {
        OpError::throw(
            INVALID_CAST_EXC,
            format!("cannot cast {} to `{}`", value_kind_name(v), tag_name(to_tag)),
        )
    }
}

#[cfg(test)]
#[path = "convert_tests.rs"]
mod convert_tests;
