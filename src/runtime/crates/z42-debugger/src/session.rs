//! Per-VM breakpoint configuration and stop delivery over pure C ABI.

use core::ffi::c_void;
use core::ptr;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;
use z42_abi::component::{
    DebugSnapshotDropFn, DebugSnapshotHandle, DebugSourceLine, DebugStepModeCode,
    DebugStopReasonCode, DebugThreadInfo, DebugThreadVisitor, DebuggerBackendHandle,
    DebuggerControllerHandle, DebuggerStopHandle,
};

struct OpaqueSnapshot {
    ptr: DebugSnapshotHandle,
    drop_fn: DebugSnapshotDropFn,
}

// SAFETY: Core guarantees snapshots hold only owned Send data and `drop_fn`
// may be invoked from any thread.
unsafe impl Send for OpaqueSnapshot {}
unsafe impl Sync for OpaqueSnapshot {}

impl Drop for OpaqueSnapshot {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.drop_fn)(self.ptr) };
        }
    }
}

struct PendingStop {
    id: u64,
    thread: DebugThreadInfo,
    reason: u32,
    snapshot: OpaqueSnapshot,
}

struct Stop {
    pending: PendingStop,
    session: Arc<Session>,
}

impl Drop for Stop {
    fn drop(&mut self) {
        let mut state = self.session.lock_state();
        if !self.session.pause_all_requested.load(Ordering::Relaxed)
            && state.paused.get(&self.pending.thread.thread_id) == Some(&self.pending.id)
        {
            state.paused.remove(&self.pending.thread.thread_id);
            self.session.changed.notify_all();
        }
    }
}

/// The tool's connection to one VM. Dropping it releases every stopped mutator.
struct Controller(Arc<Session>);

impl Drop for Controller {
    fn drop(&mut self) {
        let mut state = self.0.lock_state();
        self.0.enabled.store(false, Ordering::Release);
        state.breakpoints.clear();
        state.threads.clear();
        self.0.clear_stops(&mut state);
    }
}

#[derive(Default)]
struct Session {
    enabled: AtomicBool,
    pause_all_requested: AtomicBool,
    pause_requested: AtomicBool,
    thread_pause_requested: AtomicBool,
    state: Mutex<State>,
    changed: Condvar,
}

impl Session {
    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // Pause-all and paused entries change together under the state lock.
    fn clear_stops(&self, state: &mut State) {
        self.pause_all_requested.store(false, Ordering::Release);
        self.pause_requested.store(false, Ordering::Release);
        self.thread_pause_requested.store(false, Ordering::Release);
        state.thread_pauses.clear();
        state.steps.clear();
        state.pending.clear();
        state.paused.clear();
        self.changed.notify_all();
    }
}

#[derive(Default)]
struct State {
    opened: bool,
    breakpoints: BTreeMap<String, BTreeSet<u32>>,
    threads: BTreeSet<u64>,
    thread_pauses: BTreeSet<u64>,
    steps: BTreeMap<u64, StepPlan>,
    pending: VecDeque<PendingStop>,
    paused: BTreeMap<u64, u64>,
    next_stop: u64,
}

impl State {
    fn all_threads_paused(&self) -> bool {
        self.threads
            .iter()
            .all(|thread| self.paused.contains_key(thread))
    }
}

#[derive(Clone, Copy)]
enum StepMode {
    Into,
    Over,
    Out,
}

