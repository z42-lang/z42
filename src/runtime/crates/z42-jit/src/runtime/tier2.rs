//! Background Tier-2 optimizing compiler worker (`opt_level = "speed"`).
//!
//! Tier 1 compiles functions synchronously on demand with `opt_level = "none"` for minimal
//! first-touch latency. Once a compiled function accumulates enough hotness samples, the
//! mutator lowers a read-only [`AbiLoweredIr`] snapshot without holding any compiler lock and
//! enqueues a [`Tier2Job`] onto a bounded non-blocking queue. A single per-VM background worker
//! thread compiles the function with `opt_level = "speed"` and atomically upgrades its
//! [`FnCodeSlot`] and bound direct-call IC slots.

use core::ffi::c_void;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, TryLockError};
use std::thread::JoinHandle;

use z42_rs::engine::ir::IrCompilerConfig;
use z42_rs::engine::layout::{HelperSymbol, VmLayout};
use z42_rs::engine::services::AbiLoweredIr;

use crate::compiler::LazyCompiler;
use z42_rs::engine::native::frame::FnCodeSlot;
use z42_rs::engine::native::helpers;

use super::services::ServiceBundle;
use super::state::{JitRuntime, JitSlot};

const MAX_QUEUE_LEN: usize = 64;

pub(crate) const TIER2_IDLE: u8 = 0;
pub(crate) const TIER2_QUEUED: u8 = 1;
pub(crate) const TIER2_DONE: u8 = 2;

pub(crate) struct Tier2Job {
    pub(crate) code_slot: Arc<FnCodeSlot>,
    pub(crate) func: z42_abi::types::FuncHandle,
    pub(crate) slot_state: *const AtomicU8,
    pub(crate) lowered: AbiLoweredIr,
}

// SAFETY: `AbiLoweredIr` borrows immutable slices owned by `VmCore` (`Function::lowered_ir`) or
// an owned `Box<LoweredFunction>` handle freed via `drop_lowered_ir`; `slot_state` points into
// `JitRuntime::slots` which outlives the worker thread because `JitRuntime::drop` calls
// `Tier2Worker::shutdown` (joining the worker thread) before any `JitRuntime` field drops.
unsafe impl Send for Tier2Job {}

struct SendSymbols(Vec<HelperSymbol>);
// SAFETY: `HelperSymbol` carries static ASCII symbol names and `'static` function/service pointers.
unsafe impl Send for SendSymbols {}

struct SharedQueue {
    state: Mutex<QueueState>,
    cv: Condvar,
    drop_lowered_ir: unsafe extern "C" fn(*mut c_void),
    set_jit_gc_root_mask: unsafe extern "C" fn(z42_abi::types::FuncHandle, u64, u64),
    tier0_pool: Arc<crate::baseline::Tier0CodePool>,
    completed: AtomicUsize,
}

struct QueueState {
    jobs: VecDeque<Tier2Job>,
    closed: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum EnqueueError {
    Busy,
    FullOrClosed,
}

impl JitSlot {
    fn defer_tier2(&self, reason: EnqueueError) {
        // Retry transient contention on the next sample. A full queue
        // still imposes a full hotness window of backoff.
        if reason == EnqueueError::FullOrClosed {
            self.tier2_hotness.store(0, Ordering::Relaxed);
        }
        self.tier2_state.store(TIER2_IDLE, Ordering::Release);
    }
}

impl SharedQueue {
    #[inline]
    fn free_lowered(&self, handle: *mut c_void) {
        if !handle.is_null() {
            unsafe { (self.drop_lowered_ir)(handle) };
        }
    }
}

pub(crate) struct Tier2Worker {
    queue: Arc<SharedQueue>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl Tier2Worker {
    pub(crate) fn spawn(
        services: &ServiceBundle,
        layout: VmLayout,
        config: IrCompilerConfig,
        tier0_pool: Arc<crate::baseline::Tier0CodePool>,
    ) -> Option<Self> {
        let symbols = SendSymbols(helpers::helper_symbols::<JitRuntime>(services));
        let queue = Arc::new(SharedQueue {
            state: Mutex::new(QueueState {
                jobs: VecDeque::with_capacity(16),
                closed: false,
            }),
            cv: Condvar::new(),
            drop_lowered_ir: services.dispatch.drop_lowered_ir,
            set_jit_gc_root_mask: services.frame.set_jit_gc_root_mask,
            tier0_pool,
            completed: AtomicUsize::new(0),
        });
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<bool>(1);
        let worker_queue = Arc::clone(&queue);
        let join_handle = std::thread::Builder::new()
            .name("z42-jit-tier2".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                let symbols = symbols;
                let Ok(mut compiler) =
                    LazyCompiler::setup_with_opt_level(layout, &symbols.0, config, "speed")
                else {
                    let _ = init_tx.send(false);
                    return;
                };
                let _ = init_tx.send(true);
                worker_loop(&mut compiler, &worker_queue);
            })
            .ok()?;
        match init_rx.recv() {
            Ok(true) => Some(Self {
                queue,
                handle: Mutex::new(Some(join_handle)),
            }),
            _ => {
                let _ = join_handle.join();
                None
            }
        }
    }

