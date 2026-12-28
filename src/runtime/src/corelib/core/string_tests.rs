use super::*;
use crate::object::Value;

#[test]
fn ascii_search_from_uses_scalar_offsets() {
    let find = |s: &str, start| typed::index_of_any_ascii_from(&s.into(), &"\r\n".into(), start).unwrap();
    assert_eq!(find("x\r\ny", 1), 1);
    assert_eq!(find("x\r\ny", 2), 2);
    assert_eq!(find("é\n😀中\r", 2), 4);
    assert_eq!(find("é\n😀中\r", 4), 4);
    assert_eq!(find("é\n😀中\r", 5), -1);
    assert_eq!(find("x😀", 0), -1);
    assert_eq!(find("", 0), -1);
    assert_eq!(typed::index_of_any_ascii_from(&"é\n".into(), &"".into(), 0).unwrap(), -1);
    assert!(typed::index_of_any_ascii_from(&"é".into(), &"x".into(), 2).is_err());
    assert!(typed::index_of_any_ascii_from(&"é".into(), &"x".into(), -1).is_err());
    assert!(typed::index_of_any_ascii_from(&"é".into(), &"é".into(), 1).is_err());
}

#[test]
fn ascii_search_preserves_scalar_indices_across_utf8_boundaries() {
    for padding in 0..24 {
        for run in 0..24 {
            let text = format!("{}{}中😀\0\x7f\"\nend", "x".repeat(padding), "é".repeat(run));
            let value = text.as_str().into();
            let length = text.chars().count();
            for candidates in ["\"\\\n", "\0\x7f", "x", ""] {
                let cand_str = candidates.into();
                let expected = text.chars().position(|ch| candidates.contains(ch))
                    .map_or(-1, |i| i as i64);
                assert_eq!(typed::index_of_any_ascii(&value, &cand_str).unwrap(), expected);
                for start in [0, padding, padding + run, length] {
                    let expected = text.chars().skip(start).position(|ch| candidates.contains(ch))
                        .map_or(-1, |i| (start + i) as i64);
                    assert_eq!(typed::index_of_any_ascii_from(&value, &cand_str, start as i64).unwrap(), expected);
                }
            }
        }
    }
}

// __str_to_chars: bulk materialise the whole char[] in one native call — the
// array-view primitive backing script-side string ops (String.ToCharArray →
// IndexOf/…). Must yield Unicode scalars (chars), not bytes.
#[test]
fn to_chars_yields_scalars() {
    let ctx = VmContext::new();
    let out = str_to_chars(&ctx, &"héllo".into());
    match out {
        Value::Array(a) => {
            let got: Vec<char> = a.borrow().iter_boxed().map(|v| match v {
                Value::Char(c) => c,
                other => panic!("expected char, got {:?}", other),
            }).collect();
            // "héllo" = 5 scalars (é is one scalar though 2 UTF-8 bytes).
            assert_eq!(got, vec!['h', 'é', 'l', 'l', 'o']);
        }
        other => panic!("expected Array, got {:?}", other),
    }
}

#[test]
fn to_chars_empty() {
    let ctx = VmContext::new();
    let out = str_to_chars(&ctx, &"".into());
    match out {
        Value::Array(a) => assert_eq!(a.borrow().len(), 0),
        other => panic!("expected empty Array, got {:?}", other),
    }
}

#[test]
fn from_chars_preserves_scalars_and_embedded_nul() {
    let ctx = VmContext::new();
    let long_ascii = "x".repeat(4096);
    let boundary_ascii = "\0abc\x7f";
    let boundary_non_ascii = format!("{}\u{80}", "a".repeat(256));
    for (text, expect_ascii) in [
        ("", true),
        ("abc", true),
        (boundary_ascii, true),
        ("1234567\x7f", true),
        ("1234567\u{80}", false),
        ("12345678😀1234567", false),
        (long_ascii.as_str(), true),
        (boundary_non_ascii.as_str(), false),
        ("a\0é中😀\u{10ffff}", false),
    ] {
        let array = str_to_chars(&ctx, &text.into());
        let got = str_from_chars(&ctx, &array).unwrap();
        assert_eq!(&*got, text);
        assert_eq!(got.is_ascii(), expect_ascii);
    }
}