impl StepMode {
    fn from_code(code: u32) -> Option<Self> {
        if code == DebugStepModeCode::Into as u32 {
            Some(Self::Into)
        } else if code == DebugStepModeCode::Over as u32 {
            Some(Self::Over)
        } else if code == DebugStepModeCode::Out as u32 {
            Some(Self::Out)
        } else {
            None
        }
    }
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

impl Backend {
    fn take_thread_pause(&self, thread: u64) -> bool {
        if !self.0.thread_pause_requested.load(Ordering::Acquire) {
            return false;
        }
        let mut state = self.0.lock_state();
        let requested = state.thread_pauses.remove(&thread);
        self.0
            .thread_pause_requested
            .store(!state.thread_pauses.is_empty(), Ordering::Release);
        requested
    }
}

pub(super) unsafe extern "C" fn create_backend() -> DebuggerBackendHandle {
    Box::into_raw(Box::new(Backend(Arc::new(Session::default())))).cast()
}

pub(super) unsafe extern "C" fn destroy_backend(backend: DebuggerBackendHandle) {
    if !backend.is_null() {
        drop(unsafe { Box::from_raw(backend.cast::<Backend>()) });
    }
}

pub(super) unsafe extern "C" fn open_session(
    backend: DebuggerBackendHandle,
) -> DebuggerControllerHandle {
    if backend.is_null() {
        return ptr::null_mut();
    }
    let backend = unsafe { &*backend.cast::<Backend>() };
    let mut state = backend.0.lock_state();
    if state.opened {
        return ptr::null_mut();
    }
    state.opened = true;
    backend.0.enabled.store(true, Ordering::Release);
    Box::into_raw(Box::new(Controller(Arc::clone(&backend.0)))).cast()
}

pub(super) unsafe extern "C" fn is_enabled(backend: DebuggerBackendHandle) -> u8 {
    if backend.is_null() {
        return 0;
    }
    let backend = unsafe { &*backend.cast::<Backend>() };
    u8::from(backend.0.enabled.load(Ordering::Acquire))
}

pub(super) unsafe extern "C" fn stop_reason(
    backend: DebuggerBackendHandle,
    thread: DebugThreadInfo,
    source_line: DebugSourceLine,
) -> u32 {
    if backend.is_null() {
        return DebugStopReasonCode::None as u32;
    }
    let backend = unsafe { &*backend.cast::<Backend>() };
    if backend.0.pause_all_requested.load(Ordering::Acquire) {
        return DebugStopReasonCode::PauseAll as u32;
    }
    if backend.take_thread_pause(thread.thread_id)
        || (backend.0.pause_requested.load(Ordering::Acquire)
            && backend.0.pause_requested.swap(false, Ordering::AcqRel))
    {
        return DebugStopReasonCode::Pause as u32;
    }
    if source_line.line == 0 || source_line.file_ptr.is_null() {
        return DebugStopReasonCode::None as u32;
    }
    let file_bytes = unsafe { core::slice::from_raw_parts(source_line.file_ptr, source_line.file_len) };
    let Ok(file) = core::str::from_utf8(file_bytes) else {
        return DebugStopReasonCode::None as u32;
    };
    let state = backend.0.lock_state();
    if state
        .breakpoints
        .get(file)
        .is_some_and(|lines| lines.contains(&source_line.line))
    {
        return DebugStopReasonCode::Breakpoint as u32;
    }
    if state
        .steps
        .get(&thread.thread_id)
        .is_some_and(|plan| plan.stops_at(thread.depth))
    {
        return DebugStopReasonCode::Step as u32;
    }
    DebugStopReasonCode::None as u32
}

pub(super) unsafe extern "C" fn stopped(
    backend: DebuggerBackendHandle,
    thread: DebugThreadInfo,
    reason: u32,
    snapshot: DebugSnapshotHandle,
    drop_snapshot: DebugSnapshotDropFn,
) {
    let snapshot = OpaqueSnapshot {
        ptr: snapshot,
        drop_fn: drop_snapshot,
    };
    if backend.is_null() {
        return;
    }
    let backend = unsafe { &*backend.cast::<Backend>() };
    let mut state = backend.0.lock_state();
    // The tool may have disconnected since the probe elected to stop.
    if !backend.0.enabled.load(Ordering::Acquire) {
        return;
    }
    // A bulk resume can cancel a pause between the probe and parking.
    if reason == DebugStopReasonCode::PauseAll as u32
        && !backend.0.pause_all_requested.load(Ordering::Relaxed)
    {
        return;
    }
    state.steps.remove(&thread.thread_id);
    let id = state.next_stop;
    state.next_stop += 1;
    state.paused.insert(thread.thread_id, id);
    state.pending.push_back(PendingStop {
        id,
        thread,
        reason,
        snapshot,
    });
    backend.0.changed.notify_all();
    let _guard = backend
        .0
        .changed
        .wait_while(state, |state| state.paused.get(&thread.thread_id) == Some(&id))
        .unwrap_or_else(|e| e.into_inner());
}

pub(super) unsafe extern "C" fn execution_started(
    backend: DebuggerBackendHandle,
    thread_id: u64,
) {
    if backend.is_null() {
        return;
    }
    let backend = unsafe { &*backend.cast::<Backend>() };
    let mut state = backend.0.lock_state();
    if backend.0.enabled.load(Ordering::Acquire) {
        state.threads.insert(thread_id);
    }
}

pub(super) unsafe extern "C" fn execution_finished(
    backend: DebuggerBackendHandle,
    thread_id: u64,
) {
    if backend.is_null() {
        return;
    }
    let backend = unsafe { &*backend.cast::<Backend>() };
    let mut state = backend.0.lock_state();
    state.steps.remove(&thread_id);
    state.threads.remove(&thread_id);
    state.thread_pauses.remove(&thread_id);
    backend
        .0
        .thread_pause_requested
        .store(!state.thread_pauses.is_empty(), Ordering::Release);
    backend.0.changed.notify_all();
}

pub(super) unsafe extern "C" fn controller_destroy(controller: DebuggerControllerHandle) {
    if !controller.is_null() {
        drop(unsafe { Box::from_raw(controller.cast::<Controller>()) });
    }
}

pub(super) unsafe extern "C" fn controller_set_breakpoints(
    controller: DebuggerControllerHandle,
    file_ptr: *const u8,
    file_len: usize,
    lines_ptr: *const u32,
    lines_len: usize,
) {
    if controller.is_null() || (file_len > 0 && file_ptr.is_null()) {
        return;
    }
    let file_bytes = if file_len == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(file_ptr, file_len) }
    };
    let Ok(file) = core::str::from_utf8(file_bytes) else {
        return;
    };
    let lines_slice = if lines_len == 0 || lines_ptr.is_null() {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(lines_ptr, lines_len) }
    };
    let lines: BTreeSet<_> = lines_slice.iter().copied().filter(|&line| line != 0).collect();
    let controller = unsafe { &*controller.cast::<Controller>() };
    let mut state = controller.0.lock_state();
    if lines.is_empty() {
        state.breakpoints.remove(file);
    } else {
        state.breakpoints.insert(file.to_owned(), lines);
    }
}

