//! Bounded elastic blocking worker pool for `Task.RunBlocking`.
//!
//! Reuses OS threads across blocking calls, propagates `CancelNode`, `deadline_ns`,
//! and `TaskLocal` snapshots via the backing `TaskRecord`, and releases `VmContext`
//! / `Arc<VmCore>` whenever idle so VM teardown is immediate and leak-free.

use crate::exec::builtin_abi::BuiltinError;
use crate::exec::outcome::ExecOutcome;
use crate::metadata::Module;
use crate::object::tokens::FnId;
use crate::object::Value;
use crate::vm::{VmContext, VmCore};
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Weak,
};
use std::time::Duration;

const BLOCKING_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(not(target_arch = "wasm32"))]
const WARM_BLOCKING_GRACE: Duration = Duration::from_millis(25);

/// Frozen closure environment rooted across OS thread / blocking-pool handoff.
///
/// The worker shares this heap but may register after the caller's ABI frame
/// has exited. Transfer only a persistent root, never an untraced `Value`.
pub(crate) struct SpawnedEnvRoot {
    core: Arc<VmCore>,
    handle: crate::gc::RootHandle,
}

impl SpawnedEnvRoot {
    pub(crate) fn capture(ctx: &VmContext, source: crate::object::ArrRef) -> Result<Self, BuiltinError> {
        let heap = ctx.heap();
        let len = source.borrow().len();
        let frozen = crate::object::ArrayObject::alloc_frozen_from(heap, len, |i| source.borrow().get_boxed(i));
        if matches!(frozen, Value::Null) {
            return Err(BuiltinError::Exception {
                class: "Std.OutOfMemoryException",
                message: "cannot allocate worker closure environment".into(),
            });
        }
        Ok(Self {
            core: Arc::clone(ctx.core()),
            handle: heap.pin_persistent_root(frozen),
        })
    }

    pub(crate) fn read(&self) -> anyhow::Result<Value> {
        self.core
            .heap()
            .read_root(self.handle)
            .ok_or_else(|| anyhow::anyhow!("missing worker closure environment root"))
    }
}

impl Drop for SpawnedEnvRoot {
    fn drop(&mut self) {
        self.core.heap().unpin_root(self.handle);
    }
}

pub(crate) struct BlockingJob {
    pub(crate) task_id: u64,
    pub(crate) fn_id: FnId,
    pub(crate) env_root: Option<SpawnedEnvRoot>,
    pub(crate) module: Arc<Module>,
}

#[derive(Default)]
struct BlockingPoolState {
    queue: VecDeque<BlockingJob>,
    total_workers: usize,
    idle_workers: usize,
    shutdown: bool,
}

pub(crate) struct BlockingPool {
    state: Mutex<BlockingPoolState>,
    cv: Condvar,
    max_workers: AtomicUsize,
    attached_workers: AtomicUsize,
}

#[cfg(not(target_arch = "wasm32"))]
struct AttachedBlockingGuard<'a> {
    pool: &'a BlockingPool,
}

