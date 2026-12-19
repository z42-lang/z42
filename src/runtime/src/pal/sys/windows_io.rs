use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::time::Duration;

use parking_lot::Mutex;
use rustc_hash::FxHashMap;

use crate::pal::io::{Interest, IoEvent, RawIoHandle};

const POLLRDNORM: i16 = 0x0100;
const POLLWRNORM: i16 = 0x0010;
const POLLERR: i16 = 0x0001;
const POLLHUP: i16 = 0x0002;
const POLLNVAL: i16 = 0x0004;
const SOL_SOCKET: i32 = 0xFFFF;
const SO_CONNECT_TIME: i32 = 0x700C;

#[repr(C)]
#[derive(Clone, Copy)]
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

#[derive(Clone, Copy)]
struct ArmedEntry {
    token: u64,
    interest: Interest,
    seq: u64,
}

#[derive(Default)]
struct PollerState {
    entries: FxHashMap<usize, ArmedEntry>,
    next_seq: u64,
    wake_armed: bool,
}

#[derive(Default)]
struct PollScratch {
    pfds: Vec<WsaPollFd>,
    meta: Vec<(u64, u64)>,
    fired_fds: Vec<(usize, u64, u64)>,
}

pub(crate) struct OsPoller {
    wake_rx: TcpStream,
    wake_tx: TcpStream,
    state: Mutex<PollerState>,
    scratch: Mutex<PollScratch>,
}

impl OsPoller {
    pub(crate) fn new() -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let wake_tx = TcpStream::connect(addr)?;
        let (wake_rx, _) = listener.accept()?;
        drop(listener);
        wake_tx.set_nodelay(true)?;
        wake_rx.set_nodelay(true)?;
        wake_tx.set_nonblocking(true)?;
        wake_rx.set_nonblocking(true)?;
        Ok(Self {
            wake_rx,
            wake_tx,
            state: Mutex::new(PollerState::default()),
            scratch: Mutex::new(PollScratch::default()),
        })
    }

    fn wake_locked(&self, st: &mut PollerState) -> io::Result<()> {
        if st.wake_armed {
            return Ok(());
        }
        match (&self.wake_tx).write(&[1u8]) {
            Ok(_) => {
                st.wake_armed = true;
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                st.wake_armed = true;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) fn arm(
        &self,
        handle: RawIoHandle,
        token: u64,
        interest: Interest,
        _already_added: bool,
    ) -> io::Result<()> {
        if interest.is_empty() {
            return self.deregister(handle);
        }
        let mut st = self.state.lock();
        st.next_seq = st.next_seq.wrapping_add(1);
        let seq = st.next_seq;
        st.entries.insert(
            handle.0,
            ArmedEntry {
                token,
                interest,
                seq,
            },
        );
        let _ = self.wake_locked(&mut st);
        Ok(())
    }

    pub(crate) fn deregister(&self, handle: RawIoHandle) -> io::Result<()> {
        let mut st = self.state.lock();
        if st.entries.remove(&handle.0).is_some() {
            let _ = self.wake_locked(&mut st);
        }
        Ok(())
    }

    pub(crate) fn wake(&self) -> io::Result<()> {
        let mut st = self.state.lock();
        self.wake_locked(&mut st)
    }

    pub(crate) fn poll(&self, events: &mut Vec<IoEvent>, timeout: Option<Duration>) -> io::Result<usize> {
        let timeout_ms = match timeout {
            None => -1,
            Some(d) => d.as_millis().min(i32::MAX as u128) as i32,
        };
        let mut scratch = self.scratch.lock();
        let PollScratch {
            pfds,
            meta,
            fired_fds,
        } = &mut *scratch;
        pfds.clear();
        meta.clear();
        fired_fds.clear();

        pfds.push(WsaPollFd {
            fd: self.wake_rx.as_raw_socket() as usize,
            events: POLLRDNORM,
            revents: 0,
        });
        meta.push((0u64, 0u64));
        {
            let mut st = self.state.lock();
            // Drain pending wake bytes and clear `wake_armed` atomically with snapshotting
            // `entries` so any later `arm`/`deregister`/`wake` sends a fresh wake byte.
            let mut buf = [0u8; 64];
            while (&self.wake_rx).read(&mut buf).is_ok_and(|n| n > 0) {}
            st.wake_armed = false;

            pfds.reserve(st.entries.len());
            meta.reserve(st.entries.len());
            for (&fd, entry) in st.entries.iter() {
                let mut ev = 0i16;
                if entry.interest.is_readable() {
                    ev |= POLLRDNORM;
                }
                if entry.interest.is_writable() {
                    ev |= POLLWRNORM;
                }
                if ev != 0 {
                    pfds.push(WsaPollFd {
                        fd,
                        events: ev,
                        revents: 0,
                    });
                    meta.push((entry.token, entry.seq));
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
        let mut delivered = 0usize;
        for (pfd, &(token, seq)) in pfds[1..].iter().zip(&meta[1..]) {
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
                read_eof: error,
                error,
            });
            fired_fds.push((pfd.fd, token, seq));
            delivered += 1;
        }
        if !fired_fds.is_empty() {
            let mut st = self.state.lock();
            for &(fd, token, seq) in fired_fds.iter() {
                if st
                    .entries
                    .get(&fd)
                    .is_some_and(|cur| cur.token == token && cur.seq == seq)
                {
                    st.entries.remove(&fd);
                }
            }
        }
        Ok(delivered)
    }
}
