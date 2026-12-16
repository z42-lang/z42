//! Platform Abstraction Layer (PAL) — single home for every `#[cfg(...)]`
//! split in the runtime.
//!
//! Concern modules expose OS-neutral operations; `sys/` owns platform selection
//! and native implementations. See `docs/internals/src/runtime/pal.md`.
//!
//! # Submodules
//!
//! - [`system`] — hostname / OS version / OS name.
//! - [`fs`] — the per-VM [`fs::Vfs`] trait, `default_vfs`, `glob_match`, and the file-system
//!   OS calls outside it: `make_executable` / `symlink` / `sync_before_rename`, path-list separator.
//!   Its implementations `LocalFs` and `MemoryFs` are exposed by the same `fs` contract.
//! - [`mem`] — page size and decommit / recommit of GC chunk pages.
//! - [`thread`] — stack bounds, thread token, run-on-a-big-stack.
//! - [`time`] — monotonic clock (a tick counter where the target has none).
//! - [`net`] — socket OS bits for `Std.Net`: errno → Winsock code table,
//!   interruptible accept wait, TCP keep-alive knobs.
//! - [`process`] — exit-status decoding, process-tree kill, `PATH` lookup.
//! - [`random`] — OS entropy.
//! - [`dynlib`] — shared-library file names, open, symbol lookup.
//! - [`signal`] — fatal-signal registration + async-signal-safe write
//!   primitives + signal-name table. The runtime diagnostics module uses these
//!   primitives to write the fatal-signal report.

//! External consumers import only the stable PAL contracts (`fs`, `time`, `dynlib`);
//! internal OS abstractions stay crate-private:
//! ```
//! use z42::pal::{fs::{LocalFs, MemoryFs, Vfs}, time::monotonic_us};
//! let _: &dyn Vfs = &LocalFs;
//! let _ = MemoryFs::new();
//! let _ = monotonic_us();
//! ```
//! ```compile_fail
//! use z42::pal::system::OS_CAPS;
//! ```
//! ```compile_fail
//! use z42::pal::mem::page_size;
//! ```
//! ```compile_fail
//! use z42::pal::thread::current_thread_token;
//! ```
//! ```compile_fail
//! use z42::pal::console::HostSinks;
//! ```
//! ```compile_fail
//! use z42::pal::signal;
//! ```

pub(crate) mod system;
pub mod fs;
pub(crate) mod mem;
pub(crate) mod thread;
pub mod time;
pub(crate) mod net;
pub(crate) mod io;
pub(crate) mod signal;
pub(crate) mod process;
pub(crate) mod random;
pub mod dynlib;
pub(crate) mod console;

mod sys;
