//! Unit tests for `exec::ops::convert` (`convert_value` & `numeric_eq`).

use super::*;
use crate::object::Value;

#[test]
fn numeric_eq_widens_int_float_and_char_consistently() {
    assert!(numeric_eq(&Value::I64(5), &Value::F64(5.0)));
    assert!(numeric_eq(&Value::F64(5.0), &Value::I64(5)));
    assert!(!numeric_eq(&Value::I64(5), &Value::F64(5.5)));
    assert!(numeric_eq(&Value::Char('A'), &Value::I64(65)));
    assert!(numeric_eq(&Value::I64(65), &Value::Char('A')));
    assert!(!numeric_eq(&Value::F64(f64::NAN), &Value::F64(f64::NAN)));
    assert!(numeric_eq(&Value::Str("hi".into()), &Value::Str("hi".into())));
    assert!(!numeric_eq(&Value::I64(0), &Value::Null));
    assert!(!numeric_eq(&Value::I64(1), &Value::Bool(true)));
}

#[test]
fn convert_value_handles_numeric_and_unsigned_saturation() {
    assert_eq!(convert_value(Value::F64(3.7), TAG_I64).unwrap(), Value::I64(3));
    assert_eq!(convert_value(Value::F64(-3.7), TAG_I64).unwrap(), Value::I64(-3));
    assert_eq!(convert_value(Value::F64(f64::NAN), TAG_I64).unwrap(), Value::I64(0));
    assert_eq!(convert_value(Value::F64(f64::INFINITY), TAG_I64).unwrap(), Value::I64(i64::MAX));
    assert_eq!(convert_value(Value::F64(f64::NEG_INFINITY), TAG_I64).unwrap(), Value::I64(i64::MIN));
    assert_eq!(convert_value(Value::F64(-1.0), TAG_U64).unwrap(), Value::I64(0));
    assert_eq!(convert_value(Value::F64(1.0e30), TAG_U64).unwrap(), Value::I64(u64::MAX as i64));
    assert_eq!(convert_value(Value::I64(100_000_000_000), TAG_I32).unwrap(), Value::I64(1_215_752_192));
    assert_eq!(convert_value(Value::Char('A'), TAG_I32).unwrap(), Value::I64(65));
    assert_eq!(convert_value(Value::I64(65), TAG_CHAR).unwrap(), Value::Char('A'));
}

#[test]
fn known_cast_targets_produce_values_or_managed_exceptions() {
    let values = [
        Value::I64(7), Value::F64(1.5), Value::Bool(true), Value::Char('x'),
        Value::Str("s".into()), Value::Null,
    ];
    let tags = [TAG_I32, TAG_I64, TAG_F64, TAG_BOOL, TAG_CHAR, TAG_STR, TAG_OBJECT, TAG_ARRAY];
    for v in &values {
        for &t in &tags {
            assert!(
                matches!(convert_value(*v, t), Ok(_) | Err(OpError::Throw(_))),
                "unexpected internal error for {v:?} -> {t}"
            );
        }
    }
    for v in values {
        assert!(matches!(convert_value(v, 0xff), Err(OpError::Internal(_))));
    }
}

#[test]
fn hard_cast_errors_classify_null_unbox_and_invalid_cast() {
    let Err(OpError::Throw(t)) = convert_value(Value::Null, TAG_I32) else {
        panic!("expected managed throw")
    };
    assert_eq!(t.class, NULL_REF_EXC);
    assert!(t.msg.contains("int"), "{}", t.msg);

    assert!(convert_value(Value::Null, TAG_STR).is_ok());
    assert!(convert_value(Value::Null, TAG_OBJECT).is_ok());
    assert!(convert_value(Value::Bool(true), TAG_BOOL).is_ok());
    assert!(convert_value(Value::Str("s".into()), TAG_STR).is_ok());

    let Err(OpError::Throw(t)) = convert_value(Value::Str("hello".into()), TAG_I32) else {
        panic!("expected managed throw")
    };
    assert_eq!(t.class, INVALID_CAST_EXC);
    assert!(!t.msg.contains("Str("), "{}", t.msg);
    assert!(t.msg.contains("int"), "{}", t.msg);
}