    /// Never wait on the queue from a mutator. Failed submissions retain no IR.
    fn try_enqueue(&self, job: Tier2Job) -> Result<(), EnqueueError> {
        let mut guard = match self.queue.state.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.queue.free_lowered(job.lowered.handle);
                return Err(EnqueueError::Busy);
            }
        };
        if guard.closed || guard.jobs.len() >= MAX_QUEUE_LEN {
            let handle = job.lowered.handle;
            drop(guard);
            self.queue.free_lowered(handle);
            return Err(EnqueueError::FullOrClosed);
        }
        guard.jobs.push_back(job);
        drop(guard);
        self.queue.cv.notify_one();
        Ok(())
    }

    #[cfg(feature = "test-hooks")]
    pub(crate) fn completed_count(&self) -> usize {
        self.queue.completed.load(Ordering::Acquire)
    }

    /// Signal shutdown, drain uncompiled jobs, and join the background thread so its
    /// `LazyCompiler` RX mappings are only released during `JitRuntime::drop` after all
    /// VM execution has stopped.
    pub(crate) fn shutdown(&self) {
        let drained: Vec<Tier2Job> = {
            let mut guard = match self.queue.state.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            guard.closed = true;
            guard.jobs.drain(..).collect()
        };
        self.queue.cv.notify_all();
        for job in drained {
            self.queue.free_lowered(job.lowered.handle);
        }
        let join_opt = match self.handle.lock() {
            Ok(mut g) => g.take(),
            Err(p) => p.into_inner().take(),
        };
        if let Some(h) = join_opt {
            let _ = h.join();
        }
    }
}

