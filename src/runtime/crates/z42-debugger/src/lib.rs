//! Source-level debugging for z42 bytecode.

use z42_zpkg::debug::LineEntry;
mod session;
pub use session::{DebugSession, DebugStop};

/// A bytecode position within one function's decoded body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BreakpointSite {
    pub block: u32,
    pub instruction: u32,
}

/// Bind an exact source line against one function's sorted line table.
///
/// Each result starts a run of the requested source line within a basic block.
/// Column changes within that run do not introduce additional line breakpoints.
/// At duplicate bytecode positions, the last entry wins, as in stack traces.
pub fn bind_source_line(table: &[LineEntry], file: &str, line: u32) -> Vec<BreakpointSite> {
    let mut sites = Vec::new();
    for (index, entry) in table.iter().enumerate() {
        if table
            .get(index + 1)
            .is_some_and(|next| (next.block, next.instr) == (entry.block, entry.instr))
        {
            continue;
        }
        if line != 0
            && entry.line == line
            && entry.file.as_deref() == Some(file)
            && starts_line(table, index)
        {
            sites.push(BreakpointSite {
                block: entry.block,
                instruction: entry.instr,
            });
        }
    }
    sites
}

fn starts_line(table: &[LineEntry], index: usize) -> bool {
    let entry = &table[index];
    let previous = table[..index]
        .iter()
        .rev()
        .find(|previous| (previous.block, previous.instr) != (entry.block, entry.instr));
    previous.is_none_or(|previous| {
        previous.block != entry.block || previous.line != entry.line || previous.file != entry.file
    })
}

#[cfg(test)]
#[path = "breakpoint_tests.rs"]
mod tests;
