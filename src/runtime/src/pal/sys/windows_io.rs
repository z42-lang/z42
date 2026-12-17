use std::collections::HashMap;
use std::io;
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::time::Duration;

use parking_lot::Mutex;

use crate::pal::io::{Interest, IoEvent, RawIoHandle};

const POLLRDNORM: i16 = 0x0100;
const POLLWRNORM: i16 = 0x0010;
const POLLERR: i16 = 0x0001;
const POLLHUP: i16 = 0x0002;
const POLLNVAL: i16 = 0x0004;
const SOL_SOCKET: i32 = 0xFFFF;
const SO_CONNECT_TIME: i32 = 0x700C;

#[repr(C)]
struct WsaPollFd {
    fd: usize,
    events: i16,
    revents: i16,
}

extern "system" {
    fn WSAPoll(fdarray: *mut WsaPollFd, fds: u32, timeout: i32) -> i32;
    fn getsockopt(s: usize, level: i32, optname: i32, optval: *mut u8, optlen: *mut i32) -> i32;
}

pub(crate) fn is_supported() -> bool {
    true
}

#[inline]
pub(crate) fn tcp_stream_handle(stream: &TcpStream) -> RawIoHandle {
    RawIoHandle(stream.as_raw_socket() as usize)
}

#[inline]
pub(crate) fn tcp_listener_handle(listener: &TcpListener) -> RawIoHandle {
    RawIoHandle(listener.as_raw_socket() as usize)
}

#[inline]
pub(crate) fn udp_socket_handle(socket: &UdpSocket) -> RawIoHandle {
    RawIoHandle(socket.as_raw_socket() as usize)
}

/// On Windows `getpeername()` succeeds while a non-blocking `connect()` is still
/// in progress; `SO_CONNECT_TIME` returns `u32::MAX` until the handshake completes.
pub(crate) fn tcp_is_connected(stream: &TcpStream) -> io::Result<bool> {
    let mut secs: u32 = u32::MAX;
    let mut len: i32 = std::mem::size_of::<u32>() as i32;
    // SAFETY: valid Winsock handle and initialized 4-byte out buffer.
    let rc = unsafe {
        getsockopt(
            stream.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_CONNECT_TIME,
            (&mut secs as *mut u32).cast::<u8>(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(secs != u32::MAX)
}

pub(crate) struct OsPoller {
    wake_sock: UdpSocket,
    entries: Mutex<HashMap<usize, (u64, Interest)>>,
}

impl OsPoller {
    pub(crate) fn new() -> io::Result<Self> {
        let wake_sock = UdpSocket::bind("127.0.0.1:0")?;
        let addr = wake_sock.local_addr()?;
        wake_sock.connect(addr)?;
        wake_sock.set_nonblocking(true)?;
        Ok(Self {
            wake_sock,
            entries: Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn arm(&self, handle: RawIoHandle, token: u64, interest: Interest) -> io::Result<()> {
        if interest.is_empty() {
            return self.deregister(handle);
        }
        self.entries.lock().insert(handle.0, (token, interest));
        let _ = self.wake();
        Ok(())
    }

    pub(crate) fn deregister(&self, handle: RawIoHandle) -> io::Result<()> {
        if self.entries.lock().remove(&handle.0).is_some() {
            let _ = self.wake();
        }
        Ok(())
    }

    pub(crate) fn wake(&self) -> io::Result<()> {
        match self.wake_sock.send(&[1u8]) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn drain_wake(&self) {
        let mut buf = [0u8; 64];
        while self.wake_sock.recv(&mut buf).is_ok() {}
    }

    pub(crate) fn poll(&self, events: &mut Vec<IoEvent>, timeout: Option<Duration>) -> io::Result<usize> {
        let timeout_ms = match timeout {
            // WSAPoll sees a snapshot. arm/deregister/shutdown wake it via
            // best-effort UDP. If that datagram is lost, an infinite wait
            // could strand a new connection outside the snapshot forever.
            // Return to the reactor to recheck shutdown and rebuild the set.
            None => 1000,
            Some(d) => d.as_millis().min(i32::MAX as u128) as i32,
        };
        let mut pfds = Vec::new();
        let mut tokens = Vec::new();
        pfds.push(WsaPollFd {
            fd: self.wake_sock.as_raw_socket() as usize,
            events: POLLRDNORM,
            revents: 0,
        });
        tokens.push(0u64);
        {
            let guard = self.entries.lock();
            pfds.reserve(guard.len());
            tokens.reserve(guard.len());
            for (&fd, &(token, interest)) in guard.iter() {
                let mut ev = 0i16;
                if interest.is_readable() {
                    ev |= POLLRDNORM;
                }
                if interest.is_writable() {
                    ev |= POLLWRNORM;
                }
                if ev != 0 {
                    pfds.push(WsaPollFd { fd, events: ev, revents: 0 });
                    tokens.push(token);
                }
            }
        }
        // SAFETY: pfds is a contiguous initialized array of WSAPOLLFD structs.
        let rc = unsafe { WSAPoll(pfds.as_mut_ptr(), pfds.len() as u32, timeout_ms) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        if rc == 0 {
            return Ok(0);
        }
        if pfds[0].revents != 0 {
            self.drain_wake();
        }
        let mut delivered = 0usize;
        let mut fired_fds = Vec::new();
        for (pfd, &token) in pfds[1..].iter().zip(&tokens[1..]) {
            if pfd.revents == 0 {
                continue;
            }
            let r = pfd.revents;
            let error = (r & (POLLERR | POLLHUP | POLLNVAL)) != 0;
            let readable = error || (r & POLLRDNORM) != 0;
            let writable = error || (r & POLLWRNORM) != 0;
            events.push(IoEvent {
                token,
                readable,
                writable,
                error,
            });
            fired_fds.push((pfd.fd, token));
            delivered += 1;
        }
        if !fired_fds.is_empty() {
            let mut guard = self.entries.lock();
            for (fd, token) in fired_fds {
                if guard.get(&fd).is_some_and(|&(cur_tok, _)| cur_tok == token) {
                    guard.remove(&fd);
                }
            }
        }
        Ok(delivered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missed_wake_does_not_strand_a_new_listener() {
        let poller = OsPoller::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let handle = tcp_listener_handle(&listener);
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut events = Vec::new();
            // No datagram arrives for this stale, empty snapshot. Bound the
            // test externally so reverting to an infinite poll fails promptly.
            assert_eq!(poller.poll(&mut events, None).unwrap(), 0);
            tx.send(poller).unwrap();
        });
        let poller = rx.recv_timeout(Duration::from_secs(5)).expect("stale WSAPoll snapshot");
        worker.join().unwrap();

        // Rebuild with a pending connection but no wake byte.
        poller.entries.lock().insert(handle.0, (42, Interest::READABLE));
        let _peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut events = Vec::new();
        assert_eq!(poller.poll(&mut events, Some(Duration::from_secs(2))).unwrap(), 1);
        assert_eq!(events[0].token, 42);
        assert!(events[0].readable);
        assert!(!events[0].error);
    }
}
