//! Execution-owned shared VM state; concrete backends are selected by the facade.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::engine::EngineRegistry;

pub(crate) struct ExecState {
    pub stack_alloc: super::call::stack_alloc::StackAllocPolicy,
    pub builtins: &'static [super::call::builtin_abi::BuiltinDesc],
    /// Reports a native module call to whoever observes this VM; bound by the composition root.
    pub native_call_entered: super::call::builtin_dispatch::NativeCallObserver,
    #[cfg(feature = "debugger-hooks")]
    pub debugger: std::sync::OnceLock<Box<dyn super::engine::DebuggerBackend>>,
    pub engines: EngineRegistry,
    #[cfg(feature = "interp")]
    pub task_runtime: std::sync::Arc<crate::tasks::task_sched::TaskRuntime>,
    pub io_reactor: std::sync::Arc<crate::tasks::io_reactor::IoReactor>,
    /// Lock-free gate so GC pauses with no pending tiered reclaims pay a single relaxed load.
    has_pending_plan_reclaim: AtomicBool,
    /// `(func_addr, ir_id)` pairs promoted to native code whose baseline bytecode `Program`
    /// may be reclaimed on the next GC pause where `func_addr` has zero active frames.
    pending_plan_reclaim: parking_lot::Mutex<Vec<(usize, u64)>>,
    reclaimed_plan_count: AtomicU64,
}

impl ExecState {
    pub(crate) fn new(
        engines: EngineRegistry,
        builtins: &'static [super::call::builtin_abi::BuiltinDesc],
        stack_alloc: super::call::stack_alloc::StackAllocPolicy,
        native_call_entered: super::call::builtin_dispatch::NativeCallObserver,
    ) -> Self {
        Self {
            engines,
            builtins,
            stack_alloc,
            native_call_entered,
            #[cfg(feature = "debugger-hooks")]
            debugger: std::sync::OnceLock::new(),
            #[cfg(feature = "interp")]
            task_runtime: std::sync::Arc::new(crate::tasks::task_sched::TaskRuntime::new()),
            io_reactor: std::sync::Arc::new(crate::tasks::io_reactor::IoReactor::new()),
            has_pending_plan_reclaim: AtomicBool::new(false),
            pending_plan_reclaim: parking_lot::Mutex::new(Vec::new()),
            reclaimed_plan_count: AtomicU64::new(0),
        }
    }

    pub(crate) fn enqueue_plan_reclaim(&self, func_addr: usize, ir_id: u64) {
        let mut q = self.pending_plan_reclaim.lock();
        if !q.iter().any(|&(_, id)| id == ir_id) {
            q.push((func_addr, ir_id));
            self.has_pending_plan_reclaim.store(true, Ordering::Release);
        }
    }

    #[inline(always)]
    pub(crate) fn has_pending_plan_reclaim(&self) -> bool {
        self.has_pending_plan_reclaim.load(Ordering::Relaxed)
    }

    /// Reclaim prepared baseline programs for pending promoted functions not present in
    /// `active_funcs`. Entries still active on any thread stack are retained for the next pause.
    pub(crate) fn reclaim_inactive_plans(&self, active_funcs: &[usize]) -> usize {
        let mut ready: Vec<u64> = Vec::new();
        {
            let mut q = self.pending_plan_reclaim.lock();
            if q.is_empty() {
                self.has_pending_plan_reclaim.store(false, Ordering::Release);
                return 0;
            }
            let mut kept = Vec::new();
            for (func_addr, ir_id) in q.drain(..) {
                if active_funcs.contains(&func_addr) {
                    kept.push((func_addr, ir_id));
                } else {
                    ready.push(ir_id);
                }
            }
            *q = kept;
            self.has_pending_plan_reclaim
                .store(!q.is_empty(), Ordering::Release);
        }
        if ready.is_empty() {
            return 0;
        }
        let reclaimed = self.engines.reclaim_baseline_plans(&ready);
        if reclaimed > 0 {
            self.reclaimed_plan_count
                .fetch_add(reclaimed as u64, Ordering::Relaxed);
        }
        reclaimed
    }

    #[cfg(test)]
    pub(crate) fn reclaimed_plan_count(&self) -> u64 {
        self.reclaimed_plan_count.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn pending_plan_reclaim_len(&self) -> usize {
        self.pending_plan_reclaim.lock().len()
    }
}
