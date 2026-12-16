use super::*;

#[test]
fn single_segment_entries_point_into_input() {
    let bytes = [
        2, 0, 0, 0, 3, b'S', b't', b'd', 1, b'T',
        3, 0, 0, 0, 0, 1, 1, 2, 0, 1,
    ];
    let strings = read_strs(&bytes).unwrap();
    assert_eq!(strings.len(), 3);
    assert_eq!(strings[0], "");
    assert!(matches!(strings[1], Cow::Borrowed(value) if value.as_ptr() == bytes[9..].as_ptr()));
    assert!(matches!(&strings[2], Cow::Owned(value) if value == "Std.T"));
    assert_eq!(read_strs_at(&bytes, &[2, 1, 2], None).unwrap(), ["Std.T", "T", "Std.T"]);
}
