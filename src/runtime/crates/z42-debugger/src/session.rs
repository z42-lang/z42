//! Per-VM breakpoint configuration and stop delivery.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::ThreadId;
use std::time::Duration;
use z42::components::bridge::{
    install_debugger_backend, DebugStopReason, DebugThread, DebuggerBackend, DebuggerController,
    DebuggerStop, StepMode, VmContext,
};
use z42::exec::stack::FrameSnapshot;
use z42_zpkg::debug::LineEntry;

struct Stop {
    pending: PendingStop,
    session: Arc<Session>,
}

struct PendingStop {
    id: u64,
    thread: DebugThread,
    reason: DebugStopReason,
    stack: Vec<FrameSnapshot>,
}

impl DebuggerStop for Stop {
    fn stack(&self) -> &[FrameSnapshot] {
        &self.pending.stack
    }

    fn reason(&self) -> DebugStopReason {
        self.pending.reason
    }

    fn arm_step(&mut self, mode: StepMode) {
        let mut state = self.session.state.lock().unwrap();
        if state.paused.contains(&self.pending.id) {
            state.steps.insert(
                self.pending.thread.id,
                StepPlan {
                    mode,
                    depth: self.pending.thread.depth,
                },
            );
        }
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        self.session
            .state
            .lock()
            .unwrap()
            .paused
            .remove(&self.pending.id);
        self.session.changed.notify_all();
    }
}

/// The tool's connection to one VM. Dropping it releases every stopped mutator.
struct Controller(Arc<Session>);

impl DebuggerController for Controller {
    fn request_pause(&self) {
        self.0.pause_requested.store(true, Ordering::Release);
    }

    /// Replace the breakpoints for one symbol file. An empty set clears it.
    fn set_breakpoints(&self, file: String, lines: Vec<u32>) {
        let lines: BTreeSet<_> = lines.into_iter().filter(|&line| line != 0).collect();
        let mut state = self.0.state.lock().unwrap();
        if lines.is_empty() {
            state.breakpoints.remove(&file);
        } else {
            state.breakpoints.insert(file, lines);
        }
    }

    /// Receive the next stop, waiting up to the supplied timeout.
    fn wait_for_stop(&self, timeout: Duration) -> Option<Box<dyn DebuggerStop>> {
        let state = self.0.state.lock().unwrap();
        let (mut state, _) = self
            .0
            .changed
            .wait_timeout_while(state, timeout, |state| state.pending.is_empty())
            .unwrap();
        Some(Box::new(Stop {
            pending: state.pending.pop_front()?,
            session: Arc::clone(&self.0),
        }))
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        self.0.enabled.store(false, Ordering::Release);
        self.0.pause_requested.store(false, Ordering::Release);
        state.breakpoints.clear();
        state.steps.clear();
        state.pending.clear();
        state.paused.clear();
        self.0.changed.notify_all();
    }
}

#[derive(Default)]
struct Session {
    enabled: AtomicBool,
    pause_requested: AtomicBool,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    opened: bool,
    breakpoints: BTreeMap<String, BTreeSet<u32>>,
    steps: HashMap<ThreadId, StepPlan>,
    pending: VecDeque<PendingStop>,
    paused: BTreeSet<u64>,
    next_stop: u64,
}

struct StepPlan {
    mode: StepMode,
    depth: usize,
}

impl StepPlan {
    fn stops_at(&self, depth: usize) -> bool {
        match self.mode {
            StepMode::Into => true,
            StepMode::Over => depth <= self.depth,
            StepMode::Out => depth < self.depth,
        }
    }
}

struct Backend(Arc<Session>);

impl DebuggerBackend for Backend {
    fn open_session(&self) -> Option<Box<dyn DebuggerController>> {
        let mut state = self.0.state.lock().unwrap();
        if state.opened {
            return None;
        }
        state.opened = true;
        self.0.enabled.store(true, Ordering::Release);
        Some(Box::new(Controller(Arc::clone(&self.0))))
    }

    fn is_enabled(&self) -> bool {
        self.0.enabled.load(Ordering::Acquire)
    }

    fn stop_reason(
        &self,
        thread: DebugThread,
        table: &[LineEntry],
        block: u32,
        instruction: u32,
    ) -> Option<DebugStopReason> {
        if self.0.pause_requested.load(Ordering::Acquire)
            && self.0.pause_requested.swap(false, Ordering::AcqRel)
        {
            return Some(DebugStopReason::Pause);
        }
        let end = table.partition_point(|entry| (entry.block, entry.instr) <= (block, instruction));
        let index = end.checked_sub(1)?;
        let entry = &table[index];
        if entry.line == 0
            || (entry.block, entry.instr) != (block, instruction)
            || !crate::starts_line(table, index)
        {
            return None;
        }
        let file = entry.file.as_deref()?;
        let state = self.0.state.lock().unwrap();
        if state
            .breakpoints
            .get(file)
            .is_some_and(|lines| lines.contains(&entry.line))
        {
            return Some(DebugStopReason::Breakpoint);
        }
        state
            .steps
            .get(&thread.id)
            .filter(|plan| plan.stops_at(thread.depth))
            .map(|_| DebugStopReason::Step)
    }

    fn stopped(&self, thread: DebugThread, reason: DebugStopReason, stack: Vec<FrameSnapshot>) {
        let mut state = self.0.state.lock().unwrap();
        // The tool may have disconnected since the probe elected to stop.
        if !self.is_enabled() {
            return;
        }
        state.steps.remove(&thread.id);
        let id = state.next_stop;
        state.next_stop += 1;
        state.paused.insert(id);
        state.pending.push_back(PendingStop {
            id,
            thread,
            reason,
            stack,
        });
        self.0.changed.notify_all();
        drop(
            self.0
                .changed
                .wait_while(state, |state| state.paused.contains(&id))
                .unwrap(),
        );
    }

    fn execution_finished(&self, thread: ThreadId) {
        self.0.state.lock().unwrap().steps.remove(&thread);
    }
}

pub(super) unsafe fn install(ctx: &VmContext) -> anyhow::Result<()> {
    unsafe { install_debugger_backend(ctx, Box::new(Backend(Arc::new(Session::default())))) }
}
