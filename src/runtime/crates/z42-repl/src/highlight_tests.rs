use super::*;

fn with_kw<T>(f: impl FnOnce() -> T) -> T {
    set_keywords("void\nint\nif\nreturn\nvar");
    f()
}

/// 着色只加 ANSI 序列，不改变可见文本——把序列剥掉必须还原成原串。
fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == 0x1b {
            while i < b.len() && b[i] != b'm' {
                i += 1;
            }
            i += 1;
        } else {
            let n = utf8_len(b[i]);
            out.push_str(&s[i..(i + n).min(s.len())]);
            i += n;
        }
    }
    out
}

#[test]
fn roundtrip_preserves_text() {
    with_kw(|| {
        for line in [
            "void Main() { int x = 1; }",
            r#"Console.WriteLine("hi \" there");"#,
            "// 全行注释",
            "/* 块 */ var y = 0x1F;",
            r#"var s = """raw "quoted" here""";"#,
            "中文标识符也不该被切坏 x = 1;",
            "for (i = 0; i < 10; i = i + 1)",
            "1..2",
            "'a' '\\n'",
        ] {
            assert_eq!(strip_ansi(&highlight_line(line)), line, "line: {line}");
        }
    });
}

#[test]
fn keywords_colored_identifiers_not() {
    with_kw(|| {
        let h = highlight_line("void Foo");
        assert!(h.contains(&format!("{KEYWORD}void{RESET}")));
        assert!(!h.contains(&format!("{KEYWORD}Foo{RESET}")));
    });
}

#[test]
fn keyword_substring_is_not_a_keyword() {
    with_kw(|| {
        // `interned` 以 `int` 开头，但不是关键字——整词匹配，不是前缀匹配
        let h = highlight_line("interned");
        assert!(!h.contains(KEYWORD), "got: {h:?}");
    });
}

#[test]
fn keyword_inside_string_is_not_colored() {
    with_kw(|| {
        let h = highlight_line(r#""void""#);
        assert!(h.contains(STRING));
        assert!(!h.contains(KEYWORD));
    });
}

#[test]
fn no_keywords_installed_still_colors_strings() {
    set_keywords("");
    let h = highlight_line(r#"void x = "s";"#);
    assert!(!has_keywords());
    assert!(h.contains(STRING), "字符串仍应着色");
    assert!(!h.contains(KEYWORD), "没有关键字表时不得猜");
}

#[test]
fn unterminated_forms_do_not_panic() {
    with_kw(|| {
        for line in ["\"unterminated", "/* unterminated", "'", r#"""" "#, "\\"] {
            let _ = highlight_line(line);
        }
    });
}
