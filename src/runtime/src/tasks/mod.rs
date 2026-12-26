//! Asynchronous task runtime: cooperative scheduler, I/O reactor, and
//! call-site continuation capture/resume.

pub(crate) mod io_reactor;
pub(crate) mod async_cont;
pub(crate) mod task_sched;
