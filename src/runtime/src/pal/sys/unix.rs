//! Unix backend for the PAL concern interfaces.
#[path = "unix_io.rs"]
pub(crate) mod io;
pub(crate) mod fs {
    use std::io::Result;

    pub(crate) const HAS_FS: bool = true;

    pub(crate) const PATH_LIST_SEP: char = ':';

    pub(crate) fn is_name_too_long(e: &std::io::Error) -> bool {
        e.raw_os_error() == Some(libc::ENAMETOOLONG)
    }

    pub(crate) fn sync_before_rename(file: &std::fs::File) -> Result<()> {
        #[cfg(target_vendor = "apple")]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: plain fcntl on a file descriptor `file` owns for the call.
            if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) } == 0 {
                return Ok(());
            }
            file.sync_data()
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            file.sync_data()
        }
        #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
        {
            file.sync_all()
        }
    }

    pub(crate) fn make_executable(path: &str) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)?.permissions();
        let mode = perms.mode() | 0o111;
        perms.set_mode(mode);
        std::fs::set_permissions(path, perms)
    }

    pub(crate) fn symlink(src: &str, dst: &str) -> Result<()> {
        std::os::unix::fs::symlink(src, dst)
    }
}
pub(crate) mod mem {
    pub(crate) const CAN_DECOMMIT: bool = cfg!(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android"
    ));
    pub(crate) fn page_size() -> usize {
        // SAFETY: `sysconf` has no preconditions.
        unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as usize
    }
    pub(crate) unsafe fn decommit(addr: usize, len: usize) {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        libc::madvise(addr as *mut libc::c_void, len, libc::MADV_FREE_REUSABLE);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if libc::madvise(addr as *mut libc::c_void, len, libc::MADV_FREE) != 0 {
            libc::madvise(addr as *mut libc::c_void, len, libc::MADV_DONTNEED);
        }
        let _ = (addr, len);
    }
    pub(crate) unsafe fn recommit(addr: usize, len: usize) {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        libc::madvise(addr as *mut libc::c_void, len, libc::MADV_FREE_REUSE);
        let _ = (addr, len);
    }
}
pub(crate) mod system {
    pub(crate) use super::super::common::system::{
        current_dir, current_exe, pid, set_current_dir, set_env, temp_dir,
    };
    use crate::pal::system::OsCaps;
    pub(crate) fn hostname() -> Option<String> {
        use std::ffi::CStr;
        let mut buf = vec![0u8; 256];
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
        if rc != 0 {
            return None;
        }
        // gethostname produces a NUL-terminated C string; find the first NUL.
        let cstr = unsafe { CStr::from_ptr(buf.as_ptr() as *const libc::c_char) };
        Some(cstr.to_string_lossy().into_owned())
    }
    pub(crate) fn os_version() -> String {
        let mut utsname: libc::utsname = unsafe { std::mem::zeroed() };
        if unsafe { libc::uname(&mut utsname) } != 0 {
            return String::new();
        }
        fn cstr(arr: &[libc::c_char]) -> String {
            let p = arr.as_ptr();
            let cstr = unsafe { std::ffi::CStr::from_ptr(p) };
            cstr.to_string_lossy().into_owned()
        }
        format!(
            "{} {} {}",
            cstr(&utsname.sysname),
            cstr(&utsname.release),
            cstr(&utsname.version),
        )
    }
    pub(crate) fn os_name() -> &'static str {
        std::env::consts::OS
    }
    const WASM: bool = false;
    const MOBILE: bool = cfg!(any(target_os = "ios", target_os = "android"));
    pub(crate) const OS_CAPS: OsCaps = OsCaps {
        native_extensions: !cfg!(target_os = "ios"),
        threads: crate::pal::thread::CAN_SPAWN,
        fs: !WASM,
        clock: crate::pal::time::HAS_CLOCK,
        entropy: !WASM,
        process: !WASM && !MOBILE,
        tty: !WASM && !MOBILE,
        env: !WASM && !MOBILE,
        socket_listen: !WASM && !MOBILE,
        hardlink: !WASM && !cfg!(target_os = "android"),
    };
}
pub(crate) use super::common::random;
pub(crate) use super::common::time;
pub(crate) mod net {
    use std::io;
    use std::net::TcpListener;

    #[cfg(feature = "net")]
    pub(crate) use super::super::common::net::set_tcp_keepalive;

