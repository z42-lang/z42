//! Source-level debugging for z42 bytecode.

pub mod component;
mod session;
#[cfg(not(target_arch = "wasm32"))]
mod transport;

/// One sorted source-line table entry for a decoded function body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LineEntry {
    pub block: u32,
    pub instr: u32,
    pub file: Option<String>,
    pub line: u32,
    pub column: u32,
}

/// A bytecode position within one function's decoded body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BreakpointSite {
    pub block: u32,
    pub instruction: u32,
}

fn breakpoint_line(table: &[LineEntry], index: usize) -> Option<&LineEntry> {
    let entry = table.get(index)?;
    let position = (entry.block, entry.instr);
    if entry.line == 0
        || entry.file.is_none()
        || table
            .get(index + 1)
            .is_some_and(|next| (next.block, next.instr) == position)
    {
        return None;
    }
    let previous = table[..index]
        .iter()
        .rev()
        .find(|previous| (previous.block, previous.instr) != position);
    previous
        .is_none_or(|previous| {
            previous.block != entry.block
                || previous.line != entry.line
                || previous.file != entry.file
        })
        .then_some(entry)
}

/// Bind an exact source line against one function's sorted line table.
///
/// Each result starts a run of the requested source line within a basic block.
/// Column changes within that run do not introduce additional line breakpoints.
/// At duplicate bytecode positions, the last entry wins, as in stack traces.
pub fn bind_source_line(table: &[LineEntry], file: &str, line: u32) -> Vec<BreakpointSite> {
    let mut sites = Vec::new();
    for index in 0..table.len() {
        let Some(entry) = breakpoint_line(table, index) else {
            continue;
        };
        if entry.line == line && entry.file.as_deref() == Some(file) {
            sites.push(BreakpointSite {
                block: entry.block,
                instruction: entry.instr,
            });
        }
    }
    sites
}

#[cfg(test)]
#[path = "breakpoint_tests.rs"]
mod breakpoint_tests;