#[test]
fn from_chars_checks_nonpacked_elements() {
    use crate::object::ArrayObject;
    let ctx = VmContext::new();
    let chars = ArrayObject::alloc_frozen(ctx.heap(), &[Value::Char('x'), Value::Char('中')]);
    assert_eq!(&*str_from_chars(&ctx, &chars).unwrap(), "x中");
    let mixed = ArrayObject::alloc_untyped(ctx.heap(), vec![Value::Char('x'), Value::I64(65)]);
    assert!(matches!(str_from_chars(&ctx, &mixed), Err(BuiltinError::Argument(_))));
}

fn strings_of(v: Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.borrow().iter_boxed().map(|v| match v {
            Value::Str(s) => s.to_string(),
            other => panic!("expected string, got {:?}", other),
        }).collect(),
        other => panic!("expected Array, got {:?}", other),
    }
}

// __str_split: non-overlapping, left-to-right, empty pieces kept (the script
// `String.Split(string)` contract), multi-byte text split on char boundaries.
#[test]
fn split_keeps_empty_pieces_and_matches_left_to_right() {
    let ctx = VmContext::new();
    let split = |s: &str, sep: &str| strings_of(str_split(&ctx, &s.into(), sep).unwrap());
    assert_eq!(split("a,b,,c", ","), vec!["a", "b", "", "c"]);
    assert_eq!(split(",a,", ","), vec!["", "a", ""]);
    assert_eq!(split("abc", ","), vec!["abc"]);
    assert_eq!(split("", ","), vec![""]);
    assert_eq!(split("aaa", "aa"), vec!["", "a"]);
    assert_eq!(split("x->y->z", "->"), vec!["x", "y", "z"]);
    assert_eq!(split("你,好,世界", ","), vec!["你", "好", "世界"]);
    assert!(str_split(&ctx, &"a".into(), "").is_err());
}

// __str_join: interleave with the separator, one allocation; non-string elements rejected.
#[test]
fn join_interleaves_and_rejects_non_strings() {
    let ctx = VmContext::new();
    let arr = |xs: &[&str]| ctx.heap().alloc_array_typed(
        "string", xs.iter().map(|s| Value::Str(ctx.heap().alloc_str(s))).collect());
    let join = |sep: &str, a: Value| str_join(&ctx, &ctx.heap().alloc_str(sep), &a).map(|s| s.to_string());
    assert_eq!(join(";", arr(&["a", "b", "c"])).unwrap(), "a;b;c");
    assert_eq!(join(", ", arr(&["x", "", "y"])).unwrap(), "x, , y");
    assert_eq!(join("-", arr(&["solo"])).unwrap(), "solo");
    assert_eq!(join("-", arr(&[])).unwrap(), "");
    let bad = ctx.heap().alloc_array_typed("string", vec![Value::Str(ctx.heap().alloc_str("a")), Value::Null]);
    assert!(join(",", bad).is_err());
}

/// null 字符串接收者 → `NullReferenceException`（消息与 `VCall` 撞上 null 时同一条），不是内部错误；
/// null 实参同类。引擎的 builtin 错误出口按 `Throw` 构造异常（`corelib::builtin_error_exception`）。
#[test]
fn null_string_receiver_is_a_null_reference() {
    use crate::exec::ops::object::Throw;
    let ctx = VmContext::new();
    let _nre = |e: anyhow::Error| {
        let t = e.downcast::<Throw>().expect("typed throw");
        assert_eq!(t.class, "Std.NullReferenceException");
        t.msg
    };
    let typed_nre = |name: &str, args: &[Value]| match crate::exec::builtin_dispatch::exec_builtin_value(&ctx, name, args)
        .unwrap_err().downcast::<crate::exec::builtin_abi::BuiltinError>() {
        Ok(crate::exec::builtin_abi::BuiltinError::NullReference(m)) => m,
        other => panic!("expected a NullReference, got {other:?}"),
    };
    assert_eq!(typed_nre("__str_length", &[Value::Null]), "cannot read property `Length` of a null reference");
    assert_eq!(typed_nre("__str_char_at", &[Value::Null, Value::I64(0)]), "cannot call method `CharAt` on a null reference");
    assert_eq!(typed_nre("__str_to_chars", &[Value::Null]),
        "cannot call method `ToCharArray` on a null reference");
    assert_eq!(typed_nre("__str_substring", &[Value::Null, Value::I64(0), Value::I64(0)]),
        "cannot call method `Substring` on a null reference");
    // `CompareTo(null)` is 1 (.NET: any string sorts after null); a null receiver throws.
    assert_eq!(crate::exec::builtin_dispatch::exec_builtin_value(&ctx, "__str_compare_to", &[Value::Str("a".into()), Value::Null]).unwrap(),
        Value::I64(1));
    assert!(crate::exec::builtin_dispatch::exec_builtin_value(&ctx, "__str_compare_to", &[Value::Null, Value::Str("a".into())])
        .unwrap_err().downcast_ref::<crate::exec::builtin_abi::BuiltinError>()
        .is_some_and(|e| matches!(e, crate::exec::builtin_abi::BuiltinError::NullReference(m) if m == "cannot call method `CompareTo` on a null reference")));
    // `Equals` 的实参 null 是合法输入（false），只有接收者 null 才抛。
    assert_eq!(crate::exec::builtin_dispatch::exec_builtin_value(&ctx, "__str_equals", &[Value::Str("a".into()), Value::Null]).unwrap(), Value::Bool(false));
    assert_eq!(typed_nre("__str_equals", &[Value::Null, Value::Str("a".into())]),
        "cannot call method `Equals` on a null reference");
}

