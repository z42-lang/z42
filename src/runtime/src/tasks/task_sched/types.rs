//! Core data structures for `TaskRuntime`: sharded maps, `TaskRecord`,
//! and two-phase single-winner `WaitSlot`.
//!
//! GC Invariant: None of these structs ever store a raw `Value` or `ObjRef`. All managed
//! references (`Task` object, pending `Continuation`, initial callable arguments)
//! are stored in `Heap`'s pinned root table and referenced here solely
//! by integer `RootHandle`s.

use crate::gc::RootHandle;
use crate::object::TaskCompletions;
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use std::sync::{
    atomic::{AtomicU64, AtomicU8, Ordering},
    Arc,
};

pub(crate) const SHARD_COUNT: usize = 64;

/// Managed `Std.Threading.TaskStatus` discriminant values:
/// `Created = 0, Queued = 1, Executing = 2, Suspended = 3, Succeeded = 4, Canceled = 5, Faulted = 6`.
pub(crate) const TASK_CREATED: u8 = 0;
pub(crate) const TASK_QUEUED: u8 = 1;
pub(crate) const TASK_EXECUTING: u8 = 2;
pub(crate) const TASK_SUSPENDED: u8 = 3;
pub(crate) const TASK_COMPLETED: u8 = 4;
pub(crate) const TASK_CANCELED: u8 = 5;
pub(crate) const TASK_FAULTED: u8 = 6;

/// Negative `Task._id` sentinels for allocation-free / registry-free pre-settled tasks.
pub(crate) const PRESETTLED_SUCCEEDED_ID: u64 = (-1i64) as u64;
pub(crate) const PRESETTLED_CANCELED_ID: u64 = (-2i64) as u64;
pub(crate) const PRESETTLED_FAULTED_ID: u64 = (-3i64) as u64;

#[inline]
pub(crate) fn presettled_status(id: u64) -> Option<u8> {
    match id {
        PRESETTLED_SUCCEEDED_ID => Some(TASK_COMPLETED),
        PRESETTLED_CANCELED_ID => Some(TASK_CANCELED),
        PRESETTLED_FAULTED_ID => Some(TASK_FAULTED),
        _ => None,
    }
}

#[inline]
pub(crate) fn is_terminal_status(status: u8) -> bool {
    matches!(status, TASK_COMPLETED | TASK_CANCELED | TASK_FAULTED)
}

/// `WaitSlot` single-winner arbitration codes (`0` = still waiting).
pub(crate) const WAIT_WAITING: u8 = 0;
pub(crate) const WAIT_READY: u8 = 1;
pub(crate) const WAIT_CANCELED: u8 = 2;
pub(crate) const WAIT_TIMEOUT: u8 = 3;

/// Two-phase park state preventing resume before stack unwind completes.
pub(super) const PARK_UNWINDING: u8 = 0;
pub(super) const PARK_PARKED: u8 = 1;
pub(super) const PARK_WOKEN_BEFORE_PARK: u8 = 2;

#[repr(align(64))]
struct TableShard<V>(Mutex<FxHashMap<u64, V>>);

/// 64-way cache-line-aligned sharded concurrent table keyed by `u64` IDs.
pub(crate) struct ShardedTable<V> {
    shards: Box<[TableShard<V>; SHARD_COUNT]>,
}

impl<V> Default for ShardedTable<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V> ShardedTable<V> {
    /// Exit diagnostics only. Never copy IDs or block a worker. A busy shard
    /// invalidates the whole gauge, and separate shards may reflect different times.
    pub(crate) fn diagnostic_len(&self) -> Option<usize> {
        let mut total = 0;
        for shard in self.shards.iter() {
            total += shard.0.try_lock()?.len();
        }
        Some(total)
    }

    pub(crate) fn new() -> Self {
        let shards = std::array::from_fn(|_| TableShard(Mutex::new(FxHashMap::default())));
        Self {
            shards: Box::new(shards),
        }
    }

