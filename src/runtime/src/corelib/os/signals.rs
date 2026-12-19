//! OS graceful-interrupt signal builtins (`SIGINT` / `SIGTERM` on POSIX, Ctrl+C / Break on Windows).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct InterruptHub {
    seq: AtomicU64,
    last_sig: AtomicI32,
    gate: parking_lot::Mutex<u64>,
    cv: parking_lot::Condvar,
}

impl InterruptHub {
    fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            last_sig: AtomicI32::new(0),
            gate: parking_lot::Mutex::new(0),
            cv: parking_lot::Condvar::new(),
        }
    }

    fn record(&self, sig: i32) {
        let norm = match sig {
            2 => 2,
            15 => 15,
            other if other > 0 => other,
            _ => 2,
        };
        self.last_sig.store(norm, Ordering::Relaxed);
        let mut guard = self.gate.lock();
        let next = self.seq.fetch_add(1, Ordering::AcqRel) + 1;
        *guard = next;
        self.cv.notify_all();
    }

    fn wait_after(
        &self,
        after_seq: u64,
        timeout_ms: i64,
        can_cancel: bool,
        is_canceled: impl Fn() -> bool,
    ) -> Result<i32, crate::exec::builtin_abi::BuiltinError> {
        if can_cancel && is_canceled() {
            return Err(crate::exec::builtin_abi::BuiltinError::Exception {
                class: "Std.OperationCanceledException",
                message: "Signal wait was canceled.".into(),
            });
        }
        if self.seq.load(Ordering::Acquire) > after_seq {
            let s = self.last_sig.load(Ordering::Acquire);
            return Ok(if s != 0 { s } else { 2 });
        }
        if timeout_ms == 0 {
            return Ok(0);
        }
        let deadline = (timeout_ms > 0)
            .then(|| Instant::now() + Duration::from_millis(timeout_ms as u64));
        let mut guard = self.gate.lock();
        loop {
            if self.seq.load(Ordering::Acquire) > after_seq || *guard > after_seq {
                let s = self.last_sig.load(Ordering::Acquire);
                return Ok(if s != 0 { s } else { 2 });
            }
            if can_cancel && is_canceled() {
                return Err(crate::exec::builtin_abi::BuiltinError::Exception {
                    class: "Std.OperationCanceledException",
                    message: "Signal wait was canceled.".into(),
                });
            }
            match (deadline, can_cancel) {
                (None, false) => {
                    self.cv.wait(&mut guard);
                }
                (None, true) => {
                    let _ = self.cv.wait_for(&mut guard, Duration::from_millis(16));
                }
                (Some(dl), false) => {
                    let now = Instant::now();
                    if now >= dl {
                        return Ok(0);
                    }
                    let _ = self.cv.wait_for(&mut guard, dl.saturating_duration_since(now));
                }
                (Some(dl), true) => {
                    let now = Instant::now();
                    if now >= dl {
                        return Ok(0);
                    }
                    let step = dl.saturating_duration_since(now).min(Duration::from_millis(16));
                    let _ = self.cv.wait_for(&mut guard, step);
                }
            }
        }
    }
}

static HUB: OnceLock<InterruptHub> = OnceLock::new();

fn hub() -> &'static InterruptHub {
    HUB.get_or_init(InterruptHub::new)
}

fn on_os_signal(sig: i32) {
    hub().record(sig);
}

pub(crate) fn ensure_installed() -> bool {
    let _ = hub();
    crate::pal::signal::install_interrupt_handler(on_os_signal)
}

#[z42_rs::builtins]
pub(crate) mod typed {
    use crate::exec::builtin_abi::{Blocking, BuiltinError};
    use crate::vm::VmContext;
    use std::sync::atomic::Ordering;

    /// Install the OS graceful-interrupt handler lazily and report whether the target OS supports it.
    #[builtin(name = "__signal_enable_interrupt")]
    pub(crate) fn signal_enable_interrupt() -> bool {
        super::ensure_installed()
    }

    /// Read the monotonic interrupt sequence counter (installing the OS handler if supported).
    #[builtin(name = "__signal_interrupt_seq")]
    pub(crate) fn signal_interrupt_seq() -> i64 {
        let _ = super::ensure_installed();
        super::hub().seq.load(Ordering::Acquire) as i64
    }

    /// Wait until the interrupt sequence advances past `after_seq`, `timeout_ms` elapses (`0` returned),
    /// or the caller's cancellation token fires (`OperationCanceledException`).
    #[builtin(name = "__signal_wait_next")]
    pub(crate) fn signal_wait_next(
        ctx: &VmContext,
        after_seq: i64,
        timeout_ms: i64,
    ) -> Result<Blocking<i64>, BuiltinError> {
        if timeout_ms < -1 {
            return Err(BuiltinError::ArgumentOutOfRange("timeoutMs".into()));
        }
        let _ = super::ensure_installed();
        let after = if after_seq < 0 { 0u64 } else { after_seq as u64 };
        let cancel_node_id = ctx.core().exec().task_runtime.current_cancel_node(ctx.exec());
        let task_rt = ctx.core().exec().task_runtime.clone();
        Ok(Blocking::new(move || {
            let sig = super::hub().wait_after(
                after,
                timeout_ms,
                cancel_node_id != 0,
                || task_rt.cancellation().is_canceled(cancel_node_id),
            )?;
            Ok(sig as i64)
        }))
    }

    /// Programmatically raise an interrupt event (`2 = SIGINT`, `15 = SIGTERM`).
    #[builtin(name = "__signal_raise_interrupt")]
    pub(crate) fn signal_raise_interrupt(sig: i64) -> Result<(), BuiltinError> {
        if sig != 2 && sig != 15 {
            return Err(BuiltinError::ArgumentOutOfRange("sig".into()));
        }
        super::hub().record(sig as i32);
        Ok(())
    }
}
