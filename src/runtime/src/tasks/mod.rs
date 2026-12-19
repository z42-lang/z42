//! Asynchronous task runtime: cooperative scheduler, I/O reactor, and
//! call-site continuation capture/resume.

pub(crate) mod io_reactor;

#[cfg(feature = "interp")]
pub(crate) mod async_cont;
#[cfg(feature = "interp")]
pub(crate) mod task_sched;
