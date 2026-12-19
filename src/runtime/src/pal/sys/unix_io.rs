use std::io;
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::time::Duration;

use crate::pal::io::{Interest, IoEvent, RawIoHandle};

#[inline]
pub(crate) fn tcp_stream_handle(stream: &TcpStream) -> RawIoHandle {
    RawIoHandle(stream.as_raw_fd() as usize)
}

#[inline]
pub(crate) fn tcp_listener_handle(listener: &TcpListener) -> RawIoHandle {
    RawIoHandle(listener.as_raw_fd() as usize)
}

#[inline]
pub(crate) fn udp_socket_handle(socket: &UdpSocket) -> RawIoHandle {
    RawIoHandle(socket.as_raw_fd() as usize)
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

#[cfg(any(target_os = "linux", target_os = "android"))]
mod imp {
    use super::*;
    use std::os::fd::RawFd;
    use std::sync::atomic::{AtomicBool, Ordering};

    const WAKE_TOKEN: u64 = 0;

    pub(crate) fn is_supported() -> bool {
        true
    }

    pub(crate) struct OsPoller {
        epfd: RawFd,
        wake_fd: RawFd,
        wake_pending: AtomicBool,
    }

    impl OsPoller {
        pub(crate) fn new() -> io::Result<Self> {
            // SAFETY: epoll_create1 with valid flags.
            let epfd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
            if epfd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: eventfd with valid nonblocking + cloexec flags.
            let wake_fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
            if wake_fd < 0 {
                let err = io::Error::last_os_error();
                // SAFETY: epfd is a valid open descriptor owned by this constructor.
                unsafe { libc::close(epfd) };
                return Err(err);
            }
            let mut ev = libc::epoll_event {
                events: libc::EPOLLIN as u32,
                u64: WAKE_TOKEN,
            };
            // SAFETY: epfd and wake_fd are valid descriptors; ev is initialized.
            let rc = unsafe { libc::epoll_ctl(epfd, libc::EPOLL_CTL_ADD, wake_fd, &mut ev) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                // SAFETY: both descriptors are owned locally and not yet exposed.
                unsafe {
                    libc::close(wake_fd);
                    libc::close(epfd);
                }
                return Err(err);
            }
            Ok(Self {
                epfd,
                wake_fd,
                wake_pending: AtomicBool::new(false),
            })
        }

        pub(crate) fn arm(
            &self,
            handle: RawIoHandle,
            token: u64,
            interest: Interest,
            already_added: bool,
        ) -> io::Result<()> {
            let fd = handle.0 as RawFd;
            let mut flags = libc::EPOLLONESHOT as u32;
            if interest.is_readable() {
                flags |= (libc::EPOLLIN | libc::EPOLLRDHUP) as u32;
            }
            if interest.is_writable() {
                flags |= libc::EPOLLOUT as u32;
            }
            let mut ev = libc::epoll_event {
                events: flags,
                u64: token,
            };
            let (primary_op, fallback_errno, fallback_op) = if already_added {
                (libc::EPOLL_CTL_MOD, libc::ENOENT, libc::EPOLL_CTL_ADD)
            } else {
                (libc::EPOLL_CTL_ADD, libc::EEXIST, libc::EPOLL_CTL_MOD)
            };
            // SAFETY: epfd is valid for &self; fd is kept alive by the caller's socket Arc.
            let rc = unsafe { libc::epoll_ctl(self.epfd, primary_op, fd, &mut ev) };
            if rc == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(fallback_errno) {
                // SAFETY: same preconditions as above.
                let fb_rc = unsafe { libc::epoll_ctl(self.epfd, fallback_op, fd, &mut ev) };
                if fb_rc == 0 {
                    return Ok(());
                }
                return Err(io::Error::last_os_error());
            }
            Err(err)
        }

        pub(crate) fn deregister(&self, handle: RawIoHandle) -> io::Result<()> {
            let fd = handle.0 as RawFd;
            // SAFETY: epfd is valid; kernel ignores the null event pointer for EPOLL_CTL_DEL.
            let rc =
                unsafe { libc::epoll_ctl(self.epfd, libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut()) };
            if rc == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if matches!(err.raw_os_error(), Some(libc::ENOENT) | Some(libc::EBADF)) {
                return Ok(());
            }
            Err(err)
        }

        pub(crate) fn wake(&self) -> io::Result<()> {
            if self.wake_pending.swap(true, Ordering::AcqRel) {
                return Ok(());
            }
            let val: u64 = 1;
            // SAFETY: wake_fd is a valid nonblocking eventfd; val is an initialized 8-byte buffer.
            let rc = unsafe {
                libc::write(
                    self.wake_fd,
                    (&val as *const u64).cast::<libc::c_void>(),
                    std::mem::size_of::<u64>(),
                )
            };
            if rc >= 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                return Ok(());
            }
            self.wake_pending.store(false, Ordering::Release);
            Err(err)
        }

        fn drain_wake(&self) {
            self.wake_pending.store(false, Ordering::Release);
            let mut buf: u64 = 0;
            loop {
                // SAFETY: wake_fd is nonblocking; buf is a valid 8-byte buffer.
                let rc = unsafe {
                    libc::read(
                        self.wake_fd,
                        (&mut buf as *mut u64).cast::<libc::c_void>(),
                        std::mem::size_of::<u64>(),
                    )
                };
                if rc <= 0 {
                    break;
                }
            }
        }

        pub(crate) fn poll(&self, events: &mut Vec<IoEvent>, timeout: Option<Duration>) -> io::Result<usize> {
            let timeout_ms = match timeout {
                None => -1,
                Some(d) => d.as_millis().min(i32::MAX as u128) as i32,
            };
            let mut raw = [libc::epoll_event { events: 0, u64: 0 }; 128];
            // SAFETY: epfd is valid and raw has space for 128 epoll_event structs.
            let n = unsafe { libc::epoll_wait(self.epfd, raw.as_mut_ptr(), raw.len() as i32, timeout_ms) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    return Ok(0);
                }
                return Err(err);
            }
            let mut delivered = 0usize;
            for ev in &raw[..n as usize] {
                if ev.u64 == WAKE_TOKEN {
                    self.drain_wake();
                    continue;
                }
                let e = ev.events;
                let error = (e & ((libc::EPOLLERR | libc::EPOLLHUP) as u32)) != 0;
                let read_eof = error || (e & (libc::EPOLLRDHUP as u32)) != 0;
                let readable = read_eof || (e & (libc::EPOLLIN as u32)) != 0;
                let writable = error || (e & (libc::EPOLLOUT as u32)) != 0;
                events.push(IoEvent {
                    token: ev.u64,
                    readable,
                    writable,
                    read_eof,
                    error,
                });
                delivered += 1;
            }
            Ok(delivered)
        }
    }

    impl Drop for OsPoller {
        fn drop(&mut self) {
            // SAFETY: both descriptors are exclusively owned by this OsPoller.
            unsafe {
                libc::close(self.wake_fd);
                libc::close(self.epfd);
            }
        }
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
))]
mod imp {
    use super::*;
    use std::os::fd::RawFd;
    use std::sync::atomic::{AtomicBool, Ordering};

