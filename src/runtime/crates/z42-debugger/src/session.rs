//! Per-VM breakpoint configuration and stop delivery.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use z42::components::bridge::{
    install_debugger_backend, DebuggerBackend, DebuggerController, DebuggerStop, VmContext,
};
use z42::exec::stack::FrameSnapshot;
use z42_zpkg::debug::LineEntry;

/// A breakpoint stop. Consuming it resumes just the mutator that reported it.
struct Stop {
    id: u64,
    stack: Vec<FrameSnapshot>,
    session: Arc<Session>,
}

impl DebuggerStop for Stop {
    fn stack(&self) -> &[FrameSnapshot] {
        &self.stack
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        self.session.state.lock().unwrap().paused.remove(&self.id);
        self.session.changed.notify_all();
    }
}

/// The tool's connection to one VM. Dropping it releases every stopped mutator.
struct Controller(Arc<Session>);

impl DebuggerController for Controller {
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
        let (id, stack) = state.pending.pop_front()?;
        Some(Box::new(Stop {
            id,
            stack,
            session: Arc::clone(&self.0),
        }))
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        self.0.enabled.store(false, Ordering::Release);
        state.breakpoints.clear();
        state.pending.clear();
        state.paused.clear();
        self.0.changed.notify_all();
    }
}

#[derive(Default)]
struct Session {
    enabled: AtomicBool,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    opened: bool,
    breakpoints: BTreeMap<String, BTreeSet<u32>>,
    pending: VecDeque<(u64, Vec<FrameSnapshot>)>,
    paused: BTreeSet<u64>,
    next_stop: u64,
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

    fn should_stop(&self, table: &[LineEntry], block: u32, instruction: u32) -> bool {
        let end = table.partition_point(|entry| (entry.block, entry.instr) <= (block, instruction));
        let Some(index) = end.checked_sub(1) else {
            return false;
        };
        let entry = &table[index];
        if (entry.block, entry.instr) != (block, instruction) || !crate::starts_line(table, index) {
            return false;
        }
        let Some(file) = entry.file.as_deref() else {
            return false;
        };
        self.0
            .state
            .lock()
            .unwrap()
            .breakpoints
            .get(file)
            .is_some_and(|lines| lines.contains(&entry.line))
    }

    fn stopped(&self, stack: Vec<FrameSnapshot>) {
        let mut state = self.0.state.lock().unwrap();
        // The tool may have disconnected since the probe elected to stop.
        if state.breakpoints.is_empty() {
            return;
        }
        let id = state.next_stop;
        state.next_stop += 1;
        state.paused.insert(id);
        state.pending.push_back((id, stack));
        self.0.changed.notify_all();
        drop(
            self.0
                .changed
                .wait_while(state, |state| state.paused.contains(&id))
                .unwrap(),
        );
    }
}

pub(super) unsafe fn install(ctx: &VmContext) -> anyhow::Result<()> {
    unsafe { install_debugger_backend(ctx, Box::new(Backend(Arc::new(Session::default())))) }
}
