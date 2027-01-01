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
mod tests {
    use crate::vm::VmContext;

    #[test]
    fn plan_reclaim_rebuilds_dedup_index_after_most_entries_leave() {
        let mut pending = super::PendingPlans::default();
        let live: Vec<_> = (1..=super::PendingPlans::LINEAR_LIMIT).collect();
        for id in 1..=live.len() * 4 {
            assert!(pending.insert(id, id as u64));
        }
        let mut ready = Vec::new();
        pending.collect(&live, &mut ready);
        assert_eq!(ready.len(), live.len() * 3);
        assert_eq!(pending.ids.capacity(), 0);
        assert!(!pending.insert(0, 1));
        assert!(pending.insert(0, ready[0]));
        assert_eq!(pending.ids.len(), live.len() + 1);
    }

    #[test]
    fn plan_reclaim_keeps_first_address_and_defers_only_active_ids() {
        let vm = VmContext::new();
        let exec = vm.core().exec();
        assert!(!exec.has_pending_plan_reclaim());
        for id in 1..=4096 {
            exec.enqueue_plan_reclaim(id * 16, id as u64);
            exec.enqueue_plan_reclaim(0, id as u64);
        }
        assert_eq!(exec.pending_plan_reclaim_len(), 4096);
        let mut active: Vec<_> = (1..=4096).rev().step_by(2).map(|i| i * 16).collect();
        active.push(32);
        exec.reclaim_inactive_plans(&active);
        assert!(exec.has_pending_plan_reclaim());
        assert_eq!(exec.pending_plan_reclaim_len(), 2048);
        exec.enqueue_plan_reclaim(0, 2);
        exec.enqueue_plan_reclaim(32, 1);
        exec.reclaim_inactive_plans(&[32]);
        assert_eq!(exec.pending_plan_reclaim_len(), 2);
        {
            let pending = exec.pending_plan_reclaim.lock();
            assert_eq!(pending.ids.capacity(), 0);
            assert!(pending.entries.capacity() <= super::PendingPlans::LINEAR_LIMIT);
        }
        exec.reclaim_inactive_plans(&[]);
        assert!(!exec.has_pending_plan_reclaim());
        assert_eq!(exec.pending_plan_reclaim_len(), 0);
    }

    #[test]
    #[ignore = "run optimized with --ignored --nocapture"]
    fn vm_cost_plan_reclaim() {
        let vm = VmContext::new();
        let exec = vm.core().exec();
        // No backend programs are installed. Measure queue work per batch.
        for (count, live, rounds) in [
            (1, 0, 10000),
            (8, 4, 3000),
            (64, 32, 500),
            (4096, 0, 1),
            (4096, 1, 1),
            (4096, 2048, 1),
            (4096, 4096, 1),
        ] {
            let active: Vec<_> = (1..=live).rev().map(|i| i * 16).collect();
            let mut enqueue = 0;
            let mut scan = 0;
            for _ in 0..rounds {
                let start = std::time::Instant::now();
                for id in 1..=count {
                    exec.enqueue_plan_reclaim(id * 16, id as u64);
                    exec.enqueue_plan_reclaim(id * 16, id as u64);
                }
                enqueue += start.elapsed().as_nanos();
                let start = std::time::Instant::now();
                exec.reclaim_inactive_plans(&active);
                scan += start.elapsed().as_nanos();
                assert_eq!(exec.pending_plan_reclaim_len(), live);
                if live != 0 {
                    exec.reclaim_inactive_plans(&[]);
                }
            }
            println!(
                "queue_{count}_{live} {} {}",
                enqueue / rounds,
                scan / rounds
            );
        }
    }
}