    pub(crate) fn wait_readable(listener: &TcpListener, timeout_ms: i32) -> io::Result<bool> {
        use std::os::fd::AsRawFd;
        let mut pfd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd; the fd is kept alive by the `listener` borrow.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        match rc {
            n if n > 0 => Ok(true),
            0 => Ok(false),
            _ => {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    Ok(false)
                } else {
                    Err(e)
                }
            }
        }
    }
}
pub(crate) mod process {
    use std::process::{Child, Command, ExitStatus};

    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    pub(crate) fn cpu_time() -> std::io::Result<std::time::Duration> {
        let mut ts = std::mem::MaybeUninit::<libc::timespec>::uninit();
        // SAFETY: clock_gettime writes the entire timespec on success only.
        if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, ts.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the call above succeeded; POSIX normalizes tv_nsec to [0, 1e9).
        let ts = unsafe { ts.assume_init() };
        Ok(std::time::Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
    }

    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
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
            self.terminate(child, true);
        }
        pub(crate) fn terminate(&self, child: &mut Child, force: bool) {
            let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
            let pid = child.id() as i32;
            // Only an independently spawned group may receive a negative-pid signal.
            // SAFETY: the spawn contract makes child.id() the owned process-group id.
            if self.own_group {
                let rc = unsafe { libc::kill(-pid, sig) };
                if rc != 0 && !force {
                    unsafe {
                        libc::kill(pid, sig);
                    }
                }
            } else if !force {
                unsafe {
                    libc::kill(pid, sig);
                }
            }
            if force {
                let _ = child.kill();
            }
        }
    }

    pub(crate) fn contains_path_separator(s: &str) -> bool {
        s.contains('/')
    }

    pub(crate) fn candidates_in_dir(dir: &std::path::Path, name: &str) -> Vec<std::path::PathBuf> {
        vec![dir.join(name)]
    }

    pub(crate) fn check_candidate(path: &std::path::Path) -> Option<String> {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        if meta.permissions().mode() & 0o111 == 0 {
            return None;
        }
        Some(path.to_string_lossy().into_owned())
    }
}
pub(crate) mod signal {
    pub(crate) fn register_fatal_handlers(handler: extern "C" fn(i32)) -> bool {
        unix::register_fatal_handlers(handler);
        true
    }
    pub(crate) fn install_interrupt_handler(on_signal: fn(i32)) -> bool {
        unix_interrupt::install(on_signal)
    }
    mod unix_interrupt {
        use std::sync::OnceLock;
        use std::sync::atomic::{AtomicI32, Ordering};

        static WRITE_FD: AtomicI32 = AtomicI32::new(-1);
        static INSTALLED: OnceLock<bool> = OnceLock::new();

        fn set_cloexec_nonblock(fd: i32, nonblock: bool) {
            // SAFETY: valid open pipe fd owned during setup.
            unsafe {
                let fd_flags = libc::fcntl(fd, libc::F_GETFD);
                if fd_flags >= 0 {
                    let _ = libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC);
                }
                if nonblock {
                    let fl_flags = libc::fcntl(fd, libc::F_GETFL);
                    if fl_flags >= 0 {
                        let _ = libc::fcntl(fd, libc::F_SETFL, fl_flags | libc::O_NONBLOCK);
                    }
                }
            }
        }

