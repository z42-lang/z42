//! Source-level debugging for z42 bytecode.

use z42_zpkg::debug::LineEntry;
pub mod component;
mod session;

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
    for index in 0..table.len() {
        let Some(entry) = z42_zpkg::debug::breakpoint_line(table, index) else { continue };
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
mod tests;
