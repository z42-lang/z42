use super::*;

#[test]
fn wrapping_int_arithmetic_and_div_edge_cases() {
    assert_eq!(
        add_numeric(AbiValue::from_i64(i64::MAX), AbiValue::from_i64(1), false),
        Ok(AbiValue::from_i64(i64::MIN))
    );
    assert_eq!(
        sub_numeric(AbiValue::from_i64(i64::MIN), AbiValue::from_i64(1), false),
        Ok(AbiValue::from_i64(i64::MAX))
    );
    assert_eq!(
        neg_numeric(AbiValue::from_i64(i64::MIN)),
        Ok(AbiValue::from_i64(i64::MIN))
    );
    assert_eq!(
        div_numeric(AbiValue::from_i64(10), AbiValue::from_i64(0), false),
        Err(ScalarError::DivByZero)
    );
    assert_eq!(
        rem_numeric(AbiValue::from_i64(10), AbiValue::from_i64(0), true),
        Err(ScalarError::DivByZero)
    );
    assert_eq!(
        div_numeric(AbiValue::from_i64(i64::MIN), AbiValue::from_i64(-1), false),
        Ok(AbiValue::from_i64(i64::MIN))
    );
    assert_eq!(
        rem_numeric(AbiValue::from_i64(i64::MIN), AbiValue::from_i64(-1), false),
        Ok(AbiValue::from_i64(0))
    );
    assert_eq!(
        div_numeric(AbiValue::from_i64(-1), AbiValue::from_i64(10), true),
        Ok(AbiValue::from_i64(1_844_674_407_370_955_161))
    );
    assert_eq!(
        rem_numeric(AbiValue::from_i64(-1), AbiValue::from_i64(10), true),
        Ok(AbiValue::from_i64(5))
    );
    let str_val = AbiValue { tag: value_tag::STR, _pad: [0; 7], payload: 1 };
    assert_eq!(
        add_numeric(str_val, AbiValue::from_i64(1), false),
        Err(ScalarError::FallbackToRuntime)
    );
}

#[test]
fn u64_domain_shifts_and_comparisons_with_nan() {
    assert_eq!(
        shr(AbiValue::from_i64(-1), AbiValue::from_i64(1), false),
        Ok(AbiValue::from_i64(-1))
    );
    assert_eq!(
        shr(AbiValue::from_i64(-1), AbiValue::from_i64(1), true),
        Ok(AbiValue::from_i64(i64::MAX))
    );
    assert_eq!(
        shl(AbiValue::from_i64(1), AbiValue::from_i64(64)),
        Ok(AbiValue::from_i64(1))
    );

    // Unsigned vs signed comparison: -1i64 as u64 == u64::MAX > 1
    assert_eq!(
        eval_cmp_primitive(CmpOp::Gt, AbiValue::from_i64(-1), AbiValue::from_i64(1), false),
        Ok(false)
    );
    assert_eq!(
        eval_cmp_primitive(CmpOp::Gt, AbiValue::from_i64(-1), AbiValue::from_i64(1), true),
        Ok(true)
    );
    // NaN ordered comparisons are false; NaN != NaN is true
    let nan = AbiValue::from_f64(f64::NAN);
    assert_eq!(eval_cmp_primitive(CmpOp::Lt, nan, nan, false), Ok(false));
    assert_eq!(eval_cmp_primitive(CmpOp::Le, nan, nan, false), Ok(false));
    assert_eq!(eval_cmp_primitive(CmpOp::Eq, nan, nan, false), Ok(false));
    assert_eq!(eval_cmp_primitive(CmpOp::Ne, nan, nan, false), Ok(true));
    // Mixed numeric equality
    assert_eq!(
        eval_cmp_primitive(CmpOp::Eq, AbiValue::from_i64(5), AbiValue::from_f64(5.0), false),
        Ok(true)
    );
    assert_eq!(
        eval_cmp_primitive(CmpOp::Eq, AbiValue::from_char('A'), AbiValue::from_i64(65), false),
        Ok(true)
    );
    // Heap string equality falls back to runtime
    let s = AbiValue { tag: value_tag::STR, _pad: [0; 7], payload: 1 };
    assert_eq!(
        eval_cmp_primitive(CmpOp::Eq, s, s, false),
        Err(ScalarError::FallbackToRuntime)
    );
}

#[test]
fn primitive_conversions_cover_u64_saturation_and_errors() {
    assert_eq!(
        convert_primitive(AbiValue::from_i64(-1), type_tag::F64, false),
        Ok(AbiValue::from_f64(-1.0))
    );
    assert_eq!(
        convert_primitive(AbiValue::from_i64(-1), type_tag::F64, true),
        Ok(AbiValue::from_f64(u64::MAX as f64))
    );
    assert_eq!(
        convert_primitive(AbiValue::from_f64(-1.0), type_tag::U64, false),
        Ok(AbiValue::from_i64(0))
    );
    assert_eq!(
        convert_primitive(AbiValue::from_i64(0xD800), type_tag::CHAR, false),
        Err(ScalarError::InvalidUnicodeScalar)
    );
    assert_eq!(
        convert_primitive(AbiValue::NULL, type_tag::I32, false),
        Err(ScalarError::NullUnbox)
    );
    assert_eq!(
        convert_primitive(AbiValue::NULL, type_tag::OBJECT, false),
        Ok(AbiValue::NULL)
    );
    let boxed = AbiValue { tag: value_tag::BOXED_STRUCT, _pad: [0; 7], payload: 1 };
    assert_eq!(
        convert_primitive(boxed, type_tag::I32, false),
        Err(ScalarError::FallbackToRuntime)
    );
}