    #[inline]
    fn shard_index(id: u64) -> usize {
        ((id.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 58) as usize
    }

    #[inline]
    pub(crate) fn insert(&self, id: u64, value: V) -> Option<V> {
        self.shards[Self::shard_index(id)].0.lock().insert(id, value)
    }

    #[inline]
    pub(crate) fn remove(&self, id: u64) -> Option<V> {
        self.shards[Self::shard_index(id)].0.lock().remove(&id)
    }

    #[inline]
    pub(crate) fn with<R>(&self, id: u64, f: impl FnOnce(&V) -> R) -> Option<R> {
        let guard = self.shards[Self::shard_index(id)].0.lock();
        guard.get(&id).map(f)
    }

    #[inline]
    pub(crate) fn with_mut<R>(&self, id: u64, f: impl FnOnce(&mut V) -> R) -> Option<R> {
        let mut guard = self.shards[Self::shard_index(id)].0.lock();
        guard.get_mut(&id).map(f)
    }

    pub(crate) fn remove_if(&self, id: u64, predicate: impl FnOnce(&mut V) -> bool) -> Option<V> {
        let mut guard = self.shards[Self::shard_index(id)].0.lock();
        if predicate(guard.get_mut(&id)?) {
            guard.remove(&id)
        } else {
            None
        }
    }

    /// Copy scalar debugger data under one shard lock at a time. No heap
    /// access, serialization or cross-shard consistency is required here.
    #[cfg(all(feature = "cli", feature = "debugger-hooks", not(target_arch = "wasm32")))]
    pub(super) fn debug_rows<T>(&self, limit: usize, copy: impl Fn(u64, &V) -> T) -> (Vec<T>, bool) {
        let mut rows = Vec::new();
        for shard in self.shards.iter() {
            let guard = shard.0.lock();
            for (&id, value) in guard.iter() {
                if rows.len() == limit {
                    return (rows, true);
                }
                rows.push(copy(id, value));
            }
        }
        (rows, false)
    }

    pub(crate) fn collect_ids(&self, mut pred: impl FnMut(&V) -> bool) -> Vec<u64> {
        let mut out = Vec::new();
        for shard in self.shards.iter() {
            let guard = shard.0.lock();
            for (&id, v) in guard.iter() {
                if pred(v) {
                    out.push(id);
                }
            }
        }
        out
    }
}

/// Execution payload for the next quantum of a queued or parked task.
pub(crate) enum TaskEntry {
    /// Currently running on a worker, or already in a terminal state.
    None,
    /// Newly spawned task waiting for its first quantum (`Queued Start`).
    InitialCallable {
        fn_id: u32,
        /// Optional pinned frozen `Array` holding `[arg0, arg1, ...]` (e.g. closure env or
        /// snapshotted direct-call arguments).
        args_root: Option<RootHandle>,
    },
    /// Suspended task holding a pinned `Continuation` head; `wait_slot_id == 0` for `Yield()`.
    Continuation {
        cont_root: RootHandle,
        wait_slot_id: u64,
        cancel_shielded: bool,
    },
    /// External `TaskPromise<T>` (never scheduled onto ready queue).
    Promise,
    /// Native timer-backed `Task.Delay(ms)` settled directly by the timer thread without a worker quantum.
    DelayTimer {
        timer_id: u64,
    },
}

/// Per-task runtime record (`TaskId >= 1`).
pub(crate) struct TaskRecord {
    pub(crate) scope_id: u64,
    /// The root of this task's cancellation subtree. Bind keeps it as an ancestor.
    pub(crate) cancel_node_id: u64,
    pub(crate) active_cancel_node_id: u64,
    pub(crate) deadline_ns: i64,
    pub(crate) status: u8,
    /// Zero until terminal status is published.
    pub(crate) completion_order: u64,
    pub(crate) detached: bool,
    pub(crate) exception_observed: bool,
    pub(crate) handle_collected: bool,
    pub(crate) cancel_requested: bool,
    /// Set by the single completer that won the race to settle this task. The result /
    /// exception field is written *after* the claim and *before* `status` turns terminal,
    /// so no observer can see a terminal status with a not-yet-written result.
    pub(crate) completing: bool,
    /// Pins the managed `Std.Threading.Task` instance while active so detached tasks and
    /// background promises remain rooted until completion.
    pub(crate) task_obj_root: Option<RootHandle>,
    pub(crate) entry: TaskEntry,
    /// `(wait_slot_id, hint)` subscribers waiting for this task to reach a terminal state.
    pub(crate) waiters: SmallVec<[(u64, u32); 2]>,
    pub(super) streams: Vec<(std::sync::Weak<TaskCompletions>, usize)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitMode {
    AnySettled,
    AnySuccess,
    AllSuccess,
    AllSettled,
}

impl WaitMode {
    pub(super) fn selects(self, status: u8) -> bool {
        is_terminal_status(status) && match self {
            Self::AnySettled => true,
            Self::AnySuccess => status == TASK_COMPLETED,
            Self::AllSuccess => status != TASK_COMPLETED,
            Self::AllSettled => false,
        }
    }
}

pub(crate) struct WaitGroup {
    pub(super) targets: Vec<u64>,
    pub(super) mode: WaitMode,
    pub(super) remaining: std::sync::atomic::AtomicUsize,
}

impl WaitGroup {
    pub(super) fn new(targets: Vec<u64>, mode: WaitMode) -> Arc<Self> {
        let remaining = std::sync::atomic::AtomicUsize::new(targets.len() + 1);
        Arc::new(Self { targets, mode, remaining })
    }
}

/// What a `WaitSlot` is waiting on, used on resumption to construct the `StepInput`.
#[derive(Clone)]
pub(crate) enum WaitKind {
    /// `__await_task(task)` (`rethrow = true`) or `__task_wait_single_settled(task)` (`rethrow = false`).
    SingleTask {
        target_task_id: u64,
        rethrow: bool,
    },
    Group(Arc<WaitGroup>),
    Each(Arc<TaskCompletions>),
    /// `Task.Delay(ms)` suspension: returns `Null` on `WAIT_READY`, throws on cancel/timeout.
    Delay,
    /// `TaskScope.Dispose()` join barrier: returns `Null` when `active_children == 0`.
    ScopeJoin,
    /// `Selector.Wait()` suspension: returns `1` on signal/task completion, `0` on selector timer, throws on cancel/ambient timeout.
    SignalWait {
        _waker: Arc<dyn crate::object::MonitorWaker>,
        task_targets: SmallVec<[u64; 2]>,
    },
    /// Task-aware `Monitor` async enter/wait suspension: returns `ready_value` on wake, `false` on
    /// per-wait timeout (`hint == 1`), throws on ambient cancel/timeout.
    MonitorWait {
        _waker: Arc<dyn crate::object::MonitorWaker>,
        ready_value: bool,
    },
    /// `IoReactor` readiness suspension: returns `1` on ready, `0` on closed (`WAIT_READY`, `hint == 1`),
    /// `-1` on per-operation timeout (`WAIT_TIMEOUT`, `hint == 1`), throws on ambient cancel/timeout.
    IoWait { _waker: Arc<dyn crate::tasks::io_reactor::IoTaskWaker> },
}

/// Single-winner arbitration slot shared across primary completion, cancellation, and deadlines.
///
/// `winner_word` packs `((hint as u64) << 8) | (winner as u64)` (`0` = `WAIT_WAITING`), so
/// both the winning reason (`WAIT_READY | WAIT_CANCELED | WAIT_TIMEOUT`) and the `u32` hint
/// (e.g. winning branch index in `WhenAny` or selector timeout vs ambient timeout) commit
/// atomically in one `compare_exchange`.
pub(crate) struct WaitSlot {
    pub(super) waiter_task_id: u64,
    winner_word: AtomicU64,
    pub(super) park_state: AtomicU8,
    pub(crate) kind: WaitKind,
    pub(crate) cancel_node_id: u64,
    /// Retains the task or task array consumed by this suspended wait.
    pub(super) target_root: Option<RootHandle>,
    /// Up to 2 cancellable timer IDs attached to this wait (primary delay/select timer + ambient deadline).
    timer_ids: [AtomicU64; 2],
}

impl WaitSlot {
    pub(crate) fn new(
        waiter_task_id: u64,
        kind: WaitKind,
        cancel_node_id: u64,
    ) -> Self {
        Self {
            waiter_task_id,
            winner_word: AtomicU64::new(0),
            park_state: AtomicU8::new(PARK_UNWINDING),
            kind,
            cancel_node_id,
            target_root: None,
            timer_ids: [AtomicU64::new(0), AtomicU64::new(0)],
        }
    }

