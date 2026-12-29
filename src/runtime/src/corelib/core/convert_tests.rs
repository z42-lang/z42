use super::*;
use crate::object::Value;
use crate::vm::VmContext;

fn ctx() -> std::pin::Pin<Box<VmContext>> { VmContext::new() }
use crate::exec::builtin_abi as abi;

fn parse(builtin: fn(&str) -> Result<i64, abi::BuiltinError>, s: &str) -> Result<i64, abi::BuiltinError> {
    builtin(s)
}

fn is_overflow(r: Result<i64, abi::BuiltinError>) -> bool { matches!(r, Err(abi::BuiltinError::Overflow(_))) }
fn is_format(r: Result<i64, abi::BuiltinError>) -> bool { matches!(r, Err(abi::BuiltinError::Format(_))) }

#[test]
fn int_parse_accepts_i32_range() {
    assert_eq!(parse(typed::int32_parse, "0").unwrap(), 0);
    assert_eq!(parse(typed::int32_parse, "-2147483648").unwrap(), i32::MIN as i64);
    assert_eq!(parse(typed::int32_parse, "2147483647").unwrap(), i32::MAX as i64);
}

#[test]
fn int_parse_rejects_out_of_range() {
    assert!(is_overflow(parse(typed::int32_parse, "2147483648")));
    assert!(parse(typed::int32_parse, "-2147483649").is_err());
}

#[test]
fn i8_parse_range() {
    assert_eq!(parse(typed::sbyte_parse, "-128").unwrap(), -128);
    assert_eq!(parse(typed::sbyte_parse, "127").unwrap(), 127);
    assert!(parse(typed::sbyte_parse, "128").is_err());
    assert!(parse(typed::sbyte_parse, "-129").is_err());
}

#[test]
fn i16_parse_range() {
    assert_eq!(parse(typed::int16_parse, "-32768").unwrap(), -32768);
    assert_eq!(parse(typed::int16_parse, "32767").unwrap(), 32767);
    assert!(parse(typed::int16_parse, "32768").is_err());
}

#[test]
fn u8_parse_range() {
    assert_eq!(parse(typed::byte_parse, "0").unwrap(), 0);
    assert_eq!(parse(typed::byte_parse, "255").unwrap(), 255);
    assert!(parse(typed::byte_parse, "256").is_err());
    assert!(parse(typed::byte_parse, "-1").is_err());
}

#[test]
fn u16_parse_range() {
    assert_eq!(parse(typed::uint16_parse, "65535").unwrap(), 65535);
    assert!(parse(typed::uint16_parse, "65536").is_err());
    assert!(parse(typed::uint16_parse, "-1").is_err());
}

#[test]
fn u32_parse_range() {
    assert_eq!(parse(typed::uint32_parse, "4294967295").unwrap(), u32::MAX as i64);
    assert!(parse(typed::uint32_parse, "4294967296").is_err());
    assert!(parse(typed::uint32_parse, "-1").is_err());
}

#[test]
fn u64_parse_preserves_bits_above_i64_max() {
    // u64::MAX = 0xFFFF_FFFF_FFFF_FFFF — bit-cast to i64 → -1
    assert_eq!(parse(typed::uint64_parse, "18446744073709551615").unwrap(), -1);
    // i64::MAX + 1 → bit-cast to i64 → i64::MIN
    assert_eq!(parse(typed::uint64_parse, "9223372036854775808").unwrap(), i64::MIN);
    // values within i64::MAX round-trip unchanged
    assert_eq!(parse(typed::uint64_parse, "12345").unwrap(), 12345);
}

#[test]
fn u64_parse_rejects_negative_and_overflow() {
    assert!(is_overflow(parse(typed::uint64_parse, "-1")), ".NET: a negative unsigned is an overflow");
    assert!(is_overflow(parse(typed::uint64_parse, "18446744073709551616")));
}

#[test]
fn parse_rejects_non_numeric() {
    assert!(is_format(parse(typed::int32_parse, "abc")));
    assert!(is_overflow(parse(typed::int64_parse, "99999999999999999999999999999")), "beyond i64 too");
    assert!(parse(typed::byte_parse, "12x").is_err());
    assert!(is_format(parse(typed::uint64_parse, "")));
}

#[test]
fn parse_trims_whitespace() {
    assert_eq!(parse(typed::int32_parse, "  42 ").unwrap(), 42);
    assert_eq!(parse(typed::uint16_parse, "\t100\n").unwrap(), 100);
}

