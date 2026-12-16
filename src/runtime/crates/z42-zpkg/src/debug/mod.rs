//! Source-level debug records and frame-name queries. No VM state or execution.

mod frames;
mod symbols;

pub use frames::{display_source_file, format_frame_name, for_each_frame_name_piece, frame_file};
pub use symbols::{breakpoint_line, DebugFuncEntry, LineEntry, LocalVar};
pub use frames::{resolve_line, resolve_line_entry};