    /// Record a timer ID attached to this wait slot so retirement cancels it in O(log N).
    /// Returns `false` if the wait has already settled or no slot was free.
    #[inline]
    pub(crate) fn attach_timer(&self, timer_id: u64) -> bool {
        if timer_id == 0 || self.winner_word.load(Ordering::Acquire) != 0 {
            return false;
        }
        for cell in &self.timer_ids {
            if cell
                .compare_exchange(0, timer_id, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                if self.winner_word.load(Ordering::Acquire) != 0 {
                    return cell
                        .compare_exchange(timer_id, 0, Ordering::AcqRel, Ordering::Acquire)
                        .is_err();
                }
                return true;
            }
        }
        false
    }

    /// Detach all attached timer IDs once when retiring the slot.
    #[inline]
    pub(crate) fn take_timers(&self) -> [u64; 2] {
        [
            self.timer_ids[0].swap(0, Ordering::AcqRel),
            self.timer_ids[1].swap(0, Ordering::AcqRel),
        ]
    }

    /// Attempt to claim this `WaitSlot` as the sole winner. Returns `true` iff this call won.
    #[inline]
    pub(crate) fn try_win(&self, winner: u8, hint: u32) -> bool {
        debug_assert!(winner != WAIT_WAITING);
        let packed = ((hint as u64) << 8) | (winner as u64);
        self.winner_word
            .compare_exchange(0, packed, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Read `(winner, hint)`; `winner == WAIT_WAITING` (`0`) if nobody has won yet.
    #[inline]
    pub(crate) fn outcome(&self) -> (u8, u32) {
        let w = self.winner_word.load(Ordering::Acquire);
        ((w & 0xFF) as u8, (w >> 8) as u32)
    }
}

#[inline]
pub(super) fn min_nonzero_deadline(a: i64, b: i64) -> i64 {
    match (a > 0, b > 0) {
        (true, true) => a.min(b),
        (true, false) => a,
        (false, true) => b,
        (false, false) => 0,
    }
}