// ── __box_prim 的 Null 分支（值类型槽的不变式）──────────────────────────────
//
// 「值类型的存储槽永不含 `Value::Null`」（enforce-value-type-non-null）。装箱点收到 Null
// 只可能是 VM / 编译器缺陷，所以 debug 构建报错、release 放行。
//
// ⚠️ 这两条是这道门的**正面对照**：全量摸底对它是零命中（现有语料没有一处踩到），
// 而「零命中」既不能证明规则对、也不能证明这门真的会响 —— 只有直接喂一个 Null 才能分辨。
// 少了它，这里就可能交付一道**恒不响的门**。

#[test]
#[cfg(debug_assertions)]
fn box_prim_null_is_an_error_in_debug() {
    let e = crate::exec::ops::semantic_builtins::typed::box_prim(&ctx(), &Value::Null, &Value::Str("Std.Int32".into()))
        .expect_err("debug 构建必须把「装箱 Null」报成错误");
    assert!(matches!(e, abi::BuiltinError::Internal(_)), "VM 缺陷是内部（致命）错误：{e}");
    let msg = format!("{e}");
    // 消息要把责任方说清楚：这是 VM 缺陷，不是调用方的 z42 代码写错了。
    assert!(msg.contains("__box_prim received Null"), "msg = {msg}");
    assert!(msg.contains("不变式"), "msg = {msg}");
}

#[test]
#[cfg(not(debug_assertions))]
fn box_prim_null_passes_through_in_release() {
    // release 行为与 #717 之后一字不变：不拿用户的崩溃换我们的诊断能力。
    let v = crate::exec::ops::semantic_builtins::typed::box_prim(&ctx(), &Value::Null, &Value::Str("Std.Int32".into())).unwrap();
    assert!(matches!(v, Value::Null));
}

#[test]
fn box_prim_does_not_intercept_a_real_integer() {
    // 🔒 真整数不能被上面那道 Null 门拦住 —— 否则「加一道诊断」会顺手废掉好路径。
    //
    // 这个裸 `VmContext` 没有类型注册表，所以 `Std.Int32` 这个 wrapper 查不到，装箱最终仍会失败
    // ——但**失败在后面那一步**，错误文本证明它已经走过了 Null 分支。真正的装箱成功路径由整个
    // golden 语料端到端覆盖（`object o = 42` 到处都是），不在这个脚手架里重造。
    let e = crate::exec::ops::semantic_builtins::typed::box_prim(&ctx(), &Value::I64(42), &Value::Str("Std.Int32".into()))
        .expect_err("裸 VmContext 没有 wrapper 类型，这里预期失败在 wrapper 查找上");
    let msg = format!("{e}");
    assert!(msg.contains("unknown prim wrapper type"), "msg = {msg}");
    assert!(!msg.contains("received Null"), "真整数被 Null 门拦住了：msg = {msg}");
}

// ── perf-str-concat-direct ──────────────────────────────────────────────────
// `with_value_str` 是 `value_to_str` 的零分配视图：拼接 / 插值直接拿它格式化非串操作数，
// 所以两者文本必须逐字节一致（含 f64 的边界：-0、NaN、inf、超出 64 B 栈缓冲的长输出）。
#[test]
fn with_value_str_matches_value_to_str() {
    let cases = [
        Value::I64(0), Value::I64(-1), Value::I64(i64::MIN), Value::I64(i64::MAX),
        Value::F64(0.0), Value::F64(-0.0), Value::F64(2.5), Value::F64(1.0 / 3.0),
        Value::F64(f64::NAN), Value::F64(f64::INFINITY), Value::F64(f64::NEG_INFINITY),
        Value::F64(1e300), Value::F64(-1e-300), Value::F64(f64::MAX), Value::F64(f64::MIN_POSITIVE),
        Value::Bool(true), Value::Bool(false), Value::Char('x'), Value::Char('中'), Value::Char('🦀'),
        Value::Null, Value::Str("héllo".into()),
    ];
    for v in &cases {
        let got = with_value_str(v, |s| s.to_string());
        assert_eq!(got, value_to_str(v), "with_value_str diverged for {v:?}");
    }
}

