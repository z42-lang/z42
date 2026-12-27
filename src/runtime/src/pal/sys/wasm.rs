//! Wasm backend for the PAL concern interfaces.
pub(crate) mod fs {
    use std::io::Result;

    pub(crate) const HAS_FS: bool = false;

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
    use crate::pal::system::OsCaps;
    const HAS_PROCESS_ENV: bool = false;
    pub(crate) fn pid() -> u32 {
        if HAS_PROCESS_ENV {
            std::process::id()
        } else {
            0
        }
    }
    pub(crate) fn current_exe() -> Option<std::path::PathBuf> {
        if HAS_PROCESS_ENV {
            std::env::current_exe().ok()
        } else {
            None
        }
    }
    pub(crate) fn current_dir() -> std::io::Result<std::path::PathBuf> {
        if HAS_PROCESS_ENV {
            std::env::current_dir()
        } else {
            Ok(std::path::PathBuf::from("/"))
        }
    }
    pub(crate) fn set_current_dir(path: &str) -> std::io::Result<()> {
        if HAS_PROCESS_ENV {
            std::env::set_current_dir(path)
        } else {
            Ok(())
        }
    }
    pub(crate) fn temp_dir() -> std::path::PathBuf {
        if HAS_PROCESS_ENV {
            std::env::temp_dir()
        } else {
            std::path::PathBuf::from("/tmp")
        }
    }
    pub(crate) fn set_env(name: &str, value: Option<&str>) {
        if !HAS_PROCESS_ENV {
            return;
        }
        // SAFETY: environment writes race only with other threads' reads; z42 promises no
        // more than .NET's `SetEnvironmentVariable` here.
        unsafe {
            match value {
                None => std::env::remove_var(name),
                Some(v) => std::env::set_var(name, v),
            }
        }
    }
    pub(crate) fn hostname() -> Option<String> {
        // WASM sandbox has no network identity. Graceful degrade.
        None
    }
    pub(crate) fn os_version() -> String {
        String::from("wasm")
    }
    pub(crate) fn os_name() -> &'static str {
        "wasm"
    }
    const WASM: bool = true;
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
pub(crate) mod random {
    pub(crate) fn fill(buf: &mut [u8]) -> std::io::Result<()> {
        let fill = crate::pal::random::HOST_RANDOM.get().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::Unsupported, "no Web Crypto provider")
        })?;
        // SAFETY: the callback writes synchronously within the exclusive slice.
        if unsafe { fill(buf.as_mut_ptr(), buf.len()) } != 0 {
            return Err(std::io::Error::other("Web Crypto getRandomValues failed"));
        }
        Ok(())
    }
}
pub(crate) mod thread {
    pub(crate) const CAN_SPAWN: bool = false;
    pub(crate) use super::super::common::thread::current_token;
    pub(crate) fn current_thread_stack() -> Option<(usize, usize)> {
        None
    }
}
pub(crate) mod time {
    pub(crate) const HAS_CLOCK: bool = false;
    pub(crate) fn monotonic_us() -> u64 {
        if HAS_CLOCK {
            since_epoch().as_micros() as u64
        } else {
            next_tick()
        }
    }
    pub(crate) fn monotonic_ns() -> u64 {
        if HAS_CLOCK {
            since_epoch().as_nanos() as u64
        } else {
            next_tick() * 1_000
        }
    }
    pub(crate) fn wall_unix_ms() -> i64 {
        wall_since_unix_epoch().as_millis() as i64
    }
    pub(crate) fn wall_unix_ns() -> u64 {
        wall_since_unix_epoch().as_nanos() as u64
    }
    pub(crate) fn since_epoch() -> std::time::Duration {
        use std::sync::OnceLock;
        use std::time::Instant;
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        EPOCH.get_or_init(Instant::now).elapsed()
    }
    pub(crate) fn wall_since_unix_epoch() -> std::time::Duration {
        if !HAS_CLOCK {
            return std::time::Duration::ZERO;
        }
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
    }
    pub(crate) fn next_tick() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static TICK: AtomicU64 = AtomicU64::new(0);
        TICK.fetch_add(1, Ordering::Relaxed)
    }
}
pub(crate) use super::common::process;
pub(crate) mod net {
    use std::io;
    use std::net::TcpListener;

    #[cfg(feature = "net")]
    pub(crate) use super::super::common::net::set_tcp_keepalive;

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