#[cfg(not(target_arch = "wasm32"))]
impl<'a> AttachedBlockingGuard<'a> {
    fn enter(pool: &'a BlockingPool) -> Self {
        pool.attached_workers.fetch_add(1, Ordering::AcqRel);
        Self { pool }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for AttachedBlockingGuard<'_> {
    fn drop(&mut self) {
        self.pool.attached_workers.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Default for BlockingPool {
    fn default() -> Self {
        Self::new()
    }
}

impl BlockingPool {
    pub(crate) fn new() -> Self {
        #[cfg(target_arch = "wasm32")]
        let max_workers = 0;
        #[cfg(not(target_arch = "wasm32"))]
        let max_workers = std::thread::available_parallelism()
            .map(|n| n.get().saturating_mul(8))
            .unwrap_or(64)
            .clamp(64, 512);
        Self {
            state: Mutex::new(BlockingPoolState::default()),
            cv: Condvar::new(),
            max_workers: AtomicUsize::new(max_workers),
            attached_workers: AtomicUsize::new(0),
        }
    }

    pub(crate) fn set_max_workers(&self, max_workers: usize) {
        #[cfg(target_arch = "wasm32")]
        let clamped = {
            let _ = max_workers;
            0
        };
        #[cfg(not(target_arch = "wasm32"))]
        let clamped = max_workers.clamp(1, 4096);
        self.max_workers.store(clamped, Ordering::Release);
    }

    #[inline]
    pub(super) fn attached_workers(&self) -> usize {
        self.attached_workers.load(Ordering::Acquire)
    }

    #[inline]
    pub(super) fn notify_all_workers(&self) {
        let st = self.state.lock();
        if st.idle_workers > 0 {
            self.cv.notify_all();
        }
    }

    pub(crate) fn shutdown(&self) {
        let mut st = self.state.lock();
        st.shutdown = true;
        st.queue.clear();
        self.cv.notify_all();
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn submit(
        self: &Arc<Self>,
        _core: &Arc<VmCore>,
        _job: BlockingJob,
    ) -> Result<(), BuiltinError> {
        Err(BuiltinError::Exception {
            class: "Std.PlatformNotSupportedException",
            message: "__task_run_blocking is not supported on wasm32.".into(),
        })
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn submit(
        self: &Arc<Self>,
        core: &Arc<VmCore>,
        job: BlockingJob,
    ) -> Result<(), BuiltinError> {
        let submitted_task_id = job.task_id;
        let max_workers = self.max_workers.load(Ordering::Acquire);
        let need_spawn = {
            let mut st = self.state.lock();
            if st.shutdown {
                return Err(BuiltinError::Exception {
                    class: "Std.ObjectDisposedException",
                    message: "Blocking task pool is shutting down.".into(),
                });
            }
            st.queue.push_back(job);
            if st.idle_workers > 0 {
                self.cv.notify_one();
                false
            } else if st.total_workers < max_workers {
                st.total_workers += 1;
                true
            } else {
                false
            }
        };

        if need_spawn {
            let pool = Arc::clone(self);
            let core_weak = Arc::downgrade(core);
            let stack_size = core.vm_thread_stack_size();
            let spawned = std::thread::Builder::new()
                .name("z42-run-blocking".into())
                .stack_size(stack_size)
                .spawn(move || pool.worker_loop(core_weak));
            if let Err(err) = spawned {
                let mut st = self.state.lock();
                st.total_workers = st.total_workers.saturating_sub(1);
                if st.total_workers == 0 {
                    // Only roll back if our exact job is still unpopped in the queue.
                    if let Some(pos) = st.queue.iter().position(|j| j.task_id == submitted_task_id) {
                        let _ = st.queue.remove(pos);
                        return Err(BuiltinError::Exception {
                            class: "Std.Threading.ThreadException",
                            message: format!("__task_run_blocking: cannot create worker thread: {err}"),
                        });
                    }
                }
            }
        }
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wait_for_warm_job(&self, worker_ctx: &VmContext) -> Option<BlockingJob> {
        let rt = &worker_ctx.core().exec().task_runtime;
        let should_detach = || {
            worker_ctx.core().threads().registered_context_count() <= rt.total_attached_workers()
        };
        let deadline = std::time::Instant::now() + WARM_BLOCKING_GRACE;
        loop {
            let mut st = self.state.lock();
            if st.shutdown || should_detach() {
                return None;
            }
            if let Some(job) = st.queue.pop_front() {
                return Some(job);
            }
            let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return None;
            };
            st.idle_workers += 1;
            let timed_out = self.cv.wait_for(&mut st, rem).timed_out();
            st.idle_workers = st.idle_workers.saturating_sub(1);
            if st.shutdown || should_detach() {
                return None;
            }
            if let Some(job) = st.queue.pop_front() {
                return Some(job);
            }
            if timed_out {
                return None;
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn worker_loop(self: Arc<Self>, core_weak: Weak<VmCore>) {
        loop {
            let first_job = {
                let mut st = self.state.lock();
                loop {
                    if let Some(job) = st.queue.pop_front() {
                        break Some(job);
                    }
                    if st.shutdown || core_weak.strong_count() == 0 {
                        st.total_workers = st.total_workers.saturating_sub(1);
                        return;
                    }
                    st.idle_workers += 1;
                    let timed_out = self.cv.wait_for(&mut st, BLOCKING_IDLE_TIMEOUT).timed_out();
                    st.idle_workers = st.idle_workers.saturating_sub(1);
                    if let Some(job) = st.queue.pop_front() {
                        break Some(job);
                    }
                    if st.shutdown || core_weak.strong_count() == 0 || timed_out {
                        st.total_workers = st.total_workers.saturating_sub(1);
                        return;
                    }
                }
            };

            let Some(mut job) = first_job else {
                return;
            };
            let Some(core) = core_weak.upgrade() else {
                return;
            };

            // Reuse one VmContext across consecutive jobs and short bursts (GC-parked while warm),
            // detaching immediately when the last non-worker user VmContext exits.
            let _attached = AttachedBlockingGuard::enter(&self);
            let worker_ctx = crate::vm::VmContext::new_with_core(core);
            let _heap = crate::gc::ambient::HeapGuard::enter(worker_ctx.heap());

            loop {
                execute_blocking_job(&worker_ctx, job);
                let immediate = {
                    let mut st = self.state.lock();
                    if st.shutdown {
                        None
                    } else {
                        st.queue.pop_front()
                    }
                };
                if let Some(next) = immediate {
                    job = next;
                    continue;
                }
                worker_ctx.exec().set_scheduler_idle_park(true);
                let park = crate::threads::safepoint::NativeParkGuard::enter(&worker_ctx);
                let warm_next = self.wait_for_warm_job(&worker_ctx);
                drop(park);
                worker_ctx.exec().set_scheduler_idle_park(false);
                match warm_next {
                    Some(next) => job = next,
                    None => break,
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn execute_blocking_job(worker_ctx: &crate::vm::VmContext, job: BlockingJob) {
    let BlockingJob {
        task_id,
        fn_id,
        env_root,
        module: module_arc,
    } = job;
    let module = module_arc.as_ref();
    let rt = &worker_ctx.core().exec().task_runtime;

    // Bind current_task_id so Cancellation, Task.Timeout deadline, and TaskLocal<T>
    // automatically observe the context inherited from the caller of Task.RunBlocking.
    let prev_task = worker_ctx.exec().set_current_task_id(task_id);
    let prev_shield = worker_ctx.exec().is_cancel_shielded();
    worker_ctx.exec().exit_cancel_shield(false);

    // Fast-abort queued jobs whose inherited cancellation token or deadline fired before start.
    if let Some(exc) = rt.check_pre_wait_cancel_or_timeout(worker_ctx, module) {
        drop(env_root);
        worker_ctx.exec().exit_cancel_shield(prev_shield);
        worker_ctx.exec().set_current_task_id(prev_task);
        rt.complete_task(worker_ctx, module, task_id, ExecOutcome::Thrown(exc));
        return;
    }

    rt.mark_task_executing(task_id);
    let _no_suspend = worker_ctx.exec().enter_no_suspend();

    let run_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let environment = env_root.as_ref().map(SpawnedEnvRoot::read).transpose()?;
        let Some(target) = worker_ctx.core().runtime().callable_fn(fn_id) else {
            return Err(anyhow::anyhow!(
                "RunBlocking: FnId {} not registered",
                fn_id.0
            ));
        };
        let mark = worker_ctx.exec().struct_arena_mark();
        let fid = worker_ctx.exec().next_frame_id();
        let res = crate::exec::indirect_return::invoke_task(
            worker_ctx,
            module,
            target,
            fn_id.0 as usize,
            fid,
            environment,
        );
        worker_ctx.exec().truncate_struct_arena(mark);
        res
    }));

    worker_ctx.exec().exit_cancel_shield(prev_shield);
    worker_ctx.exec().set_current_task_id(prev_task);
    rt.flush_thread_ready(worker_ctx.exec());

    let (class, message) = match run_res {
        Ok(Ok(ExecOutcome::Suspended)) => {
            crate::exec::outcome::discard_suspension(worker_ctx);
            (
                "Std.InvalidOperationException",
                "RunBlocking callback cannot suspend asynchronously.".into(),
            )
        }
        Ok(Ok(ExecOutcome::Thrown(Value::Null))) => {
            rt.fail_task(worker_ctx, task_id, "RunBlocking threw a null exception");
            return;
        }
        Ok(Ok(outcome)) => {
            rt.complete_task(worker_ctx, module, task_id, outcome);
            return;
        }
        Ok(Err(err)) => (
            "Std.Threading.ThreadException",
            format!("RunBlocking failed: {err}"),
        ),
        Err(_) => (
            "Std.Threading.ThreadException",
            "RunBlocking worker panicked.".into(),
        ),
    };

    if crate::exec::stack_guard::is_fatal(worker_ctx) {
        rt.fail_task(worker_ctx, task_id, &message);
        return;
    }
    match crate::exec::exception::make_stdlib_exception(worker_ctx, module, class, message.clone())
    {
        Ok(exc @ Value::Object(_)) => {
            rt.complete_task(worker_ctx, module, task_id, ExecOutcome::Thrown(exc))
        }
        _ => rt.fail_task(worker_ctx, task_id, &message),
    }
}