#[test]
fn public_fmt_buf_keeps_exact_inline_boundary() {
    use crate::corelib::core::convert::FmtBuf;
    use std::fmt::Write;
    let mut buf = FmtBuf::default();
    assert_eq!(buf.as_str(), "");
    buf.write_str(&"a".repeat(64)).unwrap();
    buf.write_str("").unwrap();
    assert_eq!(buf.as_str(), "a".repeat(64));
    buf.write_str("中").unwrap();
    assert_eq!(buf.as_str(), format!("{}中", "a".repeat(64)));
}

#[test]
fn public_fmt_buf_preserves_fragmented_utf8_after_spill() {
    use crate::corelib::core::convert::FmtBuf;
    use std::fmt::Write;
    let mut buf = FmtBuf::new();
    buf.write_str(&"é".repeat(31)).unwrap();
    buf.write_str("🦀").unwrap();
    buf.write_str("").unwrap();
    buf.write_str("中文").unwrap();
    write!(buf, ":{}", -42).unwrap();
    assert_eq!(buf.as_str(), format!("{}🦀中文:-42", "é".repeat(31)));
}

// ── add-struct-value-eq-fastpath：__struct_eq / __struct_hash_code 的 builtin 合约 ──

fn fastpath_type(name: &str) -> std::sync::Arc<crate::object::TypeDesc> {
    std::sync::Arc::new(crate::object::TypeDesc {
        class_flags: 0, visibility: 0, name: name.into(), base_name: None,
        fields: vec![], field_index: Default::default(), vtable: vec![],
        owner_assembly: Default::default(), vtable_index: Default::default(), cold: None,
        id: crate::object::tokens::TypeId(
            crate::object::tokens::alloc_type_id_block(1)),
    })
}

fn boxed_prim(ctx: &VmContext, name: &str, raw: i64) -> Value {
    let Value::Object(obj) = ctx.heap().alloc_boxed_prim(
        fastpath_type(name), &raw.to_le_bytes(),
    ) else { panic!("expected allocated box") };
    Value::BoxedStruct(obj)
}

fn struct_eq(ctx: &VmContext, a: &Value, b: &Value) -> bool {
    matches!(
        crate::exec::builtin_dispatch::exec_builtin_value(ctx, "__struct_eq", &[a.clone(), b.clone()]),
        Ok(Value::Bool(true))
    )
}

#[test]
fn struct_eq_same_name_same_bytes_is_true() {
    let ctx = ctx();
    let a = boxed_prim(&ctx, "Demo.P", 7);
    let b = boxed_prim(&ctx, "Demo.P", 7);
    assert!(struct_eq(&ctx, &a, &b));
}

#[test]
fn struct_eq_differs_by_bytes_or_type_name() {
    let ctx = ctx();
    let a = boxed_prim(&ctx, "Demo.P", 7);
    let c = boxed_prim(&ctx, "Demo.P", 9);
    let l = boxed_prim(&ctx, "Demo.Q", 7);
    assert!(!struct_eq(&ctx, &a, &c));          // 同名不同字节
    assert!(!struct_eq(&ctx, &a, &l));          // 同值不同类型名（type-exact）
}

#[test]
fn struct_eq_non_struct_side_answers_false() {
    let ctx = ctx();
    let a = boxed_prim(&ctx, "Demo.P", 7);
    assert!(!struct_eq(&ctx, &a, &Value::Null));               // Equals(null) 的运行期形态
    assert!(!struct_eq(&ctx, &Value::Null, &a));
    assert!(!struct_eq(&ctx, &a, &Value::Str("7".into())));    // 非 struct 值
}

#[test]
fn struct_hash_code_value_eq_implies_hash_eq_and_is_stable() {
    let ctx = ctx();
    let a = boxed_prim(&ctx, "Demo.P", 7);
    let b = boxed_prim(&ctx, "Demo.P", 7);
    let h = |v: &Value| match crate::exec::builtin_dispatch::exec_builtin_value(
        &ctx, "__struct_hash_code", &[v.clone()],
    ).unwrap() { Value::I64(h) => h, _ => panic!("hash not i64") };
    assert_eq!(h(&a), h(&b));       // 值相等 ⇒ 哈希相等（跨实例）
    assert_eq!(h(&a), h(&a));       // 稳定
    assert!(h(&a) >= 0);            // 非负（Dictionary 契约）
    assert!(crate::exec::builtin_dispatch::exec_builtin(&ctx, "__struct_hash_code", &[Value::Null]).is_err());
}