    const WAKE_IDENT: usize = 0;

    pub(crate) fn is_supported() -> bool {
        true
    }

    pub(crate) struct OsPoller {
        kq: RawFd,
        wake_pending: AtomicBool,
    }

    fn empty_kevent() -> libc::kevent {
        // SAFETY: kevent is a plain C struct where zero-init is valid.
        unsafe { std::mem::zeroed() }
    }

    impl OsPoller {
        pub(crate) fn new() -> io::Result<Self> {
            // SAFETY: kqueue takes no arguments.
            let kq = unsafe { libc::kqueue() };
            if kq < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: kq is a valid descriptor.
            unsafe { libc::fcntl(kq, libc::F_SETFD, libc::FD_CLOEXEC) };

            let mut wake_ev = empty_kevent();
            wake_ev.ident = WAKE_IDENT;
            wake_ev.filter = libc::EVFILT_USER;
            wake_ev.flags = libc::EV_ADD | libc::EV_CLEAR;
            // SAFETY: kq is valid and wake_ev is initialized.
            let rc = unsafe {
                libc::kevent(kq, &wake_ev, 1, std::ptr::null_mut(), 0, std::ptr::null())
            };
            if rc < 0 {
                let err = io::Error::last_os_error();
                // SAFETY: kq is owned locally.
                unsafe { libc::close(kq) };
                return Err(err);
            }
            Ok(Self {
                kq,
                wake_pending: AtomicBool::new(false),
            })
        }

