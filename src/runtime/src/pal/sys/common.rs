//! Shared native implementations and unsupported-platform sentinels.
#[cfg(not(unix))]
pub(crate) mod mem {
    pub(crate) const CAN_DECOMMIT: bool = false;
    pub(crate) fn page_size() -> usize {
        4096
    }
    pub(crate) unsafe fn decommit(_: usize, _: usize) {}
    pub(crate) unsafe fn recommit(_: usize, _: usize) {}
}
#[cfg(feature = "net")]
pub(crate) mod net {
    use std::io;

    #[cfg(feature = "net")]
    pub(crate) fn set_tcp_keepalive(
        stream: &std::net::TcpStream,
        idle: std::time::Duration,
        interval: std::time::Duration,
        retries: u32,
    ) -> io::Result<()> {
        let ka = socket2::TcpKeepalive::new().with_time(idle);
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            target_os = "tvos",
            target_os = "watchos",
            target_os = "freebsd",
            target_os = "dragonfly",
            target_os = "netbsd",
            target_os = "illumos",
            target_os = "solaris",
            target_os = "aix",
            target_os = "windows",
        ))]
        let ka = ka.with_interval(interval);
        #[cfg(any(
            target_os = "android",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "fuchsia",
            target_os = "illumos",
            target_os = "ios",
            target_os = "visionos",
            target_os = "linux",
            target_os = "macos",
            target_os = "netbsd",
            target_os = "tvos",
            target_os = "watchos",
            target_os = "cygwin",
        ))]
        let ka = ka.with_retries(retries);
        let _ = (interval, retries);
        socket2::SockRef::from(stream).set_tcp_keepalive(&ka)
    }
}
#[cfg(not(any(unix, windows)))]
pub(crate) mod process {
    use std::process::{Child, Command, ExitStatus};

    pub(crate) fn cpu_time() -> std::io::Result<std::time::Duration> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    pub(crate) fn exit_code(status: ExitStatus) -> i64 {
        match status.code() {
            Some(c) => c as i64,
            None => {
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    status.signal().map(|s| 128 + (s as i64)).unwrap_or(-1)
                }
                #[cfg(not(unix))]
                {
                    -1
                }
            }
        }
    }

    pub(crate) fn own_process_group(cmd: &mut Command) {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        #[cfg(not(unix))]
        let _ = cmd;
    }

    pub(crate) struct ProcessTree {
        own_group: bool,
    }
    impl ProcessTree {
        pub(crate) fn attach(child: &Child, own_group: bool) -> Self {
            let _ = child;
            Self { own_group }
        }
        pub(crate) fn kill(&self, child: &mut Child) {
            let _ = self.own_group;
            let _ = child.kill();
        }
        pub(crate) fn terminate(&self, child: &mut Child, force: bool) {
            let _ = force;
            self.kill(child);
        }
    }

    pub(crate) fn contains_path_separator(s: &str) -> bool {
        s.contains('/')
    }

    pub(crate) fn candidates_in_dir(dir: &std::path::Path, name: &str) -> Vec<std::path::PathBuf> {
        vec![dir.join(name)]
    }

    pub(crate) fn check_candidate(path: &std::path::Path) -> Option<String> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        Some(path.to_string_lossy().into_owned())
    }
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod random {
    pub(crate) fn fill(buf: &mut [u8]) -> std::io::Result<()> {
        getrandom::fill(buf).map_err(|e| std::io::Error::other(e.to_string()))
    }
}
#[cfg(not(unix))]
pub(crate) mod signal {
    pub(crate) fn register_fatal_handlers(_: extern "C" fn(i32)) -> bool {
        false
    }
    pub(crate) fn install_interrupt_handler(on_signal: fn(i32)) -> bool {
        #[cfg(windows)]
        {
            return win_ctrl::install(on_signal);
        }
        #[cfg(not(windows))]
        {
            let _ = on_signal;
            false
        }
    }
    #[cfg(windows)]
    mod win_ctrl {
        use std::sync::OnceLock;
        use std::sync::atomic::{AtomicPtr, Ordering};

