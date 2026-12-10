//! Compile-time OS backend selection. No runtime dispatch or VM types.
#[cfg_attr(all(unix, not(target_arch = "wasm32")), path = "unix/mod.rs")]
#[cfg_attr(windows, path = "windows/mod.rs")]
#[cfg_attr(target_arch = "wasm32", path = "wasm/mod.rs")]
#[cfg_attr(not(any(unix, windows, target_arch = "wasm32")), path = "fallback/mod.rs")]
mod backend;
mod common;

#[cfg(feature = "desktop-debugger")]
mod debug_stdio;
#[cfg(feature = "desktop-debugger")]
pub(super) use debug_stdio::reserve_debug_stdio;

pub(super) use backend::{fs, mem, net, process, random, signal, system, thread, time};
