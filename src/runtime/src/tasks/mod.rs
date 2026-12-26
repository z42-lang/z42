//! Asynchronous task runtime: cooperative scheduler, I/O reactor, and
//! call-site continuation capture/resume.

pub(crate) mod io_reactor;

#[cfg(feature = "interp")]
pub(crate) mod async_cont;
#[cfg(feature = "interp")]
mod task_sched;

#[cfg(feature = "interp")]
pub(crate) use task_sched::{
    BlockingJob, CancellationRegistry, SpawnedEnvRoot, TaskRuntime, WaitMode,
    abandon_wait, make_canceled_exception, make_timeout_exception, monotonic_ns,
};