impl Drop for Tier2Worker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(compiler: &mut LazyCompiler, queue: &SharedQueue) {
    let mut dirty_scratch = false;
    loop {
        let job = {
            let mut guard = match queue.state.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            loop {
                if guard.closed {
                    return;
                }
                if let Some(next) = guard.jobs.pop_front() {
                    break next;
                }
                if dirty_scratch {
                    drop(guard);
                    compiler.trim_scratch();
                    dirty_scratch = false;
                    guard = match queue.state.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    continue;
                }
                guard = match queue.cv.wait(guard) {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
            }
        };
        let res = compiler.compile_fn_with_mask(&job.lowered.ir, None);
        dirty_scratch = true;
        queue.free_lowered(job.lowered.handle);
        match res {
            Ok((rx_ptr, gc_root_mask)) if !rx_ptr.is_null() => {
                // Publish Tier 2's tight selective-nulling GC root mask BEFORE exposing the
                // Tier 2 code pointer: the mask still covers every slot that can ever hold a
                // GC reference in either Tier 0 or Tier 2, and prevents GC from visiting
                // uninitialized non-GC RegSlab slots left by Tier 2's selective prologue.
                if !job.func.is_null() {
                    unsafe {
                        (queue.set_jit_gc_root_mask)(job.func, gc_root_mask[0], gc_root_mask[1]);
                    }
                }
                if let Some(slab_id) = unsafe { job.code_slot.upgrade_tier2(rx_ptr) } {
                    queue
                        .tier0_pool
                        .release(crate::baseline::Tier0CodeHandle::from_slab_id(slab_id));
                }
                if !job.slot_state.is_null() {
                    unsafe { (*job.slot_state).store(TIER2_DONE, Ordering::Release) };
                }
                queue.completed.fetch_add(1, Ordering::Release);
            }
            _ => {
                if !job.slot_state.is_null() {
                    unsafe { (*job.slot_state).store(TIER2_DONE, Ordering::Release) };
                }
            }
        }
    }
}

impl super::state::JitRuntime {
    #[inline]
    pub(crate) fn note_tier2_hotness(
        &self,
        ctx: z42_abi::types::ThreadHandle,
        id: usize,
        weight: u32,
    ) {
        let thr = self.tier2_threshold.load(Ordering::Relaxed);
        if thr == 0 {
            return;
        }
        let Some(slot) = self.slots.get(id) else {
            return;
        };
        if slot.tier2_state.load(Ordering::Relaxed) != TIER2_IDLE {
            return;
        }
        let Some(entry) = slot.entry.get() else {
            return;
        };
        if entry.tier() >= 2 || entry.is_rejected() {
            return;
        }
        let hot = slot
            .tier2_hotness
            .fetch_add(weight, Ordering::Relaxed)
            .saturating_add(weight);
        if hot >= thr {
            self.enqueue_tier2_slow(ctx, id);
        }
    }

