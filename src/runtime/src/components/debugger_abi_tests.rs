use super::*;

fn entry(block: u32, instr: u32, line: u32, file: Option<&str>) -> LineEntry {
    LineEntry {
        block,
        instr,
        line,
        file: file.map(str::to_owned),
        column: 1,
    }
}

#[test]
fn resolve_source_line_matches_line_starts_and_last_duplicate() {
    let table = vec![
        entry(0, 0, 10, Some("a.z42")),
        entry(0, 0, 12, Some("a.z42")),
        entry(0, 1, 12, Some("a.z42")),
        entry(0, 2, 0, Some("a.z42")),
        entry(0, 3, 15, Some("a.z42")),
    ];
    let hit = resolve_source_line(&table, 0, 0);
    assert_eq!(hit.line, 12);
    let file = unsafe {
        core::str::from_utf8(core::slice::from_raw_parts(hit.file_ptr, hit.file_len)).unwrap()
    };
    assert_eq!(file, "a.z42");

    // Continuation of line 12 at instr 1 is not a new line start.
    assert_eq!(resolve_source_line(&table, 0, 1).line, 0);
    // Line 0 is ignored.
    assert_eq!(resolve_source_line(&table, 0, 2).line, 0);
    // Line 15 starts a new run.
    assert_eq!(resolve_source_line(&table, 0, 3).line, 15);
    // Absent bytecode position returns NONE.
    assert_eq!(resolve_source_line(&table, 1, 0).line, 0);
}
