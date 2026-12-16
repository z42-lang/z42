use super::parse_action;
use rustyline::{Cmd, Movement};

#[test]
fn empty_is_default() {
    assert!(parse_action("").is_none());
}

#[test]
fn dedent_maps_to_dedent_wholeline() {
    assert!(matches!(parse_action("dedent"), Some(Cmd::Dedent(Movement::WholeLine))));
}

#[test]
fn insert_maps_to_insert_with_text() {
    match parse_action("insert:    ") {
        Some(Cmd::Insert(1, text)) => assert_eq!(text, "    "),
        other => panic!("expected Insert(1, 4 spaces), got {other:?}"),
    }
}

#[test]
fn accept_maps_to_accept_line() {
    assert!(matches!(parse_action("accept"), Some(Cmd::AcceptLine)));
}

#[test]
fn replace_maps_to_replace_wholeline_with_text() {
    // add-repl-rbrace-floor: `}` auto-dedent + Backspace floor drive a whole-line replace;
    // the patched rustyline leaves the cursor after the inserted text.
    match parse_action("replace:    }") {
        Some(Cmd::Replace(Movement::WholeLine, Some(text))) => assert_eq!(text, "    }"),
        other => panic!("expected Replace(WholeLine, Some(\"    }}\")), got {other:?}"),
    }
    // Floor to column 0 replaces the line with just the (empty) target indent.
    match parse_action("replace:") {
        Some(Cmd::Replace(Movement::WholeLine, Some(text))) => assert_eq!(text, ""),
        other => panic!("expected Replace(WholeLine, Some(\"\")), got {other:?}"),
    }
}

#[test]
fn newline_maps_to_insert_newline_plus_indent() {
    match parse_action("newline:    ") {
        Some(Cmd::Insert(1, text)) => assert_eq!(text, "\n    "),
        other => panic!("expected Insert(1, newline+4), got {other:?}"),
    }
    match parse_action("newline:") {
        Some(Cmd::Insert(1, text)) => assert_eq!(text, "\n"),
        other => panic!("expected Insert(1, bare newline), got {other:?}"),
    }
}

#[test]
fn unknown_is_default() {
    assert!(parse_action("frobnicate").is_none());
    assert!(parse_action("insert").is_none());
    assert!(parse_action("dedent ").is_none());
}
