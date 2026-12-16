//! REPL script registration and portable adapter. The terminal/history backend is optional.
pub mod registration;
#[cfg(feature = "backend")]
mod editor;
#[cfg(feature = "backend")]
pub use editor::{
    z42_repl_abi_version, z42_repl_free, z42_repl_last_error, z42_repl_readline,
    z42_repl_set_keywords, Z42_REPL_EOF, Z42_REPL_ERROR, Z42_REPL_INTERRUPT, Z42_REPL_LINE,
    Z42_REPL_NO_EDITOR,
};
#[cfg(feature = "backend")]
pub(crate) use editor::{call_complete, call_key_edit, highlight};
pub use registration::z42_repl_module;