        pub(crate) fn arm(
            &self,
            handle: RawIoHandle,
            token: u64,
            interest: Interest,
            _already_added: bool,
        ) -> io::Result<()> {
            let mut changes = [empty_kevent(); 2];
            let mut count = 0usize;
            if interest.is_readable() {
                let ev = &mut changes[count];
                ev.ident = handle.0;
                ev.filter = libc::EVFILT_READ;
                ev.flags = libc::EV_ADD | libc::EV_ENABLE | libc::EV_ONESHOT;
                ev.udata = (token as usize) as *mut libc::c_void;
                count += 1;
            }
            if interest.is_writable() {
                let ev = &mut changes[count];
                ev.ident = handle.0;
                ev.filter = libc::EVFILT_WRITE;
                ev.flags = libc::EV_ADD | libc::EV_ENABLE | libc::EV_ONESHOT;
                ev.udata = (token as usize) as *mut libc::c_void;
                count += 1;
            }
            if count == 0 {
                return Ok(());
            }
            // SAFETY: kq is valid and changes[..count] are initialized.
            let rc = unsafe {
                libc::kevent(
                    self.kq,
                    changes.as_ptr(),
                    count as i32,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub(crate) fn deregister(&self, handle: RawIoHandle) -> io::Result<()> {
            let mut changes = [empty_kevent(); 2];
            changes[0].ident = handle.0;
            changes[0].filter = libc::EVFILT_READ;
            changes[0].flags = libc::EV_DELETE;
            changes[1].ident = handle.0;
            changes[1].filter = libc::EVFILT_WRITE;
            changes[1].flags = libc::EV_DELETE;
            // Submit individually so ENOENT on one filter does not skip deleting the other.
            for ch in &changes {
                // SAFETY: kq is valid and ch is initialized.
                let _ = unsafe {
                    libc::kevent(self.kq, ch, 1, std::ptr::null_mut(), 0, std::ptr::null())
                };
            }
            Ok(())
        }

        pub(crate) fn wake(&self) -> io::Result<()> {
            if self.wake_pending.swap(true, Ordering::AcqRel) {
                return Ok(());
            }
            let mut wake_ev = empty_kevent();
            wake_ev.ident = WAKE_IDENT;
            wake_ev.filter = libc::EVFILT_USER;
            wake_ev.fflags = libc::NOTE_TRIGGER;
            // SAFETY: kq is valid and wake_ev is initialized.
            let rc = unsafe {
                libc::kevent(self.kq, &wake_ev, 1, std::ptr::null_mut(), 0, std::ptr::null())
            };
            if rc < 0 {
                self.wake_pending.store(false, Ordering::Release);
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub(crate) fn poll(&self, events: &mut Vec<IoEvent>, timeout: Option<Duration>) -> io::Result<usize> {
            let ts = timeout.map(|d| libc::timespec {
                tv_sec: d.as_secs().min(libc::time_t::MAX as u64) as libc::time_t,
                tv_nsec: d.subsec_nanos() as libc::c_long,
            });
            let ts_ptr = ts.as_ref().map_or(std::ptr::null(), |t| t as *const libc::timespec);
            let mut raw = [empty_kevent(); 128];
            // SAFETY: kq is valid, raw holds 128 kevents, and ts_ptr is valid or null.
            let n = unsafe {
                libc::kevent(
                    self.kq,
                    std::ptr::null(),
                    0,
                    raw.as_mut_ptr(),
                    raw.len() as i32,
                    ts_ptr,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    return Ok(0);
                }
                return Err(err);
            }
            let mut delivered = 0usize;
            for ev in &raw[..n as usize] {
                if ev.filter == libc::EVFILT_USER {
                    self.wake_pending.store(false, Ordering::Release);
                    continue;
                }
                let token = (ev.udata as usize) as u64;
                if token == 0 {
                    continue;
                }
                let is_err = (ev.flags & libc::EV_ERROR) != 0;
                let is_eof = (ev.flags & libc::EV_EOF) != 0;
                let error = is_err || (ev.filter == libc::EVFILT_WRITE && is_eof);
                let read_eof = error || (ev.filter == libc::EVFILT_READ && is_eof);
                let readable = ev.filter == libc::EVFILT_READ || error;
                let writable = ev.filter == libc::EVFILT_WRITE || error;
                events.push(IoEvent {
                    token,
                    readable,
                    writable,
                    read_eof,
                    error,
                });
                delivered += 1;
            }
            Ok(delivered)
        }
    }

    impl Drop for OsPoller {
        fn drop(&mut self) {
            // SAFETY: kq is exclusively owned by this OsPoller.
            unsafe { libc::close(self.kq) };
        }
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
)))]
mod imp {
    use super::*;

    pub(crate) fn is_supported() -> bool {
        false
    }

    pub(crate) struct OsPoller;

    impl OsPoller {
        pub(crate) fn new() -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "non-blocking I/O poller is not supported on this Unix target",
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

pub(crate) use imp::{is_supported, OsPoller};
