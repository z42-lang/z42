//! Immutable string handles and character indexing.
//!
//! ```
//! use z42::object::{string, Str};
//! let text = Str::from("a界");
//! assert_eq!(string::char_len(&text), 2);
//! assert_eq!(string::char_at(&text, 1), Some('界'));
//! assert_eq!(string::byte_range(&text, 1, 1), Some((1, 4)));
//! ```
//! ```compile_fail
//! use z42::object::string::vstr::Str;
//! ```
//! ```compile_fail
//! use z42::object::string::str_meta::char_len;
//! ```

mod vstr;
mod str_meta;
pub(crate) mod ascii;
#[cfg(all(feature = "jit", target_pointer_width = "64"))]
pub mod jit_layout;
pub use str_meta::{byte_range, char_at, char_len};
pub use vstr::Str;

#[cfg(all(test, z42_test_facade))]
mod vstr_tests;
