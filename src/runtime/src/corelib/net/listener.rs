//! 监听槽位与事件驱动的可中断 accept 等待，供 `net/tcp.rs`（ABI v2）使用。
//! 同步 accept 经 [`crate::tasks::io_reactor::IoReactor`] 阻塞等待，关闭时即时唤醒；
//! 异步 accept 复用同一个 [`IoRegistration`] 通过 `WaitSlot` 非阻塞挂起。

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;

use crate::tasks::io_reactor::{IoReactor, IoRegistration};
use crate::pal::io::{tcp_listener_handle, Interest};

/// 仅当平台无非阻塞 I/O poller 时退化使用的轮询周期。
pub(crate) const ACCEPT_POLL_MS: i32 = 100;

struct ListenerInner {
    // 声明在 `listener` 之前：Drop 按声明顺序执行，确保先从 OS poller 注销再关闭 fd。
    io_reg: Mutex<Option<Arc<IoRegistration>>>,
    listener: TcpListener,
    closed: AtomicBool,
    nonblocking: AtomicBool,
}

#[derive(Clone)]
pub(crate) struct ListenerSlot {
    inner: Arc<ListenerInner>,
}

impl ListenerSlot {
    pub(crate) fn new(listener: TcpListener) -> Self {
        Self {
            inner: Arc::new(ListenerInner {
                io_reg: Mutex::new(None),
                listener,
                closed: AtomicBool::new(false),
                nonblocking: AtomicBool::new(false),
            }),
        }
    }

    #[inline]
    pub(crate) fn listener(&self) -> &TcpListener {
        &self.inner.listener
    }

    #[inline]
    pub(crate) fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    pub(crate) fn ensure_nonblocking(&self) -> io::Result<()> {
        if !self.inner.nonblocking.load(Ordering::Acquire) {
            self.inner.listener.set_nonblocking(true)?;
            self.inner.nonblocking.store(true, Ordering::Release);
        }
        Ok(())
    }

    /// 懒注册到 VM 的 [`IoReactor`]；若已关闭则返回 `Ok(None)`，避免关闭后漏注册。
    pub(crate) fn registration(&self, reactor: &IoReactor) -> io::Result<Option<Arc<IoRegistration>>> {
        if self.is_closed() {
            return Ok(None);
        }
        let mut guard = self.inner.io_reg.lock();
        if self.is_closed() {
            return Ok(None);
        }
        if let Some(reg) = guard.as_ref() {
            return Ok(Some(Arc::clone(reg)));
        }
        let reg = reactor.register(tcp_listener_handle(&self.inner.listener))?;
        *guard = Some(Arc::clone(&reg));
        Ok(Some(reg))
    }

    /// 标记关闭并立即唤醒所有挂起中的同步与异步 accept 等待者。
    pub(crate) fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        if let Some(reg) = self.inner.io_reg.lock().take() {
            reg.close();
        }
    }
}

/// accept 等待的结束原因 —— 区分「listener 被关了」与真 I/O 错误。
pub(crate) enum AcceptWait {
    Closed,
    Io(io::Error),
}

/// 同步阻塞等待一个连接进来（供 park 状态调用）：
/// 优先注册到 [`IoReactor`] 做事件驱动等待（0 空转轮询、关闭即时唤醒）；
/// 仅在不支持 OS poller 的目标上退化到 `pal::net::wait_readable`。
pub(crate) fn accept_wait(
    slot: &ListenerSlot,
    reactor: &IoReactor,
) -> Result<(TcpStream, SocketAddr), AcceptWait> {
    slot.ensure_nonblocking().map_err(AcceptWait::Io)?;
    loop {
        if slot.is_closed() {
            return Err(AcceptWait::Closed);
        }
        match slot.listener().accept() {
            Ok((stream, peer)) => {
                stream.set_nonblocking(false).map_err(AcceptWait::Io)?;
                return Ok((stream, peer));
            }
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                if reactor.is_supported() {
                    let Some(reg) = slot.registration(reactor).map_err(AcceptWait::Io)? else {
                        return Err(AcceptWait::Closed);
                    };
                    if !reg.wait_sync(Interest::READABLE).map_err(AcceptWait::Io)? {
                        return Err(AcceptWait::Closed);
                    }
                } else {
                    crate::pal::net::wait_readable(slot.listener(), ACCEPT_POLL_MS)
                        .map_err(AcceptWait::Io)?;
                }
            }
            Err(e) => return Err(AcceptWait::Io(e)),
        }
    }
}
