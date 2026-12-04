use super::*;

fn entry(block: u32, instr: u32, file: Option<&str>, line: u32, column: u32) -> LineEntry {
    LineEntry {
        block,
        instr,
        file: file.map(str::to_owned),
        line,
        column,
    }
}

#[test]
fn binds_each_run_of_a_line_including_distinct_control_flow_paths() {
    let table = [
        entry(0, 0, Some("main.z42"), 10, 1),
        entry(0, 2, Some("main.z42"), 10, 12),
        entry(0, 3, Some("main.z42"), 11, 1),
        entry(0, 4, Some("main.z42"), 10, 1),
        entry(1, 0, Some("main.z42"), 10, 1),
    ];
    assert_eq!(
        bind_source_line(&table, "main.z42", 10),
        [
            BreakpointSite {
                block: 0,
                instruction: 0
            },
            BreakpointSite {
                block: 0,
                instruction: 4
            },
            BreakpointSite {
                block: 1,
                instruction: 0
            },
        ]
    );
}

#[test]
fn ignores_unmapped_lines_and_obsolete_entries_at_the_same_position() {
    let table = [
        entry(0, 0, Some("main.z42"), 10, 1),
        entry(0, 0, Some("other.z42"), 10, 1),
        entry(0, 1, None, 10, 1),
        entry(0, 2, Some("main.z42"), 0, 0),
    ];
    assert!(bind_source_line(&table, "main.z42", 10).is_empty());
    assert!(bind_source_line(&table, "main.z42", 0).is_empty());
    assert!(bind_source_line(&[], "main.z42", 10).is_empty());
    assert_eq!(
        bind_source_line(&table, "other.z42", 10),
        [BreakpointSite {
            block: 0,
            instruction: 0
        },]
    );
}
