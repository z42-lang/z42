//! Execution-owned shared VM state; concrete backends are selected by the facade.
use rustc_hash::FxHashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::engine::EngineRegistry;

/// Keep small batches contiguous and only index IDs after a promotion burst.
#[derive(Default)]
struct PendingPlans {
    entries: Vec<(usize, u64)>,
    ids: FxHashSet<u64>,
}

impl PendingPlans {
    const LINEAR_LIMIT: usize = 32;

    fn insert(&mut self, addr: usize, id: u64) -> bool {
        if self.entries.len() < Self::LINEAR_LIMIT {
            if self.entries.iter().any(|&(_, existing)| existing == id) {
                return false;
            }
        } else {
            if self.ids.is_empty() {
                self.ids.extend(self.entries.iter().map(|&(_, id)| id));
            }
            if !self.ids.insert(id) {
                return false;
            }
        }
        self.entries.push((addr, id));
        true
    }

    fn collect(&mut self, active: &[usize], ready: &mut Vec<u64>) {
        let len = self.entries.len();
        if active.len() < len / 2 {
            ready.reserve_exact(len);
        }
        if active.is_empty() {
            ready.extend(self.entries.drain(..).map(|(_, id)| id));
        } else {
            // The stack walk can report duplicate addresses in any order.
            let live = (self.entries.len() >= Self::LINEAR_LIMIT
                && active.len() >= Self::LINEAR_LIMIT)
                .then(|| active.iter().copied().collect::<FxHashSet<_>>());
            self.entries.retain(|&(addr, id)| {
                if live
                    .as_ref()
                    .map_or_else(|| active.contains(&addr), |set| set.contains(&addr))
                {
                    return true;
                }
                ready.push(id);
                false
            });
        }
        // Rebuild lazily if fewer IDs survived than were removed.
        if self.entries.len() < Self::LINEAR_LIMIT || self.entries.len() < ready.len() {
            self.ids = FxHashSet::default();
        } else if !self.ids.is_empty() {
            for id in ready {
                self.ids.remove(id);
            }
            if self.entries.len() < self.ids.capacity() / 4 {
                self.ids.shrink_to_fit();
            }
        }
        if self.entries.capacity() > Self::LINEAR_LIMIT
            && self.entries.len() < self.entries.capacity() / 4
        {
            self.entries.shrink_to_fit();
        }
    }
}

pub(crate) struct ExecState {
    pub stack_alloc: super::call::stack_alloc::StackAllocPolicy,
    pub builtins: &'static [super::call::builtin_abi::BuiltinDesc],
    /// Reports a native module call to whoever observes this VM; bound by the composition root.
    pub native_call_entered: super::call::builtin_dispatch::NativeCallObserver,
    #[cfg(feature = "debugger-hooks")]
    pub debugger: std::sync::OnceLock<Box<dyn super::engine::DebuggerBackend>>,
    pub engines: EngineRegistry,
    #[cfg(feature = "interp")]
    pub task_runtime: std::sync::Arc<crate::tasks::TaskRuntime>,
    pub io_reactor: std::sync::Arc<crate::tasks::io_reactor::IoReactor>,
    /// Lock-free gate so GC pauses with no pending tiered reclaims pay a single relaxed load.
    has_pending_plan_reclaim: AtomicBool,
    /// `(func_addr, ir_id)` pairs promoted to native code whose baseline bytecode `Program`
    /// may be reclaimed on the next GC pause where `func_addr` has zero active frames.
    pending_plan_reclaim: parking_lot::Mutex<PendingPlans>,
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
            task_runtime: std::sync::Arc::new(crate::tasks::TaskRuntime::new()),
            io_reactor: std::sync::Arc::new(crate::tasks::io_reactor::IoReactor::new()),
            has_pending_plan_reclaim: AtomicBool::new(false),
            pending_plan_reclaim: parking_lot::Mutex::default(),
            reclaimed_plan_count: AtomicU64::new(0),
        }
    }

    pub(crate) fn enqueue_plan_reclaim(&self, func_addr: usize, ir_id: u64) {
        let mut q = self.pending_plan_reclaim.lock();
        if q.insert(func_addr, ir_id) {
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
        let mut ready = Vec::new();
        {
            let mut q = self.pending_plan_reclaim.lock();
            if q.entries.is_empty() {
                self.has_pending_plan_reclaim
                    .store(false, Ordering::Release);
                return 0;
            }
            q.collect(active_funcs, &mut ready);
            self.has_pending_plan_reclaim
                .store(!q.entries.is_empty(), Ordering::Release);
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
        self.pending_plan_reclaim.lock().entries.len()
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod state_tests;
