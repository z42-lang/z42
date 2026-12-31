use super::*;

#[test]
fn detects_markers() {
    assert!(has_markers("$mta:0"));
    assert!(has_markers("Std.Collections.List<$cta:1@Demo.Bag>"));
    assert!(!has_markers("Std.MulticastException$1"));   // arity mangle is not a marker
    assert!(!has_markers("Demo.Entry"));
    assert!(has_method_markers("Demo.Box<$mta:2>"));
    assert!(!has_method_markers("Demo.Box<$cta:0@Demo.G>"));
}

#[test]
fn parses_both_kinds() {
    assert_eq!(parse_marker("$mta:12>"), Some((Marker::Method(12), 7)));
    assert_eq!(
        parse_marker("$cta:0@Demo.Box$1,int>"),
        Some((Marker::Class { index: 0, owner: "Demo.Box$1" }, "$cta:0@Demo.Box$1".len())),
    );
    assert_eq!(parse_marker("$cta:0"), None);       // owner is required
    assert_eq!(parse_marker("$cta:0@>"), None);
    assert_eq!(parse_marker("$mta:x"), None);
    assert_eq!(parse_marker("$1"), None);
}

#[test]
fn marker_indices_respect_usize_limits_and_consume_only_ascii_digits() {
    let max = format!("$mta:000{}", usize::MAX);
    assert_eq!(parse_marker(&max), Some((Marker::Method(usize::MAX), max.len())));
    assert_eq!(parse_marker(&format!("{max}0")), None);
    assert_eq!(parse_marker("$mta:01甲"), Some((Marker::Method(1), 7)));
    assert_eq!(parse_marker("$mta:０"), None);
    assert_eq!(parse_marker("$mta:"), None);
}

#[test]
fn substitutes_nested_and_keeps_unresolved() {
    let r = substitute("Std.Collections.Dictionary<$mta:0,Demo.Box<$cta:1@Demo.G>>", |m| match m {
        Marker::Method(0) => Some("string".to_string()),
        Marker::Class { index: 1, owner: "Demo.G" } => Some("Demo.Entry".to_string()),
        _ => None,
    });
    assert_eq!(r, "Std.Collections.Dictionary<string,Demo.Box<Demo.Entry>>");
    // Unresolvable markers stay as they are; plain `$` (arity mangles) pass through.
    assert_eq!(substitute("Demo.Pair$2<$mta:3>", |_| None), "Demo.Pair$2<$mta:3>");
    assert_eq!(substitute("$mta:0[]", |_| Some("int".into())), "int[]");
}

#[test]
fn substitute_cow_borrows_what_did_not_change() {
    use std::borrow::Cow;

    let int = |m: Marker<'_>| -> Option<Cow<'static, str>> { let _ = m; Some(Cow::Borrowed("int")) };
    assert!(matches!(substitute_cow("$mta:0", int), Cow::Borrowed("int")), "a whole marker is the answer itself");
    assert!(matches!(substitute_cow("Demo.Box$1", int), Cow::Borrowed("Demo.Box$1")), "no marker: the name itself");
    let none = |m: Marker<'_>| -> Option<Cow<'static, str>> { let _ = m; None };
    assert!(matches!(substitute_cow("Demo.Box<$mta:5>", none), Cow::Borrowed("Demo.Box<$mta:5>")), "unbound: verbatim");
    let replaced = substitute_cow("Demo.Box<$mta:0>", int);
    assert_eq!(replaced, "Demo.Box<int>");
    assert!(matches!(replaced, Cow::Owned(_)));
}

#[test]
fn leading_markers_preserve_suffixes_and_resolve_once() {
    let mut seen = Vec::new();
    let mut bind = |marker: Marker<'_>| {
        seen.push(match marker {
            Marker::Method(i) => i,
            Marker::Class { index, owner } => {
                assert_eq!(owner, "例.类");
                index
            }
        });
        match marker {
            Marker::Method(0) => Some(Cow::Borrowed("例.甲")),
            Marker::Class { .. } => Some(Cow::Owned("乙".to_owned())),
            _ => None,
        }
    };
    assert_eq!(substitute_cow("$mta:0[][]", &mut bind), "例.甲[][]");
    assert_eq!(substitute_cow("$cta:1@例.类?[]", &mut bind), "乙?[]");
    assert!(matches!(substitute_cow("$mta:2[]", &mut bind), Cow::Borrowed("$mta:2[]")));
    assert_eq!(substitute_cow("$mta:2<$mta:0[]>$", &mut bind), "$mta:2<例.甲[]>$");
    assert_eq!(seen, [0, 1, 2, 2, 0]);
}

#[test]
fn mixed_substitutions_preserve_unresolved_spans_and_callback_order() {
    let mut seen = Vec::new();
    let result = substitute_cow("例$1<$mta:7,$mta:0$bad,$cta:2@例.类,$mta:7,$mta:0[]>尾$", |m| {
        match m {
            Marker::Method(i) => {
                seen.push(i);
                (i == 0).then_some(Cow::Borrowed("甲"))
            }
            Marker::Class { index, owner } => {
                assert_eq!(owner, "例.类");
                seen.push(index);
                Some(Cow::Owned("乙".to_owned()))
            }
        }
    });
    assert_eq!(seen, [7, 0, 2, 7, 0]);
    assert_eq!(result, "例$1<$mta:7,甲$bad,乙,$mta:7,甲[]>尾$");
    let empty = substitute_cow("$mta:0$mta:1", |_| Some(Cow::Borrowed("")));
    assert!(matches!(empty, Cow::Owned(s) if s.is_empty()));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_substitute() {
    use std::hint::black_box;
    const N: usize = 500_000;
    for (label, input) in [
        ("plain", "Demo.Box"), ("arity", "Demo.Box$1"), ("unbound", "Demo.Box<$mta:5>"),
        ("whole", "$mta:0"), ("nested", "Demo.Box<$mta:0>"), ("multi", "Pair<$mta:0,$mta:1[]>"),
        ("array", "$mta:0[]"), ("class_array", "$cta:0@Demo.Box[]"), ("open_array", "$mta:5[]"),
        ("mixed", "Pair<$mta:5,$cta:0@Demo.Box>"),
    ] {
        let start = std::time::Instant::now();
        for _ in 0..N {
            black_box(substitute_cow(black_box(input), |m| match m {
                Marker::Method(5) => None,
                _ => Some(Cow::Borrowed("int")),
            }));
        }
        println!("{label} {:.2} ns/op", start.elapsed().as_secs_f64() * 1e9 / N as f64);
    }
}
