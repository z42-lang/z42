//! Fallback backend for the PAL concern interfaces.
pub(crate) mod fs {
    use std::io::Result;

    pub(crate) const HAS_FS: bool = true;

    pub(crate) const PATH_LIST_SEP: char = ':';

    pub(crate) fn is_name_too_long(_: &std::io::Error) -> bool {
        true
    }

    pub(crate) fn sync_before_rename(file: &std::fs::File) -> Result<()> {
        file.sync_all()
    }

    pub(crate) fn make_executable(path: &str) -> Result<()> {
        let _ = path;
        Ok(())
    }

    pub(crate) fn symlink(src: &str, dst: &str) -> Result<()> {
        let _ = (src, dst);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "File.SymLink: not implemented on this platform",
        ))
    }
}
pub(crate) mod system {
    pub(crate) use super::super::common::system::{
        current_dir, current_exe, pid, set_current_dir, set_env, temp_dir,
    };
    use crate::pal::system::OsCaps;
    pub(crate) fn hostname() -> Option<String> {
        None
    }
    pub(crate) fn os_version() -> String {
        String::new()
    }
    pub(crate) fn os_name() -> &'static str {
        std::env::consts::OS
    }
    const WASM: bool = false;
    const MOBILE: bool = false;
    pub(crate) const OS_CAPS: OsCaps = OsCaps {
        native_extensions: false,
        threads: crate::pal::thread::CAN_SPAWN,
        fs: !WASM,
        clock: crate::pal::time::HAS_CLOCK,
        entropy: !WASM,
        process: !WASM && !MOBILE,
        tty: !WASM && !MOBILE,
        env: !WASM && !MOBILE,
        socket_listen: !WASM && !MOBILE,
        hardlink: !WASM && true,
    };
}
pub(crate) use super::common::mem;
pub(crate) use super::common::random;
pub(crate) use super::common::time;
pub(crate) mod thread {
    pub(crate) const CAN_SPAWN: bool = true;
    pub(crate) use super::super::common::thread::current_token;
    pub(crate) fn current_thread_stack() -> Option<(usize, usize)> {
        None
    }
}
pub(crate) use super::common::process;
pub(crate) mod net {
    use std::io;
    use std::net::TcpListener;

    #[cfg(feature = "net")]
    pub(crate) use super::super::common::net::set_tcp_keepalive;

    pub(crate) fn winsock_code(_: i32) -> Option<i32> {
        None
    }

    pub(crate) fn timed_out_raw() -> Option<i32> {
        None
    }

    pub(crate) fn wait_readable(listener: &TcpListener, timeout_ms: i32) -> io::Result<bool> {
        let _ = (listener, timeout_ms);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "socket readiness wait: not supported on this platform",
        ))
    }
}
pub(crate) use super::common::io;
pub(crate) use super::common::signal;
