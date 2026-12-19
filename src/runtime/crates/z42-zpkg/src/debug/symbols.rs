//! Source locations and variable records decoded from debug sections.

use std::sync::Arc;

/// An entry in a function's local variable table: register `reg` holds variable `name`.
#[derive(Debug, Clone)]
pub struct LocalVar {
    pub name: Arc<str>,
    pub reg:  u16,
}

/// An entry in a function's source-line mapping table.
///
/// span-column-propagate (zbc 1.1): `column` carries 1-based
/// source column from `Span.Column`. Value `0` means unknown (legacy
/// hand-rolled IR or pre-1.1 zbc never reach here — reader rejects).
#[derive(Debug, Clone)]
pub struct LineEntry {
    pub block:  u32,
    pub instr:  u32,
    pub line:   u32,
    pub file:   Option<Arc<str>>,
    pub column: u32,
}

/// An executable source-line start in a table sorted by bytecode position.
/// The last mapping at a position wins. A line can bind once in each run within
/// a basic block, regardless of column changes.
pub fn breakpoint_line(table: &[LineEntry], index: usize) -> Option<&LineEntry> {
    let entry = table.get(index)?;
    let position = (entry.block, entry.instr);
    if entry.line == 0 || entry.file.is_none()
        || table.get(index + 1).is_some_and(|next| (next.block, next.instr) == position)
    {
        return None;
    }
    let previous = table[..index].iter().rev()
        .find(|previous| (previous.block, previous.instr) != position);
    previous.is_none_or(|previous| {
        previous.block != entry.block || previous.line != entry.line || previous.file != entry.file
    }).then_some(entry)
}

#[derive(Default, Clone, Debug)]
pub struct DebugFuncEntry {
    pub line_table: Vec<crate::debug::LineEntry>,
    pub local_vars: Vec<crate::debug::LocalVar>,
}