        static CALLBACK: AtomicPtr<()> = AtomicPtr::new(std::ptr::null_mut());
        static INSTALLED: OnceLock<bool> = OnceLock::new();

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<unsafe extern "system" fn(u32) -> i32>,
                add: i32,
            ) -> i32;
        }

        unsafe extern "system" fn handler(ctrl_type: u32) -> i32 {
            let ptr = CALLBACK.load(Ordering::Acquire);
            if ptr.is_null() {
                return 0;
            }
            let sig = match ctrl_type {
                0 => 2,
                1 | 2 | 5 | 6 => 15,
                _ => return 0,
            };
            // SAFETY: `ptr` was stored from a `fn(i32)` function pointer in `install`.
            let cb: fn(i32) = unsafe { std::mem::transmute(ptr) };
            cb(sig);
            1
        }

        pub(super) fn install(on_signal: fn(i32)) -> bool {
            *INSTALLED.get_or_init(|| {
                CALLBACK.store(on_signal as *mut (), Ordering::Release);
                // SAFETY: `handler` is a valid `PHANDLER_ROUTINE` with `"system"` ABI.
                unsafe { SetConsoleCtrlHandler(Some(handler), 1) != 0 }
            })
        }
    }
    pub(crate) fn leak_fd(file: std::fs::File) -> Option<i32> {
        drop(file);
        None
    }
    pub(crate) fn reset_default_and_reraise(_: i32) {}
    pub(crate) fn signal_name(_: i32) -> &'static [u8] {
        b"UNKNOWN"
    }
    pub(crate) fn write_str(_: i32, _: &[u8]) {}
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod system {
    const HAS_PROCESS_ENV: bool = true;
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
}
#[cfg(not(unix))]
pub(crate) mod thread {
    pub(crate) fn current_token() -> usize {
        thread_local! { static TOKEN: u8 = const { 0 }; }
        TOKEN.with(|t| t as *const u8 as usize)
    }
}
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod time {
    pub(crate) const HAS_CLOCK: bool = true;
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

#[cfg(not(any(all(unix, not(target_arch = "wasm32")), windows)))]
pub(crate) mod io {
    use std::io;
    use std::net::{TcpListener, TcpStream, UdpSocket};
    use std::time::Duration;

    use crate::pal::io::{Interest, IoEvent, RawIoHandle};

    pub(crate) fn is_supported() -> bool {
        false
    }

    pub(crate) fn tcp_stream_handle(_: &TcpStream) -> RawIoHandle {
        RawIoHandle(0)
    }

    pub(crate) fn tcp_listener_handle(_: &TcpListener) -> RawIoHandle {
        RawIoHandle(0)
    }

    pub(crate) fn udp_socket_handle(_: &UdpSocket) -> RawIoHandle {
        RawIoHandle(0)
    }

    pub(crate) fn tcp_is_connected(stream: &TcpStream) -> io::Result<bool> {
        match stream.peer_addr() {
            Ok(_) => Ok(true),
            Err(ref e)
                if e.kind() == io::ErrorKind::NotConnected
                    || e.kind() == io::ErrorKind::WouldBlock =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) struct OsPoller;

    impl OsPoller {
        pub(crate) fn new() -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "non-blocking I/O poller is not supported on this platform",
            ))
        }

        pub(crate) fn arm(&self, _: RawIoHandle, _: u64, _: Interest, _: bool) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported"))
        }

        pub(crate) fn deregister(&self, _: RawIoHandle) -> io::Result<()> {
            Ok(())
        }

        pub(crate) fn wake(&self) -> io::Result<()> {
            Ok(())
        }

        pub(crate) fn poll(&self, _: &mut Vec<IoEvent>, _: Option<Duration>) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported"))
        }
    }
}
