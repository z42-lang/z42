//! Compile-time OS backend selection. No runtime dispatch or VM types.
#[cfg_attr(all(unix, not(target_arch = "wasm32")), path = "unix.rs")]
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(target_arch = "wasm32", path = "wasm.rs")]
#[cfg_attr(not(any(unix, windows, target_arch = "wasm32")), path = "fallback.rs")]
mod backend;
mod common;

#[cfg(feature = "desktop-debugger")]
mod debug_stdio;
#[cfg(feature = "desktop-debugger")]
pub(super) use debug_stdio::reserve_debug_stdio;

pub(super) use backend::{fs, io, mem, net, process, random, signal, system, thread, time};