pub(super) unsafe extern "C" fn controller_request_pause(controller: DebuggerControllerHandle) {
    if controller.is_null() {
        return;
    }
    let controller = unsafe { &*controller.cast::<Controller>() };
    controller.0.pause_requested.store(true, Ordering::Release);
}

pub(super) unsafe extern "C" fn controller_request_pause_all(controller: DebuggerControllerHandle) {
    if controller.is_null() {
        return;
    }
    let controller = unsafe { &*controller.cast::<Controller>() };
    let _state = controller.0.lock_state();
    controller
        .0
        .pause_all_requested
        .store(true, Ordering::Release);
}

pub(super) unsafe extern "C" fn controller_wait_until_all_paused(
    controller: DebuggerControllerHandle,
    timeout_ns: u64,
) -> u8 {
    if controller.is_null() {
        return 0;
    }
    let controller = unsafe { &*controller.cast::<Controller>() };
    let state = controller.0.lock_state();
    let requested = || controller.0.pause_all_requested.load(Ordering::Relaxed);
    let (state, _) = controller
        .0
        .changed
        .wait_timeout_while(state, Duration::from_nanos(timeout_ns), |state| {
            requested() && !state.all_threads_paused()
        })
        .unwrap_or_else(|e| e.into_inner());
    u8::from(requested() && state.all_threads_paused())
}

