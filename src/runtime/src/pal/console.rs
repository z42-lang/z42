//! Console presence and interactive terminals are separate host capabilities.
//! This file also holds where console bytes go when a host redirects them: the sink
//! types both the host (which installs them) and the core library (which writes to
//! them) name, so neither has to depend on the other for them.

use std::os::raw::{c_char, c_void};
use std::sync::{Arc, RwLock};

/// Reserve stdin/stdout for the adapter and leave the debuggee with EOF input.
/// Unmanaged writes go to the diagnostic stream, outside the protocol.
#[cfg(feature = "desktop-debugger")]
pub(crate) fn reserve_debug_stdio() -> std::io::Result<(std::fs::File, std::fs::File)> {
    crate::pal::sys::reserve_debug_stdio()
}

/// A host callback receiving `Console` output bytes. `user_data` is opaque to the runtime —
/// the host alone owns its lifetime; the runtime only passes it back to the callback.
#[derive(Clone, Copy)]
pub(crate) struct HostSink {
    pub(crate) callback: unsafe extern "C" fn(bytes: *const c_char, length: usize, user_data: *mut c_void),
    pub(crate) user_data: *mut c_void,
}
unsafe impl Send for HostSink {}
unsafe impl Sync for HostSink {}

/// One redirected output stream: a C callback or a Rust closure.
#[derive(Clone)]
pub(crate) enum OutputSink {
    C(HostSink),
    Rust(Arc<dyn Fn(&[u8]) + Send + Sync + 'static>),
}

impl OutputSink {
    pub(crate) fn c(sink: HostSink) -> Self {
        Self::C(sink)
    }

    pub(crate) fn rust(sink: impl Fn(&[u8]) + Send + Sync + 'static) -> Self {
        Self::Rust(Arc::new(sink))
    }

    pub(crate) fn write(&self, bytes: &[u8]) {
        match self {
            Self::C(sink) => unsafe {
                (sink.callback)(bytes.as_ptr().cast(), bytes.len(), sink.user_data);
            },
            Self::Rust(sink) => sink(bytes),
        }
    }
}

/// Where a VM's `Console` output goes when the embedding host redirects it. The host
/// session owns one and every VM it loads holds a clone, so the thread that invoked the
/// VM and every thread the VM spawned write the same sinks, and a replaced slot takes
/// effect for all of them. A VM without sinks writes the process streams.
#[derive(Clone, Default)]
pub(crate) struct HostSinks(Arc<RwLock<[Option<OutputSink>; 2]>>);

impl HostSinks {
    /// `[stdout, stderr]`; the stderr slot is index 1.
    pub(crate) fn new(stdout: Option<OutputSink>, stderr: Option<OutputSink>) -> Self {
        Self(Arc::new(RwLock::new([stdout, stderr])))
    }

    /// The sink for one stream, cloned out so host code runs without the lock held.
    pub(crate) fn get(&self, stderr: bool) -> Option<OutputSink> {
        self.0.read().unwrap_or_else(|e| e.into_inner())[usize::from(stderr)].clone()
    }

    /// Replace one stream's sink and return the previous one.
    pub(crate) fn replace(&self, stderr: bool, sink: Option<OutputSink>) -> Option<OutputSink> {
        std::mem::replace(&mut self.0.write().unwrap_or_else(|e| e.into_inner())[usize::from(stderr)], sink)
    }

    /// Empty both slots and return what they held.
    pub(crate) fn clear(&self) -> (Option<OutputSink>, Option<OutputSink>) {
        let mut slots = self.0.write().unwrap_or_else(|e| e.into_inner());
        (slots[0].take(), slots[1].take())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Capabilities {
    pub(crate) input: bool,
    pub(crate) terminal: bool,
}

const fn classify(platform: bool, valid_input: bool, terminal: bool) -> Capabilities {
    let input = platform && valid_input;
    Capabilities {
        input,
        terminal: input && terminal,
    }
}

/// Inspect handles without reading input or opening terminal/history resources.
/// Mobile/browser/fallback hosts provide their own UI and scripting input loop.
pub(crate) fn capabilities() -> Capabilities {
    use std::io::IsTerminal;
    let platform = super::system::OS_CAPS.tty;
    if !platform {
        return classify(false, false, false);
    }
    let valid_input = standard_input_valid();
    let terminal = valid_input
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && std::io::stderr().is_terminal();
    classify(platform, valid_input, terminal)
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
fn standard_input_valid() -> bool {
    // F_GETFL inspects access mode without consuming a pipe or blocking for input.
    let flags = unsafe { libc::fcntl(libc::STDIN_FILENO, libc::F_GETFL) };
    flags != -1 && flags & libc::O_ACCMODE != libc::O_WRONLY
}

#[cfg(windows)]
fn standard_input_valid() -> bool {
    use core::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(kind: u32) -> *mut c_void;
    }
    let handle = unsafe { GetStdHandle((-10_i32) as u32) };
    !handle.is_null() && handle as isize != -1
}

#[cfg(not(any(all(unix, not(target_arch = "wasm32")), windows)))]
fn standard_input_valid() -> bool {
    false
}

#[cfg(all(test, z42_test_facade))]
#[path = "console_tests.rs"]
mod tests;