/// `__str_split` 的接收者同样报 `null_call`（不是「第 0 个实参」）。
#[test]
fn null_split_receiver_names_the_method() {
    let ctx = VmContext::new();
    let e = crate::exec::builtin_dispatch::exec_builtin_value(&ctx, "__str_split", &[Value::Null, Value::Str(",".into())])
        .unwrap_err().downcast::<crate::exec::builtin_abi::BuiltinError>().ok();
    assert!(matches!(e, Some(crate::exec::builtin_abi::BuiltinError::NullReference(m)) if m == "cannot call method `Split` on a null reference"));
}

// ── P1-8 批次 10 性能形态钉(CI bench 抓过两笔回归,此处钉实现形态不被改回) ──
#[test]
fn join_and_concat_parts_match_on_large_arrays() {
    let ctx = VmContext::new();
    let arr = |xs: &[&str]| ctx.heap().alloc_array_typed(
        "string", xs.iter().map(|s| Value::Str(ctx.heap().alloc_str(s))).collect());
    let words: Vec<&str> = (0..20_000).map(|i| match i % 3 { 0 => "aa", 1 => "bbb", _ => "c" }).collect();
    let sep = ctx.heap().alloc_str(",");
    let joined = str_join(&ctx, &sep, &arr(&words)).unwrap();
    let expect = words.join(",");
    assert_eq!(joined.as_str(), expect);
    let back = str_split(&ctx, &joined, ",").unwrap();
    assert_eq!(strings_of(back), words);
    // ConcatParts 取前缀 = 无分隔符直拼(它与 Join 的分工:前者是 StringBuilder
    // ToString 的地板,不插分隔符)。
    let parts_val = arr(&words);
    let head32 = str_concat_parts(&ctx, &parts_val, 32).unwrap();
    assert_eq!(head32.as_str(), words[..32].concat());
    assert!(head32.is_known_ascii());
    let head100 = str_concat_parts(&ctx, &parts_val, 100).unwrap();
    assert_eq!(head100.as_str(), words[..100].concat());
}

// 回归 2(split):经 Vec<String> 返回会每片双分配(bench ~+29%)。形态钉:
// split 的产物必须是 GC string[](REF backing),不是 MIXED——直接读模式。
#[test]
fn split_returns_a_ref_backed_string_array() {
    let ctx = VmContext::new();
    let out = str_split(&ctx, &ctx.heap().alloc_str("a,b,c"), ",").unwrap();
    match out {
        Value::Array(a) => {
            assert_eq!(a.borrow().mode(), crate::object::ArrayMode::Ref,
                "split 的 string[] 必须是 REF backing(逐片 GC 串),不是 MIXED");
            assert_eq!(a.borrow().len(), 3);
        }
        other => panic!("expected Array, got {:?}", other),
    }
}