        pub(super) fn install(on_signal: fn(i32)) -> bool {
            *INSTALLED.get_or_init(|| {
                let mut fds = [-1i32; 2];
                // SAFETY: `fds` points to a 2-element stack array of `c_int`.
                if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                    return false;
                }
                let (read_fd, write_fd) = (fds[0], fds[1]);
                set_cloexec_nonblock(read_fd, false);
                set_cloexec_nonblock(write_fd, true);
                WRITE_FD.store(write_fd, Ordering::Release);

                for &sig in &[libc::SIGINT, libc::SIGTERM] {
                    // SAFETY: closure touches only an atomic load and async-signal-safe `libc::write`.
                    let res = unsafe {
                        signal_hook_registry::register(sig, move || {
                            let fd = WRITE_FD.load(Ordering::Relaxed);
                            if fd >= 0 {
                                let b = sig as u8;
                                let _ = libc::write(fd, &b as *const u8 as *const libc::c_void, 1);
                            }
                        })
                    };
                    if res.is_err() {
                        return false;
                    }
                }

                let spawned = std::thread::Builder::new()
                    .name("z42-signal-watch".into())
                    .spawn(move || {
                        let mut buf = [0u8; 16];
                        loop {
                            // SAFETY: blocking read on dedicated private pipe descriptor `read_fd`.
                            let n = unsafe {
                                libc::read(read_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len())
                            };
                            if n > 0 {
                                for &b in &buf[..n as usize] {
                                    on_signal(b as i32);
                                }
                            } else if n == 0 {
                                break;
                            } else {
                                let err = std::io::Error::last_os_error();
                                if err.kind() != std::io::ErrorKind::Interrupted {
                                    break;
                                }
                            }
                        }
                    });
                spawned.is_ok()
            })
        }
    }
    mod unix {
        pub(super) fn register_fatal_handlers(handler: extern "C" fn(i32)) {
            for &sig in &[
                libc::SIGSEGV,
                libc::SIGABRT,
                libc::SIGFPE,
                libc::SIGILL,
                libc::SIGBUS,
            ] {
                // SAFETY: `handler` only invokes async-signal-safe primitives
                // (`sigsafe::write_*` → `libc::write`, atomic loads, `libc::raise`).
                unsafe {
                    if let Err(e) =
                        signal_hook_registry::register_signal_unchecked(sig, move || handler(sig))
                    {
                        crate::tracing::warn!(
                            "failed to register signal handler for {}: {e}",
                            std::str::from_utf8(super::signal_name(sig)).unwrap_or("?")
                        );
                        continue;
                    }
                    run_on_alternate_stack(sig);
                }
            }
        }

        /// Add `SA_ONSTACK` to `sig`'s installed action. `signal-hook-registry` installs
        /// without it, so a SIGSEGV from running into a thread's guard page (native
        /// stack overflow) ran the handler on the exhausted stack and the process died
        /// silently. With it the handler runs on the thread's alternate signal stack,
        /// which the Rust runtime sets up for the main thread and for every
        /// `std::thread`.
        unsafe fn run_on_alternate_stack(sig: i32) {
            unsafe {
                let mut act: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(sig, std::ptr::null(), &mut act) != 0 {
                    return;
                }
                if act.sa_flags & libc::SA_ONSTACK == 0 {
                    act.sa_flags |= libc::SA_ONSTACK;
                    libc::sigaction(sig, &act, std::ptr::null_mut());
                }
            }
        }
    }

    pub(crate) fn leak_fd(file: std::fs::File) -> Option<i32> {
        #[cfg(unix)]
        {
            use std::os::fd::IntoRawFd;
            Some(file.into_raw_fd())
        }
        #[cfg(not(unix))]
        {
            drop(file);
            None
        }
    }
    pub(crate) fn reset_default_and_reraise(sig: i32) {
        #[cfg(unix)]
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
        }
        let _ = sig;
    }
    pub(crate) fn signal_name(sig: i32) -> &'static [u8] {
        #[cfg(unix)]
        match sig {
            libc::SIGSEGV => return b"SIGSEGV",
            libc::SIGABRT => return b"SIGABRT",
            libc::SIGFPE => return b"SIGFPE",
            libc::SIGILL => return b"SIGILL",
            libc::SIGBUS => return b"SIGBUS",
            _ => {}
        }
        let _ = sig;
        b"UNKNOWN"
    }
    pub(crate) fn write_str(fd: i32, bytes: &[u8]) {
        #[cfg(not(unix))]
        let _ = (fd, bytes);
        #[cfg(unix)]
        let mut remaining = bytes;
        #[cfg(unix)]
        while !remaining.is_empty() {
            let n = unsafe { libc::write(fd, remaining.as_ptr() as *const _, remaining.len()) };
            if n <= 0 {
                break;
            }
            remaining = &remaining[n as usize..];
        }
    }
}
pub(crate) mod thread {
    pub(crate) const CAN_SPAWN: bool = true;
    pub(crate) fn current_token() -> usize {
        // SAFETY: `pthread_self` has no preconditions.
        unsafe { libc::pthread_self() as usize }
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(crate) fn current_thread_stack() -> Option<(usize, usize)> {
        // SAFETY: plain queries on the calling thread's own handle.
        unsafe {
            let me = libc::pthread_self();
            let high = libc::pthread_get_stackaddr_np(me) as usize;
            let size = libc::pthread_get_stacksize_np(me);
            (high > size && size > 0).then(|| (high - size, high))
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(crate) fn current_thread_stack() -> Option<(usize, usize)> {
        // SAFETY: `attr` is initialised by `pthread_getattr_np` before it is read
        // and destroyed exactly once.
        unsafe {
            let mut attr: libc::pthread_attr_t = std::mem::zeroed();
            if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
                return None;
            }
            let mut addr: *mut libc::c_void = std::ptr::null_mut();
            let mut size: libc::size_t = 0;
            let rc = libc::pthread_attr_getstack(&attr, &mut addr, &mut size);
            libc::pthread_attr_destroy(&mut attr);
            (rc == 0 && size > 0).then(|| (addr as usize, addr as usize + size))
        }
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android"
    )))]
    pub(crate) fn current_thread_stack() -> Option<(usize, usize)> {
        None
    }
}
