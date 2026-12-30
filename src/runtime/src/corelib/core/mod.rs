//! Foundation builtins shared by the standard library capability groups.

pub(crate) mod convert;
pub(crate) mod string;
pub(crate) mod math;
pub(crate) mod object;
pub(crate) mod reflection;
pub(crate) mod assemblyloadcontext;
pub(crate) mod diagnostics;
pub(crate) mod appprops;
pub(crate) mod array;
pub(crate) mod runtime_config;
pub(crate) mod char;
pub(crate) mod gc;
pub(crate) mod bench;
pub(crate) mod threading;
#[cfg(feature = "interp")]
pub(crate) mod task;
pub(crate) mod monitor;
pub(crate) mod atomic;
pub(crate) mod crypto;
pub(crate) mod symavail;
pub(crate) mod interop;
pub(crate) mod bitops;
pub(crate) mod simd128;