// substring 越界的异常类型(批次 10 收敛为 ArgumentOutOfRange)与文案钉。
#[test]
fn substring_out_of_range_is_argument_out_of_range() {
    let ctx = VmContext::new();
    let e = str_substring(&ctx, &ctx.heap().alloc_str("hello"), 3, 5).unwrap_err();
    assert!(matches!(e, crate::exec::builtin_abi::BuiltinError::ArgumentOutOfRange(ref m)
        if m.contains("range [3, 8) out of bounds (length 5)")), "{e:?}");
}

// str_hash_code: FNV answer memoized in the string block's dead kind word —
// immutable input, constant answer, second read O(1) (runtime-audit X-5).
#[test]
fn str_hash_code_is_stable_and_memoized() {
    use crate::object::Str;
    let s = Str::new_leaked("hello, world");
    assert_eq!(s.memoized_hash_code(), None, "fresh block carries no memo");
    let h1 = str_hash_code(&s);
    assert_eq!(str_hash_code(&s), h1, "stable across calls");
    assert_eq!(s.memoized_hash_code(), Some(h1), "the answer is memoized");
    // Same content, another block: same answer, memoized independently.
    let s2 = Str::new_leaked("hello, world");
    assert_eq!(str_hash_code(&s2), h1);
    assert_eq!(s2.memoized_hash_code(), Some(h1));
    // Pin the FNV-1a reference value — memoization must not change the answer.
    let mut hash: u32 = 2_166_136_261;
    for b in b"hello, world" {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(16_777_619);
    }
    assert_eq!(h1, (hash & 0x7fff_ffff) as i64);
}

#[test]
fn replace_char_and_identity_slices_preserve_block_and_utf8_widths() {
    let ctx = VmContext::new();
    let ascii = ctx.heap().alloc_str("src/runtime/core/string.rs");
    assert!(ascii.is_known_ascii());

    // Zero-hit / same-char replace_char and full-range substring return the exact same GC block.
    let miss_ascii = str_replace_char(&ctx, &ascii, '\\', '/').unwrap();
    assert_eq!(miss_ascii.as_ptr(), ascii.as_ptr(), "0-hit ASCII replace must be zero-alloc");
    let miss_non_ascii = str_replace_char(&ctx, &ascii, '中', '/').unwrap();
    assert_eq!(miss_non_ascii.as_ptr(), ascii.as_ptr(), "non-ASCII target on ASCII string must skip scan");
    let same = str_replace_char(&ctx, &ascii, '/', '/').unwrap();
    assert_eq!(same.as_ptr(), ascii.as_ptr(), "old == new must be zero-alloc");
    let full_sub = str_substring(&ctx, &ascii, 0, ascii.len() as i64).unwrap();
    assert_eq!(full_sub.as_ptr(), ascii.as_ptr(), "full-range substring must be zero-alloc");
    let part_sub = str_substring(&ctx, &ascii, 4, 7).unwrap();
    assert_eq!(part_sub.as_str(), "runtime");
    assert!(part_sub.is_known_ascii(), "ASCII slice must inherit is_known_ascii without rescan");

    // 1-element ConcatParts / Join return the single element block directly.
    let single = ctx.heap().alloc_array_typed("string", vec![Value::Str(ascii)]);
    assert_eq!(str_concat_parts(&ctx, &single, 1).unwrap().as_ptr(), ascii.as_ptr());
    assert_eq!(str_join(&ctx, &ctx.heap().alloc_str(","), &single).unwrap().as_ptr(), ascii.as_ptr());

    // Hit paths: ASCII -> ASCII (1B -> 1B), ASCII -> UTF-8 (1B -> 3B), UTF-8 -> ASCII (2B -> 1B), UTF-8 -> 4B.
    let win = ctx.heap().alloc_str("a\\b\\c\\");
    let posix = str_replace_char(&ctx, &win, '\\', '/').unwrap();
    assert_eq!(posix.as_str(), "a/b/c/");
    assert!(posix.is_known_ascii());

    let expanded = str_replace_char(&ctx, &win, '\\', '中').unwrap();
    assert_eq!(expanded.as_str(), "a中b中c中");
    assert!(!expanded.is_known_ascii());

    let shrunk = str_replace_char(&ctx, &ctx.heap().alloc_str("héllé"), 'é', 'e').unwrap();
    assert_eq!(shrunk.as_str(), "helle");
    assert!(shrunk.is_known_ascii(), "replacing all non-ASCII chars with ASCII re-detects ASCII");

    let emoji = str_replace_char(&ctx, &ctx.heap().alloc_str("中-中"), '中', '😀').unwrap();
    assert_eq!(emoji.as_str(), "😀-😀");
}