    #[cold]
    #[inline(never)]
    fn enqueue_tier2_slow(&self, ctx: z42_abi::types::ThreadHandle, id: usize) {
        use z42_abi::component::ComponentStatus;
        use z42_rs::engine::ir::IrFunction;

        let Some(slot) = self.slots.get(id) else {
            return;
        };
        let Some(entry) = slot.entry.get() else {
            return;
        };
        if entry.tier() >= 2 || entry.is_rejected() {
            return;
        }
        if slot
            .tier2_state
            .compare_exchange(TIER2_IDLE, TIER2_QUEUED, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let worker = self.tier2.get_or_init(|| {
            Tier2Worker::spawn(
                &self.services,
                self.services.layout,
                self.compiler_cfg,
                Arc::clone(&self.tier0_pool),
            )
        });
        let Some(worker) = worker.as_ref() else {
            slot.tier2_state.store(TIER2_DONE, Ordering::Release);
            return;
        };
        let mut lowered = AbiLoweredIr {
            handle: core::ptr::null_mut(),
            ir: IrFunction::EMPTY,
        };
        let st = unsafe {
            (self.services.dispatch.lower_for_jit)(ctx, self.module, entry.func, &mut lowered)
        };
        if st != ComponentStatus::OK {
            if !lowered.handle.is_null() {
                unsafe { (self.services.dispatch.drop_lowered_ir)(lowered.handle) };
            }
            slot.tier2_state.store(TIER2_DONE, Ordering::Release);
            return;
        }
        let job = Tier2Job {
            code_slot: Arc::clone(&entry.code),
            func: entry.func,
            slot_state: &slot.tier2_state as *const AtomicU8,
            lowered,
        };
        if let Err(reason) = worker.try_enqueue(job) {
            slot.defer_tier2(reason);
        }
    }

    /// Sample the top active activation frame on a safepoint slow path and credit Tier-2 hotness
    /// without adding profiling instructions to generated machine code.
    pub(crate) unsafe fn sample_tier2_at_safepoint(&self, ctx: z42_abi::types::ThreadHandle) {
        if self.tier2_threshold.load(Ordering::Relaxed) == 0 {
            return;
        }
        let fs = unsafe { self.services.frame_stack_ptr(ctx) };
        if fs.is_null() {
            return;
        }
        let h = unsafe { &*fs };
        let len = h.len;
        if len == 0 || h.ptr.is_null() {
            return;
        }
        let top_func = unsafe { (*h.ptr.add(len - 1)).func };
        if !top_func.is_null() {
            if let Some(id) = self.id_of_func(ctx, top_func) {
                self.note_tier2_hotness(ctx, id, 8);
            }
        }
    }

    /// Attempt on-stack replacement from an active Tier 0 loop back-edge into a Cranelift
    /// OSR entry for `(top_func, target_block)` reusing `frame` in-place.
    ///
    /// Returns `Some(status)` (`0` ok, `1` thrown, `2` suspend, `4` internal) when OSR ran
    /// the remainder of the activation to completion, or `None` to continue in Tier 0.
    pub(crate) unsafe fn try_tier0_osr(
        &self,
        frame: *mut z42_rs::engine::layout::NativeFrame,
        ctx: z42_abi::types::ThreadHandle,
        target_block: usize,
    ) -> Option<u8> {
        if frame.is_null() {
            return None;
        }
        let fs = unsafe { self.services.frame_stack_ptr(ctx) };
        if fs.is_null() {
            return None;
        }
        let h = unsafe { &*fs };
        if h.len == 0 || h.ptr.is_null() {
            return None;
        }
        let top_func = unsafe { (*h.ptr.add(h.len - 1)).func };
        if top_func.is_null() {
            return None;
        }
        let id = self.id_of_func(ctx, top_func)?;
        let slot = self.slots.get(id)?;
        // Core just reloaded the per-thread countdown. This is a sample, not
        // an exact back-edge count: entries and other loops share the timer.
        // SAFETY: the live context and aligned AtomicU32 offset are the same
        // pair used by both Tier 0 emitters. A forced poll can shorten it.
        let countdown = unsafe {
            &*ctx.cast::<u8>()
                .offset(self.services.layout.vm_safepoint_skip_offset as isize)
                .cast::<std::sync::atomic::AtomicU32>()
        };
        let stride = countdown.load(Ordering::Relaxed).max(1);
        // Once hot, keep retrying without wrapping the counter or writing it again.
        let previous = slot.tier0_osr_hits.try_update(
            Ordering::Relaxed, Ordering::Relaxed, |hits| {
                (hits < self.osr_threshold).then(|| hits.saturating_add(stride))
            },
        );
        if matches!(previous, Ok(hits) if hits.saturating_add(stride) < self.osr_threshold) {
            return None;
        }
        let osr_entry = self.resolve_osr_entry(ctx, id, target_block)?;
        let code_fn: z42_rs::engine::native::frame::JitFn =
            unsafe { core::mem::transmute(osr_entry.code_ptr()) };
        Some(unsafe { code_fn(frame, ctx) })
    }
}

/// Sentinel returned by [`jit_tier0_osr_safepoint`] when execution should continue in Tier 0.
pub(crate) const TIER0_OSR_CONTINUE: u8 = 0xFF;

/// Tier 0 loop back-edge safepoint slow path with in-place OSR promotion.
///
/// Runs the standard safepoint check and Tier 2 hotness sampling, then attempts OSR into
/// a Cranelift OSR entry for `target_block`. Returns [`TIER0_OSR_CONTINUE`] (`0xFF`) to
/// stay in Tier 0, or a final JIT status (`0`/`1`/`2`/`4`) when OSR completed the frame.
pub(crate) unsafe extern "C" fn jit_tier0_osr_safepoint(
    frame: *mut z42_rs::engine::layout::NativeFrame,
    ctx: z42_abi::types::ThreadHandle,
    pc: u32,
    target_block: u32,
) -> u8 {
    let rt = unsafe { crate::runtime::services::jit_rt(ctx) };
    {
        let _pc = unsafe { z42_rs::engine::native::frame::TopPcGuard::new(&rt.services, ctx, pc) };
        unsafe { (rt.services.frame.check_safepoint_slow)(ctx) };
        unsafe { rt.sample_tier2_at_safepoint(ctx) };
    }
    unsafe { rt.try_tier0_osr(frame, ctx, target_block as usize) }.unwrap_or(TIER0_OSR_CONTINUE)
}

#[cfg(test)]
#[path = "tier2_tests.rs"]
mod tier2_tests;
