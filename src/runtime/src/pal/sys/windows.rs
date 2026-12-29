//! Windows backend for the PAL concern interfaces.
#[path = "windows_io.rs"]
pub(crate) mod io;
pub(crate) mod fs {
    use std::io::Result;

    pub(crate) const HAS_FS: bool = true;

    pub(crate) const PATH_LIST_SEP: char = ';';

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
        native_extensions: true,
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
pub(crate) mod net {
    use std::io;
    use std::net::TcpListener;

    #[repr(C)]
    struct WsaPollFd {
        fd: usize,
        events: i16,
        revents: i16,
    }
    extern "system" {
        fn WSAPoll(fdarray: *mut WsaPollFd, fds: u32, timeout: i32) -> i32;
    }

    #[cfg(feature = "net")]
    pub(crate) use super::super::common::net::set_tcp_keepalive;

    pub(crate) fn wait_readable(listener: &TcpListener, timeout_ms: i32) -> io::Result<bool> {
        use std::os::windows::io::AsRawSocket;
        const POLLRDNORM: i16 = 0x0100;
        let mut pfd = WsaPollFd {
            fd: listener.as_raw_socket() as usize,
            events: POLLRDNORM,
            revents: 0,
        };
        // SAFETY: one valid WSAPOLLFD; the socket is kept alive by the `listener` borrow.
        let rc = unsafe { WSAPoll(&mut pfd, 1, timeout_ms) };
        match rc {
            n if n > 0 => Ok(true),
            0 => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }
}
pub(crate) mod process {
    use std::process::{Child, Command, ExitStatus};

    pub(crate) fn cpu_time() -> std::io::Result<std::time::Duration> {
        use std::ffi::c_void;
        #[repr(C)]
        #[derive(Default)]
        struct FileTime { low: u32, high: u32 }
        impl FileTime {
            fn duration(&self) -> std::time::Duration {
                let ticks = (u64::from(self.high) << 32) | u64::from(self.low);
                std::time::Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100)
            }
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut c_void;
            fn GetProcessTimes(process: *mut c_void, creation: *mut FileTime, exit: *mut FileTime,
                               kernel: *mut FileTime, user: *mut FileTime) -> i32;
        }
        let [mut creation, mut exit, mut kernel, mut user]: [FileTime; 4] = Default::default();
        // SAFETY: the current-process pseudo-handle is always valid and needs no close.
        // Each output points to a distinct, writable FILETIME.
        if unsafe { GetProcessTimes(GetCurrentProcess(), &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(kernel.duration() + user.duration())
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
        job: Option<win_job::Job>,
    }
    impl ProcessTree {
        pub(crate) fn attach(child: &Child, own_group: bool) -> Self {
            Self {
                own_group,
                job: if own_group {
                    win_job::Job::for_child(child)
                } else {
                    None
                },
            }
        }
        pub(crate) fn kill(&self, child: &mut Child) {
            if let Some(job) = &self.job {
                job.terminate();
            }
            let _ = self.own_group;
            let _ = child.kill();
        }
        pub(crate) fn terminate(&self, child: &mut Child, force: bool) {
            let _ = force;
            self.kill(child);
        }
    }

    mod win_job {
        use std::os::windows::io::AsRawHandle;

        type Handle = *mut core::ffi::c_void;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateJobObjectW(attributes: *mut core::ffi::c_void, name: *const u16) -> Handle;
            fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
            fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
            fn CloseHandle(handle: Handle) -> i32;
        }

        /// An unnamed job object owning one child's process tree; closed on drop.
        pub(super) struct Job(Handle);

        // SAFETY: Win32 Job Object `HANDLE`s are kernel object handles safe to transfer across
        // threads and invoke `TerminateJobObject` / `CloseHandle` concurrently or from another thread.
        unsafe impl Send for Job {}
        unsafe impl Sync for Job {}

        impl Job {
            /// A fresh job with `child` assigned to it, or `None` if either call fails (the
            /// timeout then falls back to killing the direct child only).
            pub(super) fn for_child(child: &std::process::Child) -> Option<Job> {
                // SAFETY: no security attributes, no name — creates a private job object.
                let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
                if handle.is_null() {
                    return None;
                }
                let job = Job(handle);
                // SAFETY: both handles are valid for the duration of the call; `child` owns its.
                let ok = unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as Handle) };
                (ok != 0).then_some(job)
            }

            pub(super) fn terminate(&self) {
                // SAFETY: `self.0` is a live job handle owned by this value.
                unsafe { TerminateJobObject(self.0, 1) };
            }
        }

        impl Drop for Job {
            fn drop(&mut self) {
                // SAFETY: closed exactly once; processes in the job keep running (no
                // KILL_ON_JOB_CLOSE limit) — only a timeout terminates them.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub(crate) fn contains_path_separator(s: &str) -> bool {
        s.contains('/') || s.contains('\\')
    }

    pub(crate) fn candidates_in_dir(dir: &std::path::Path, name: &str) -> Vec<std::path::PathBuf> {
        // If the queried name already has an extension, accept as-is. Otherwise
        // try each PATHEXT entry (default to common set when env unset).
        let has_ext = std::path::Path::new(name).extension().is_some();
        if has_ext {
            return vec![dir.join(name)];
        }
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        pathext
            .split(';')
            .filter(|ext| !ext.is_empty())
            .map(|ext| dir.join(format!("{}{}", name, ext)))
            .collect()
    }

    pub(crate) fn check_candidate(path: &std::path::Path) -> Option<String> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        Some(path.to_string_lossy().into_owned())
    }
}
pub(crate) mod thread {
    pub(crate) const CAN_SPAWN: bool = true;
    pub(crate) use super::super::common::thread::current_token;
    pub(crate) fn current_thread_stack() -> Option<(usize, usize)> {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
        }
        let (mut low, mut high) = (0usize, 0usize);
        // SAFETY: writes two out-params for the calling thread (Windows 8+).
        unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
        (high > low).then_some((low, high))
    }
}
pub(crate) use super::common::signal;