pub(super) unsafe extern "C" fn controller_resume_all(controller: DebuggerControllerHandle) {
    if controller.is_null() {
        return;
    }
    let controller = unsafe { &*controller.cast::<Controller>() };
    let mut state = controller.0.lock_state();
    controller.0.clear_stops(&mut state);
}

pub(super) unsafe extern "C" fn controller_threads(
    controller: DebuggerControllerHandle,
    visitor: DebugThreadVisitor,
    visitor_ctx: *mut c_void,
) {
    if controller.is_null() {
        return;
    }
    let controller = unsafe { &*controller.cast::<Controller>() };
    let threads: Vec<u64> = controller.0.lock_state().threads.iter().copied().collect();
    for thread_id in threads {
        unsafe { visitor(visitor_ctx, thread_id) };
    }
}

pub(super) unsafe extern "C" fn controller_request_thread_pause(
    controller: DebuggerControllerHandle,
    thread_id: u64,
) -> u8 {
    if controller.is_null() {
        return 0;
    }
    let controller = unsafe { &*controller.cast::<Controller>() };
    let mut state = controller.0.lock_state();
    if !state.threads.contains(&thread_id) {
        return 0;
    }
    state.thread_pauses.insert(thread_id);
    controller
        .0
        .thread_pause_requested
        .store(true, Ordering::Release);
    1
}

pub(super) unsafe extern "C" fn controller_wait_for_stop(
    controller: DebuggerControllerHandle,
    timeout_ns: u64,
) -> DebuggerStopHandle {
    if controller.is_null() {
        return ptr::null_mut();
    }
    let controller = unsafe { &*controller.cast::<Controller>() };
    let state = controller.0.lock_state();
    let (mut state, _) = controller
        .0
        .changed
        .wait_timeout_while(state, Duration::from_nanos(timeout_ns), |state| {
            state.pending.is_empty()
        })
        .unwrap_or_else(|e| e.into_inner());
    let Some(pending) = state.pending.pop_front() else {
        return ptr::null_mut();
    };
    Box::into_raw(Box::new(Stop {
        pending,
        session: Arc::clone(&controller.0),
    }))
    .cast()
}

pub(super) unsafe extern "C" fn stop_destroy(stop: DebuggerStopHandle) {
    if !stop.is_null() {
        drop(unsafe { Box::from_raw(stop.cast::<Stop>()) });
    }
}

pub(super) unsafe extern "C" fn stop_snapshot(stop: DebuggerStopHandle) -> DebugSnapshotHandle {
    if stop.is_null() {
        return ptr::null_mut();
    }
    let stop = unsafe { &*stop.cast::<Stop>() };
    stop.pending.snapshot.ptr
}

pub(super) unsafe extern "C" fn stop_reason_get(stop: DebuggerStopHandle) -> u32 {
    if stop.is_null() {
        return DebugStopReasonCode::None as u32;
    }
    let stop = unsafe { &*stop.cast::<Stop>() };
    stop.pending.reason
}

pub(super) unsafe extern "C" fn stop_thread_id(stop: DebuggerStopHandle) -> u64 {
    if stop.is_null() {
        return 0;
    }
    let stop = unsafe { &*stop.cast::<Stop>() };
    stop.pending.thread.thread_id
}

pub(super) unsafe extern "C" fn stop_arm_step(stop: DebuggerStopHandle, mode: u32) {
    if stop.is_null() {
        return;
    }
    let Some(mode) = StepMode::from_code(mode) else {
        return;
    };
    let stop = unsafe { &*stop.cast::<Stop>() };
    let mut state = stop.session.lock_state();
    if !stop.session.pause_all_requested.load(Ordering::Relaxed)
        && state.paused.get(&stop.pending.thread.thread_id) == Some(&stop.pending.id)
    {
        state.steps.insert(
            stop.pending.thread.thread_id,
            StepPlan {
                mode,
                depth: stop.pending.thread.depth,
            },
        );
    }
}
