use super::word_start;

#[test]
fn word_start_excludes_dot_and_stops_at_boundary() {
    assert_eq!(word_start("Console.Wri", 11), 8); // post-`.` prefix only
    assert_eq!(word_start("Con", 3), 0);
    assert_eq!(word_start("  foo", 5), 2);
    assert_eq!(word_start("", 0), 0);
    assert_eq!(word_start("a.b.c", 5), 4);
}
