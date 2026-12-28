//! Lazy M:N work-stealing worker pool and carrier compensation for `TaskRuntime`.
//!
//! Idle workers hold only `Weak<VmCore>` and no `VmContext` so they neither create
//! reference cycles nor participate in GC stop-the-world pauses while sleeping.

use super::TaskRuntime;
use crate::vm::VmCore;
use parking_lot::Mutex;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, OnceLock, Weak,
};

#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
const COMPENSATION_IDLE_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(not(target_arch = "wasm32"))]
const WARM_CONTEXT_GRACE: Duration = Duration::from_millis(50);

pub(super) struct WorkerPool {
    vm_core: OnceLock<Weak<VmCore>>,
    self_rt: OnceLock<Weak<TaskRuntime>>,
    target_concurrency: AtomicUsize,
    spawned_base: AtomicUsize,
    attached_workers: AtomicUsize,
    blocked_workers: AtomicUsize,
    active_compensation: AtomicUsize,
    shutdown: AtomicBool,
    spawn_lock: Mutex<()>,
}

impl Default for WorkerPool {
    fn default() -> Self {
        Self {
            vm_core: OnceLock::new(),
            self_rt: OnceLock::new(),
            target_concurrency: AtomicUsize::new(1),
            spawned_base: AtomicUsize::new(0),
            attached_workers: AtomicUsize::new(0),
            blocked_workers: AtomicUsize::new(0),
            active_compensation: AtomicUsize::new(0),
            shutdown: AtomicBool::new(false),
            spawn_lock: Mutex::new(()),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct DriverScopeGuard<'a> {
    exec: &'a crate::exec::ThreadExecState,
}

#[cfg(not(target_arch = "wasm32"))]
impl<'a> DriverScopeGuard<'a> {
    fn enter(exec: &'a crate::exec::ThreadExecState) -> Self {
        exec.enter_scheduler_driver();
        Self { exec }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for DriverScopeGuard<'_> {
    fn drop(&mut self) {
        self.exec.exit_scheduler_driver();
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct AttachedWorkerGuard<'a> {
    pool: &'a WorkerPool,
}

#[cfg(not(target_arch = "wasm32"))]
impl<'a> AttachedWorkerGuard<'a> {
    fn enter(pool: &'a WorkerPool) -> Self {
        pool.attached_workers.fetch_add(1, Ordering::AcqRel);
        Self { pool }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for AttachedWorkerGuard<'_> {
    fn drop(&mut self) {
        self.pool.attached_workers.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct CompensationGuard {
    rt: Arc<TaskRuntime>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for CompensationGuard {
    fn drop(&mut self) {
        self.rt
            .worker_pool
            .active_compensation
            .fetch_sub(1, Ordering::AcqRel);
    }
}

impl WorkerPool {
    pub(super) fn bind_vm(
        &self,
        core: Weak<VmCore>,
        rt: Weak<TaskRuntime>,
        target_concurrency: usize,
    ) {
        let _ = self.vm_core.set(core);
        let _ = self.self_rt.set(rt);
        #[cfg(target_arch = "wasm32")]
        let clamped = 0;
        #[cfg(not(target_arch = "wasm32"))]
        let clamped = target_concurrency.min(256);
        self.target_concurrency.store(clamped, Ordering::Release);
    }

    #[inline]
    pub(super) fn attached_workers(&self) -> usize {
        self.attached_workers.load(Ordering::Acquire)
    }

    #[inline]
    pub(super) fn is_multi_worker(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.target_concurrency.load(Ordering::Acquire) >= 2
                && self.vm_core.get().is_some()
                && !self.shutdown.load(Ordering::Acquire)
        }
    }

    pub(super) fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn set_spawned_base_for_test(&self, count: usize) {
        self.spawned_base.store(count, Ordering::Release);
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn ensure_worker(&self) {}

    /// Lazily spawn a base worker up to `target_concurrency`, or an elastic compensation
    /// worker when blocked base workers drop active unblocked capacity below `target_concurrency`.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(super) fn ensure_worker(&self) {
        if !self.is_multi_worker() {
            return;
        }
        let target = self.target_concurrency.load(Ordering::Acquire);
        let spawned = self.spawned_base.load(Ordering::Acquire);
        let blocked = self.blocked_workers.load(Ordering::Acquire);
        let comp = self.active_compensation.load(Ordering::Acquire);
        if spawned >= target && (spawned + comp).saturating_sub(blocked) >= target {
            return;
        }
        self.spawn_worker_slow(target);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    fn spawn_worker_slow(&self, target: usize) {
        let Some(rt) = self.self_rt.get().and_then(Weak::upgrade) else {
            return;
        };
        if rt.ready.has_idle_workers() {
            rt.ready.notify_one_worker();
            return;
        }
        let Some(_guard) = self.spawn_lock.try_lock() else {
            return;
        };
        if self.shutdown.load(Ordering::Acquire) || rt.ready.has_idle_workers() {
            rt.ready.notify_one_worker();
            return;
        }
        let current = self.spawned_base.load(Ordering::Acquire);
        if current < target {
            let Some(core) = self.vm_core.get().and_then(Weak::upgrade) else {
                return;
            };
            if core.runtime().module.is_none() {
                return;
            }
            let stack_size = core.vm_thread_stack_size;
            let slot = current;
            self.spawned_base.store(current + 1, Ordering::Release);
            let core_weak = Arc::downgrade(&core);
            drop(core);

            let spawned = std::thread::Builder::new()
                .name(format!("z42-async-worker-{slot}"))
                .stack_size(stack_size)
                .spawn(move || {
                    struct BaseWorkerGuard {
                        rt: Arc<TaskRuntime>,
                    }
                    impl Drop for BaseWorkerGuard {
                        fn drop(&mut self) {
                            let _ = self.rt.worker_pool.spawned_base.try_update(
                                Ordering::AcqRel,
                                Ordering::Acquire,
                                |cur| cur.checked_sub(1),
                            );
                        }
                    }
                    let _base_guard = BaseWorkerGuard { rt: Arc::clone(&rt) };
                    run_worker_loop(rt, core_weak, Some(slot), None);
                });
            if spawned.is_err() {
                self.spawned_base.fetch_sub(1, Ordering::AcqRel);
            }
            return;
        }

        let blocked = self.blocked_workers.load(Ordering::Acquire);
        let cur_comp = self.active_compensation.load(Ordering::Acquire);
        if (current + cur_comp).saturating_sub(blocked) < target && rt.ready.has_runnable_work() {
            self.spawn_compensation_locked(rt, target, cur_comp);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_compensation_locked(&self, rt: Arc<TaskRuntime>, target: usize, cur_comp: usize) {
        let comp_cap = target.saturating_mul(2).clamp(2, 32);
        if cur_comp >= comp_cap {
            return;
        }
        let Some(core) = self.vm_core.get().and_then(Weak::upgrade) else {
            return;
        };
        if core.runtime().module.is_none() {
            return;
        }
        let stack_size = core.vm_thread_stack_size;
        let core_weak = Arc::downgrade(&core);

        self.active_compensation.fetch_add(1, Ordering::AcqRel);
        let spawned = std::thread::Builder::new()
            .name(format!("z42-async-comp-{cur_comp}"))
            .stack_size(stack_size)
            .spawn(move || {
                let _comp_guard = CompensationGuard {
                    rt: Arc::clone(&rt),
                };
                run_worker_loop(rt, core_weak, None, Some(COMPENSATION_IDLE_TIMEOUT));
            });
        if spawned.is_ok() {
            core.diagnostics()
                .counters()
                .carrier_compensations
                .fetch_add(1, Ordering::Relaxed);
        } else {
            self.active_compensation.fetch_sub(1, Ordering::AcqRel);
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn on_worker_blocking_enter(&self) {}

    #[cfg(target_arch = "wasm32")]
    pub(super) fn on_worker_blocking_exit(&self) {}

    /// Called when a pool worker enters a blocking native call (`NativeParkGuard` outside
    /// scheduler idle park): spawns an elastic compensation worker if runnable tasks remain.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn on_worker_blocking_enter(&self) {
        self.blocked_workers.fetch_add(1, Ordering::AcqRel);
        if !self.is_multi_worker() {
            return;
        }
        let Some(rt) = self.self_rt.get().and_then(Weak::upgrade) else {
            return;
        };
        if !rt.ready.has_runnable_work() {
            return;
        }
        let target = self.target_concurrency.load(Ordering::Acquire);
        let comp_cap = target.saturating_mul(2).clamp(2, 32);
        if self.active_compensation.load(Ordering::Acquire) >= comp_cap {
            return;
        }
        let _guard = self.spawn_lock.lock();
        if self.shutdown.load(Ordering::Acquire) {
            return;
        }
        let cur_comp = self.active_compensation.load(Ordering::Acquire);
        let spawned = self.spawned_base.load(Ordering::Acquire);
        let blocked = self.blocked_workers.load(Ordering::Acquire);
        if (spawned + cur_comp).saturating_sub(blocked) < target {
            self.spawn_compensation_locked(rt, target, cur_comp);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn on_worker_blocking_exit(&self) {
        let _ = self
            .blocked_workers
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| cur.checked_sub(1));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_worker_loop(
    rt: Arc<TaskRuntime>,
    vm_core: Weak<VmCore>,
    worker_slot: Option<usize>,
    idle_timeout: Option<Duration>,
) {
    let mut rng = (worker_slot.unwrap_or(97) as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);

    loop {
        let Some(first_task) = rt.ready.wait_for_worker_task(worker_slot, &mut rng, idle_timeout) else {
            return;
        };
        let Some(core) = vm_core.upgrade() else {
            return;
        };
        let Some(module) = core.runtime().module.clone() else {
            rt.ready.publish(Some(first_task));
            return;
        };

        // Keep one warm VmContext across busy bursts and brief idle gaps (GC-parked),
        // then detach and release Arc<VmCore> when truly idle or when the last user context leaves.
        let _attached = AttachedWorkerGuard::enter(&rt.worker_pool);
        let worker_ctx = crate::vm::VmContext::new_with_core(core);
        let _heap = crate::gc::ambient::HeapGuard::enter(worker_ctx.heap());
        worker_ctx.exec().set_scheduler_worker_id(worker_slot);
        worker_ctx.exec().set_pool_worker(true);
        let _driver = DriverScopeGuard::enter(worker_ctx.exec());

        let mut current = Some(first_task);
        loop {
            while let Some(tid) = current {
                if crate::exec::stack_guard::is_fatal(&worker_ctx) {
                    current = None;
                    break;
                }
                crate::threads::safepoint::check_safepoint(&worker_ctx);
                rt.poll_timers();
                let _ = rt.drain_fired_callbacks(&worker_ctx, module.as_ref());
                let _ = rt.run_task_quantum(&worker_ctx, module.as_ref(), tid);
                rt.publish_local_excess(worker_ctx.exec());
                current = rt.ready.next_with_rng(worker_ctx.exec(), &mut rng);
            }
            if crate::exec::stack_guard::is_fatal(&worker_ctx) {
                break;
            }
            // Brief spin to absorb micro-gaps between tasks without paying park/unpark cost,
            // while polling safepoints so STW GC never waits on a spinning worker.
            for i in 0..18 {
                crate::threads::safepoint::check_safepoint(&worker_ctx);
                if i < 16 {
                    std::hint::spin_loop();
                } else {
                    std::thread::yield_now();
                }
                if let Some(tid) = rt.ready.next_with_rng(worker_ctx.exec(), &mut rng) {
                    current = Some(tid);
                    break;
                }
            }
            if current.is_some() {
                continue;
            }
            // Keep VmContext warm across short idle gaps while GC-parked.
            worker_ctx.exec().set_scheduler_idle_park(true);
            let park = crate::threads::safepoint::NativeParkGuard::enter(&worker_ctx);
            let next_tid = rt.ready.wait_for_worker_warm(
                worker_slot,
                &mut rng,
                WARM_CONTEXT_GRACE,
                || {
                    worker_ctx.core().threads().registered_context_count()
                        <= rt.total_attached_workers()
                },
            );
            drop(park);
            worker_ctx.exec().set_scheduler_idle_park(false);
            match next_tid {
                Some(tid) => current = Some(tid),
                None => break,
            }
        }
        rt.flush_thread_ready(worker_ctx.exec());
        if worker_ctx.exec().try_exit_worker_blocking() {
            rt.worker_pool.on_worker_blocking_exit();
        }
        worker_ctx.exec().set_pool_worker(false);
        worker_ctx.exec().set_scheduler_worker_id(None);
    }
}
