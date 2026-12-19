use super::{escape_field, parse_u32_csv, unescape_field, valid_relative};

#[test]
fn escape_and_unescape_round_trip() {
    let samples = [
        "",
        "plain text",
        "tab\there\nnewline\rcr\\slash",
        "中文 界 \\t \\n",
    ];
    for s in samples {
        let enc = escape_field(s);
        assert!(!enc.contains(['\t', '\n', '\r']), "encoded must stay single-line/field: {enc:?}");
        assert_eq!(unescape_field(&enc).unwrap(), s);
    }
    assert!(unescape_field("bad\\").is_err());
    assert!(unescape_field("bad\\x").is_err());
}

#[test]
fn parse_u32_csv_validates_lines() {
    assert_eq!(parse_u32_csv("").unwrap(), Vec::<u32>::new());
    assert_eq!(parse_u32_csv("5").unwrap(), vec![5]);
    assert_eq!(parse_u32_csv("5,12,100").unwrap(), vec![5, 12, 100]);
    assert!(parse_u32_csv("0").is_err());
    assert!(parse_u32_csv("abc").is_err());
}

#[test]
fn valid_relative_rejects_traversal() {
    assert!(valid_relative("src/Main.z42"));
    assert!(!valid_relative(""));
    assert!(!valid_relative("../Main.z42"));
    assert!(!valid_relative("/abs/Main.z42"));
}