#[test]
fn index_of_fast_paths_agree_between_ascii_and_utf8() {
    let ctx = VmContext::new();
    for sample in ["", "abcdefabc", "é😀abc中abc😀"] {
        let s = ctx.heap().alloc_str(sample);
        for c in ['a', 'c', 'z', 'é', '😀', '中'] {
            let chars: Vec<char> = sample.chars().collect();
            let exp_first = chars.iter().position(|&x| x == c).map_or(-1, |i| i as i64);
            let exp_last = chars.iter().rposition(|&x| x == c).map_or(-1, |i| i as i64);
            assert_eq!(typed::index_of_char(&s, c), exp_first, "index_of_char({sample:?}, {c:?})");
            assert_eq!(typed::last_index_of_char(&s, c), exp_last, "last_index_of_char({sample:?}, {c:?})");
        }
        for needle in ["", "abc", "bc", "z", "é😀", "中a", "😀"] {
            let n = ctx.heap().alloc_str(needle);
            let exp_first = if needle.is_empty() {
                0
            } else {
                sample.find(needle).map_or(-1, |b| sample[..b].chars().count() as i64)
            };
            let exp_last = if needle.is_empty() {
                sample.chars().count() as i64
            } else {
                sample.rfind(needle).map_or(-1, |b| sample[..b].chars().count() as i64)
            };
            assert_eq!(typed::index_of(&s, &n), exp_first, "index_of({sample:?}, {needle:?})");
            assert_eq!(typed::last_index_of(&s, &n), exp_last, "last_index_of({sample:?}, {needle:?})");
        }
    }
}

#[test]
fn index_of_any_ascii_caches_masks_and_matches_scalar_indices() {
    let ctx = VmContext::new();
    let esc: String = (0u8..32).map(|b| b as char).chain(['"', '\\']).collect();
    let esc_s = ctx.heap().alloc_str(&esc);
    let same_len_other: String = (33u8..67).map(|b| b as char).collect();
    let other_s = ctx.heap().alloc_str(&same_len_other);
    let wide: String = (0u8..96).map(|b| b as char).collect();
    let wide_s = ctx.heap().alloc_str(&wide);
    let empty_s = ctx.heap().alloc_str("");
    let bad_s = ctx.heap().alloc_str("abcé");

    // Repeated calls with same candidates hit cache; ASCII and UTF-8 return scalar indices.
    let ascii_clean = ctx.heap().alloc_str("abcdefghijklmnopqrstuvwxyz0123456789");
    let ascii_hit = ctx.heap().alloc_str("0123456789abcdef\nghi");
    let utf8_hit = ctx.heap().alloc_str("你好😀world\"end");
    for _ in 0..3 {
        assert_eq!(typed::index_of_any_ascii(&ascii_clean, &esc_s).unwrap(), -1);
        assert_eq!(typed::index_of_any_ascii(&ascii_hit, &esc_s).unwrap(), 16);
        assert_eq!(typed::index_of_any_ascii(&utf8_hit, &esc_s).unwrap(), 8);
    }

    // Same-length different candidate string must invalidate the cache entry cleanly.
    assert_eq!(typed::index_of_any_ascii(&ascii_clean, &other_s).unwrap(), 26); // '0' (48 in 33..67)
    // > 64 byte candidate set bypasses cache and matches properly.
    assert_eq!(typed::index_of_any_ascii(&ascii_clean, &wide_s).unwrap(), 26); // '0' (48 < 96)
    // Empty candidates -> -1; non-ASCII candidates -> error.
    assert_eq!(typed::index_of_any_ascii(&ascii_hit, &empty_s).unwrap(), -1);
    assert!(typed::index_of_any_ascii(&ascii_hit, &bad_s).is_err());
    // index_of_any_ascii_from shares the same cache and handles start offset.
    assert_eq!(typed::index_of_any_ascii_from(&utf8_hit, &esc_s, 3).unwrap(), 8);
    assert_eq!(typed::index_of_any_ascii_from(&utf8_hit, &esc_s, 9).unwrap(), -1);
}

