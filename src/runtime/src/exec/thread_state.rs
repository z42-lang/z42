//! Execution state owned by one running context, independent of concrete engines.
use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::sync::{Arc, atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering}};
use parking_lot::Mutex;
use crate::object::{ArrayMode, ElemKind, ObjRef, PinnedViewData, RefKind, StructArrayElem, Value};
use super::call::struct_arena::{StructArena, StructSlotMut, StructSlotRef};
use super::call::transient_arena::{StructView, TransientArena, TransientPayload};

/// Owner-thread mutable cell read by other threads only while the owner is parked
/// (GC stop-the-world pause), mirroring [`super::call::frame_stack::FrameStack`].
///
/// Zero locks and zero atomic RMWs in release builds; debug builds catch accidental
/// reentrant `&mut` aliasing on the owner thread.
struct OwnerCell<T> {
    value: UnsafeCell<T>,
    #[cfg(debug_assertions)]
    mut_borrowed: AtomicBool,
}

// SAFETY: owner thread has exclusive mutability; other threads read only through
// `scan_parked` while the owner is parked inside a GC stop-the-world pause.
unsafe impl<T: Send> Sync for OwnerCell<T> {}

impl<T> OwnerCell<T> {
    #[inline]
    fn new(value: T) -> Self {
        Self {
            value: UnsafeCell::new(value),
            #[cfg(debug_assertions)]
            mut_borrowed: AtomicBool::new(false),
        }
    }

    #[inline(always)]
    fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        #[cfg(debug_assertions)]
        debug_assert!(
            !self.mut_borrowed.load(Ordering::Relaxed),
            "reentrant shared access to OwnerCell while mutably borrowed"
        );
        // SAFETY: owner-thread access; shared borrow is scoped to `f`.
        f(unsafe { &*self.value.get() })
    }

    #[inline(always)]
    fn with_mut<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        #[cfg(debug_assertions)]
        {
            struct Reset<'a>(&'a AtomicBool);
            impl Drop for Reset<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Relaxed);
                }
            }
            let was_borrowed = self.mut_borrowed.swap(true, Ordering::Relaxed);
            debug_assert!(!was_borrowed, "reentrant mutable access to OwnerCell");
            let _reset = Reset(&self.mut_borrowed);
            // SAFETY: owner-thread access; exclusive borrow is scoped to `f`.
            return f(unsafe { &mut *self.value.get() });
        }
        #[cfg(not(debug_assertions))]
        // SAFETY: owner-thread access; exclusive borrow is scoped to `f`.
        f(unsafe { &mut *self.value.get() })
    }

    /// Read from another thread while the owner is parked inside a GC pause.
    ///
    /// # Safety
    /// Caller is the owner thread, or the owner stays parked for the duration of `f`.
    #[inline(always)]
    unsafe fn scan_parked<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        // SAFETY: caller's parked-owner contract.
        f(unsafe { &*self.value.get() })
    }
}

/// GC-rooted async continuation unwind/resume state for one OS thread.
struct AsyncSuspendState {
    /// GC-rooted `(head, tail)` continuation chain while an async suspension unwinds.
    cont: Mutex<Option<(ObjRef, ObjRef)>>,
    /// GC-rooted stack of `(parent_cont_head, split_frame_depth)` while resuming async frames.
    active_parents: Mutex<Vec<(Option<ObjRef>, usize)>>,
}

impl AsyncSuspendState {
    fn new() -> Self {
        Self {
            cont: Mutex::new(None),
            active_parents: Mutex::new(Vec::new()),
        }
    }
}

/// LIFO frame-scoped linear bump arenas; owner-thread lock-free, scanned while parked.
struct FrameArenas {
    stack: OwnerCell<super::call::stack_alloc::StackArena>,
    structs: OwnerCell<StructArena>,
    transient: OwnerCell<TransientArena>,
}

impl FrameArenas {
    fn new() -> Self {
        Self {
            stack: OwnerCell::new(Default::default()),
            structs: OwnerCell::new(Default::default()),
            transient: OwnerCell::new(Default::default()),
        }
    }
}

/// Per-thread cooperative scheduler, cancellation, and ambient task-local state.
struct TaskSchedState {
    /// True while executing inside an uninterruptible cancellation shield (`using` async Dispose).
    cancel_shield: AtomicBool,
    /// Strictly non-nested `TaskId` (`0` outside scheduler task quantum).
    current_task: AtomicU64,
    /// Pool worker index (`usize::MAX` for non-pool threads such as main or user threads).
    scheduler_worker_id: AtomicUsize,
    /// Active scheduler driver nesting depth (`> 0` while driving `TaskRuntime`).
    scheduler_driver_depth: AtomicUsize,
    /// Nesting depth of synchronous callback boundaries that forbid task suspension.
    no_suspend_depth: AtomicU32,
    private_assembly: AtomicU32,
    /// True while parked inside the scheduler's own idle wait (not user blocking native code).
    scheduler_idle_park: AtomicBool,
    /// Lock-free single-element LIFO handoff slot (`0` = empty) for zero-contention local scheduling.
    local_runnext: AtomicU64,
    /// Worker-local Queued Start deque (used in single-threaded / wasm mode or test fixtures).
    local_ready_queue: Mutex<VecDeque<u64>>,
    local_ready_count: AtomicUsize,
    ready_turn: AtomicUsize,
    cooperative_turn: AtomicUsize,
    /// GC-rooted `TaskLocalSnap` when `TaskLocal<T>` is used outside a scheduled `Task`.
    ambient_task_locals: Mutex<Value>,
    /// Monotonic deadline (`ns`, `0` = none) when `Task.Timeout` is used outside a scheduled `Task`.
    ambient_deadline_ns: AtomicI64,
    /// Active `CancelNodeId` (`0` = none) when `Cancellation` is used outside a scheduled `Task`.
    ambient_cancel_node: AtomicU64,
    /// Owner-thread batched `TaskRuntime` ID cache (`[sched_id_next, sched_id_end)`).
    sched_id_rt_uid: AtomicU64,
    sched_id_next: AtomicU64,
    sched_id_end: AtomicU64,
    /// Synchronous cancellation callbacks triggered by this thread, drained locally before Cancel() returns.
    sync_fired_callbacks: Mutex<VecDeque<i64>>,
}

impl TaskSchedState {
    fn new() -> Self {
        Self {
            cancel_shield: AtomicBool::new(false),
            current_task: AtomicU64::new(0),
            scheduler_worker_id: AtomicUsize::new(usize::MAX),
            scheduler_driver_depth: AtomicUsize::new(0),
            no_suspend_depth: AtomicU32::new(0),
            private_assembly: AtomicU32::new(0),
            scheduler_idle_park: AtomicBool::new(false),
            local_runnext: AtomicU64::new(0),
            ready_turn: AtomicUsize::new(0),
            cooperative_turn: AtomicUsize::new(0),
            local_ready_queue: Mutex::new(VecDeque::new()),
            local_ready_count: AtomicUsize::new(0),
            ambient_task_locals: Mutex::new(Value::Null),
            ambient_deadline_ns: AtomicI64::new(0),
            ambient_cancel_node: AtomicU64::new(0),
            sched_id_rt_uid: AtomicU64::new(0),
            sched_id_next: AtomicU64::new(0),
            sched_id_end: AtomicU64::new(0),
            sync_fired_callbacks: Mutex::new(VecDeque::new()),
        }
    }
}

pub struct ThreadExecState {
    /// GC-rooted handoff across a JIT error boundary (owner-thread; scanned while parked).
    pending_exception: OwnerCell<Option<Value>>,
    /// GC-rooted LIFO values held by live [`ScopedRoot`] guards (owner-thread; scanned while parked).
    scoped_roots: OwnerCell<Vec<Value>>,
    async_state: AsyncSuspendState,
    /// Owner-thread only; other threads read only after the owner is parked.
    call_stack: super::call::frame_stack::FrameStack,
    /// Installed at the bottom push and restored after the last pop.
    engine_guards: super::call::engine_guards::EngineGuards,
    arenas: FrameArenas,
    /// Backing chunks for the per-thread contiguous virtual register slab (`jit_head.reg_slab`).
    reg_slab_state: OwnerCell<RegSlabState>,
    /// Owner-thread source; zero is reserved for a frame that has taken no id.
    next_frame_id: AtomicU32,
    sched: TaskSchedState,
    /// Active module override when invoking on a bare `VmContext::new()` with no entry module.
    active_module_override: std::sync::atomic::AtomicPtr<crate::metadata::Module>,
    jit_head: JitHead,
}

impl ThreadExecState {
    pub(crate) const STACK_LIMIT_OFFSET: usize = std::mem::offset_of!(Self, jit_head.stack_limit);
    pub(crate) const CCTORS_OFFSET: usize = std::mem::offset_of!(Self, jit_head.cctors);
    pub(crate) const ASYNC_PENDING_OFFSET: usize = std::mem::offset_of!(Self, jit_head.async_pending);
    pub(crate) const OPTIMIZING_ENGINE_OFFSET: usize = std::mem::offset_of!(Self, jit_head.optimizing_engine);
    pub(crate) const REG_SLAB_OFFSET: usize = std::mem::offset_of!(Self, jit_head.reg_slab);
    pub(crate) const FRAME_STACK_OFFSET: usize =
        std::mem::offset_of!(Self, call_stack) + super::call::frame_stack::FrameStack::HEAD_OFFSET;

    #[inline(always)]
    pub(crate) fn active_module_override(&self) -> Option<&crate::metadata::Module> {
        let ptr = self.active_module_override.load(Ordering::Relaxed);
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { &*ptr })
        }
    }

    #[inline(always)]
    pub(crate) fn swap_active_module_override(
        &self,
        module: *const crate::metadata::Module,
    ) -> *mut crate::metadata::Module {
        self.active_module_override.swap(module.cast_mut(), Ordering::Relaxed)
    }

    pub(super) fn install_stack_limit(&self) {
        self.jit_head.stack_limit.store(super::stack_guard::limit(), Ordering::Relaxed);
    }

    #[cfg(all(test, feature = "jit"))]
    pub(super) fn stack_limit_for_test(&self) -> usize {
        self.jit_head.stack_limit.load(Ordering::Relaxed)
    }

    #[cfg(all(test, feature = "jit"))]
    pub(super) fn force_stack_overflow_for_test(&self) {
        self.jit_head.stack_limit.store(usize::MAX, Ordering::Relaxed);
    }

    pub(crate) fn new(cctors: &Arc<crate::metadata::statics::CctorRegistry>, engines: &super::engine::EngineRegistry) -> Self {
        Self {
            pending_exception: OwnerCell::new(None),
            scoped_roots: OwnerCell::new(Vec::new()),
            async_state: AsyncSuspendState::new(),
            call_stack: Default::default(),
            engine_guards: Default::default(),
            arenas: FrameArenas::new(),
            reg_slab_state: OwnerCell::new(RegSlabState::default()),
            next_frame_id: AtomicU32::new(1),
            sched: TaskSchedState::new(),
            active_module_override: std::sync::atomic::AtomicPtr::new(core::ptr::null_mut()),
            jit_head: JitHead::new(cctors, engines),
        }
    }

    /// Pop one scheduler ID from this thread's 64-ID local batch for `rt_uid`.
    /// Owner-thread only; uses `Relaxed` loads/stores to keep `ThreadExecState: Sync`.
    #[inline]
    pub(crate) fn take_batched_sched_id(
        &self,
        rt_uid: u64,
        alloc_batch: impl FnOnce(u64) -> u64,
    ) -> u64 {
        const BATCH: u64 = 64;
        if self.sched.sched_id_rt_uid.load(Ordering::Relaxed) == rt_uid {
            let cur = self.sched.sched_id_next.load(Ordering::Relaxed);
            if cur < self.sched.sched_id_end.load(Ordering::Relaxed) {
                self.sched.sched_id_next.store(cur + 1, Ordering::Relaxed);
                return cur;
            }
        }
        let base = alloc_batch(BATCH);
        self.sched.sched_id_rt_uid.store(rt_uid, Ordering::Relaxed);
        self.sched.sched_id_next.store(base + 1, Ordering::Relaxed);
        self.sched.sched_id_end.store(base + BATCH, Ordering::Relaxed);
        base
    }

    #[inline]
    pub fn enter_cancel_shield(&self) -> bool {
        self.sched.cancel_shield.swap(true, Ordering::Relaxed)
    }

    #[inline]
    pub fn exit_cancel_shield(&self, prev: bool) {
        self.sched.cancel_shield.store(prev, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_cancel_shielded(&self) -> bool {
        self.sched.cancel_shield.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn current_task_id(&self) -> u64 {
        self.sched.current_task.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn set_current_task_id(&self, task_id: u64) -> u64 {
        self.sched.current_task.swap(task_id, Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn scheduler_worker_id(&self) -> Option<usize> {
        let id = self.sched.scheduler_worker_id.load(Ordering::Relaxed);
        (id != usize::MAX).then_some(id)
    }

    #[inline]
    pub(crate) fn set_scheduler_worker_id(&self, worker_id: Option<usize>) {
        self.sched.scheduler_worker_id
            .store(worker_id.unwrap_or(usize::MAX), Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn enter_scheduler_driver(&self) {
        self.sched.scheduler_driver_depth.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn exit_scheduler_driver(&self) {
        self.sched.scheduler_driver_depth.fetch_sub(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn is_driving_scheduler(&self) -> bool {
        self.sched.scheduler_driver_depth.load(Ordering::Relaxed) > 0
    }

    #[inline]
    pub(crate) fn private_assembly(&self) -> crate::object::identity::AssemblyId {
        crate::object::identity::AssemblyId(self.sched.private_assembly.load(Ordering::Relaxed))
    }

    #[inline]
    pub(crate) fn with_private_plans<R>(&self, assembly: crate::object::identity::AssemblyId, call: impl FnOnce() -> R) -> R {
        struct Restore<'a>(&'a AtomicU32, u32);
        impl Drop for Restore<'_> {
            fn drop(&mut self) { self.0.store(self.1, Ordering::Relaxed); }
        }
        let previous = self.sched.private_assembly.load(Ordering::Relaxed);
        let _restore = Restore(&self.sched.private_assembly, previous);
        self.sched.private_assembly.store(assembly.0, Ordering::Relaxed);
        call()
    }

    #[inline]
    pub(crate) fn enter_no_suspend(&self) -> NoSuspendGuard<'_> {
        let cur = self.sched.no_suspend_depth.load(Ordering::Relaxed);
        self.sched.no_suspend_depth.store(cur.saturating_add(1), Ordering::Relaxed);
        NoSuspendGuard(self)
    }

    /// True iff any active frame on this thread carries the `$NoSuspend` attribute.
    pub(crate) fn has_no_suspend_frame(&self) -> bool {
        self.call_stack.with_frames(|frames| {
            frames.iter().any(|frame| {
                // SAFETY: `frame.func` is live for the active frame's lifetime on this owner thread.
                unsafe { frame.func.as_ref() }
                    .is_some_and(|f| f.custom_attributes().iter().any(|a| a.type_name == "$NoSuspend"))
            })
        })
    }

    /// True iff the calling frame is executing an async task on an active scheduler driver
    /// with no enclosing non-suspendable boundary (constructor, `[NoSuspend]`, `ToString`, or blocking pool).
    pub(crate) fn can_suspend_as_task(&self) -> bool {
        if self.current_task_id() == 0
            || !self.is_driving_scheduler()
            || self.sched.no_suspend_depth.load(Ordering::Relaxed) != 0
        {
            return false;
        }
        !self.call_stack.with_frames(|frames| {
            frames.iter().any(|frame| {
                // SAFETY: `frame.func` is live for the active frame's lifetime on this owner thread.
                unsafe { frame.func.as_ref() }.is_some_and(|f| {
                    is_constructor_fn_name(&f.name)
                        || f.custom_attributes().iter().any(|a| a.type_name == "$NoSuspend")
                })
            })
        })
    }

    #[inline]
    pub(crate) fn set_scheduler_idle_park(&self, idle: bool) {
        self.sched.scheduler_idle_park.store(idle, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn is_scheduler_idle_park(&self) -> bool {
        self.sched.scheduler_idle_park.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn swap_local_runnext(&self, task_id: u64) -> Option<u64> {
        // Owner-thread only: plain load + store avoids x86 LOCK XCHG while keeping Sync.
        let prev = self.sched.local_runnext.load(Ordering::Relaxed);
        self.sched.local_runnext.store(task_id, Ordering::Relaxed);
        (prev != 0).then_some(prev)
    }

    #[inline]
    pub(crate) fn take_local_runnext(&self) -> Option<u64> {
        let cur = self.sched.local_runnext.load(Ordering::Relaxed);
        if cur == 0 {
            return None;
        }
        self.sched.local_runnext.store(0, Ordering::Relaxed);
        Some(cur)
    }

    #[inline]
    pub(crate) fn local_ready_count(&self) -> usize {
        self.sched.local_ready_count.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn push_local_ready(&self, task_id: u64) -> usize {
        let mut q = self.sched.local_ready_queue.lock();
        q.push_back(task_id);
        let len = q.len();
        self.sched.local_ready_count.store(len, Ordering::Relaxed);
        len
    }

    /// Only the owning carrier advances the checkpoint counter.
    #[inline]
    pub(crate) fn cooperative_turn_due(&self) -> bool {
        let turn = self.sched.cooperative_turn.load(Ordering::Relaxed).wrapping_add(1);
        self.sched.cooperative_turn.store(turn, Ordering::Relaxed);
        turn % 32 == 0
    }

    pub(crate) fn has_local_work(&self) -> bool {
        self.sched.local_runnext.load(Ordering::Relaxed) != 0 || self.local_ready_count() != 0
    }

    #[inline]
    pub(crate) fn next_ready_turn(&self) -> usize {
        // Only the owning driver advances this counter.
        let turn = self.sched.ready_turn.load(Ordering::Relaxed);
        self.sched.ready_turn.store(turn.wrapping_add(1), Ordering::Relaxed);
        turn
    }

    pub(crate) fn pop_local_ready(&self) -> Option<u64> {
        if self.sched.local_ready_count.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let mut q = self.sched.local_ready_queue.lock();
        let id = q.pop_front();
        self.sched.local_ready_count.store(q.len(), Ordering::Relaxed);
        id
    }

    /// Drain all thread-local runnable task IDs (`local_ready_queue` in FIFO order followed by
    /// the newest `runnext` slot) so no task is ever orphaned when a thread parks in native code,
    /// exits a driver, or drops.
    /// The owner releases the local queue lock before checking tasks or publishing work.
    #[inline]
    pub(crate) fn with_drained_local_ready<R>(&self, consume: impl FnOnce(&mut [u64]) -> R) -> R {
        let count = self.local_ready_count();
        let mut newest = self.take_local_runnext();
        if count == 0 {
            return consume(newest.as_mut_slice());
        }
        let len = count + usize::from(newest.is_some());
        let mut inline = [0; 16];
        let mut heap;
        let batch = if len <= inline.len() {
            &mut inline[..len]
        } else {
            heap = vec![0; len];
            &mut heap[..]
        };
        {
            let mut q = self.sched.local_ready_queue.lock();
            let (front, back) = q.as_slices();
            batch[..front.len()].copy_from_slice(front);
            batch[front.len()..count].copy_from_slice(back);
            q.clear();
            self.sched.local_ready_count.store(0, Ordering::Relaxed);
        }
        if let Some(id) = newest {
            batch[count] = id;
        }
        consume(batch)
    }

    #[inline]
    pub(crate) fn get_ambient_task_locals(&self) -> Value {
        *self.sched.ambient_task_locals.lock()
    }

    #[inline]
    pub(crate) fn set_ambient_task_locals(&self, val: Value) {
        *self.sched.ambient_task_locals.lock() = val;
    }

    #[inline]
    pub(crate) fn ambient_deadline_ns(&self) -> i64 {
        self.sched.ambient_deadline_ns.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn set_ambient_deadline_ns(&self, ns: i64) {
        self.sched.ambient_deadline_ns.store(ns, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn ambient_cancel_node(&self) -> u64 {
        self.sched.ambient_cancel_node.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn set_ambient_cancel_node(&self, node_id: u64) {
        self.sched.ambient_cancel_node.store(node_id, Ordering::Relaxed);
    }

    pub(crate) fn push_sync_fired_callbacks(&self, ids: &[i64]) {
        if !ids.is_empty() {
            self.sched.sync_fired_callbacks.lock().extend(ids.iter().copied());
        }
    }

    #[inline]
    pub(crate) fn pop_sync_fired_callback(&self) -> Option<i64> {
        self.sched.sync_fired_callbacks.lock().pop_front()
    }

    pub(crate) fn drain_sync_fired_callbacks(&self, out: &mut Vec<i64>) {
        let mut q = self.sched.sync_fired_callbacks.lock();
        if !q.is_empty() {
            out.extend(q.drain(..));
        }
    }

    #[inline]
    pub(crate) fn struct_arena_mark(&self) -> usize {
        self.arenas.structs.with(|a| a.base())
    }

    #[inline]
    pub(crate) fn truncate_struct_arena(&self, mark: usize) {
        if self.arenas.structs.with(|a| a.base()) > mark {
            self.arenas.structs.with_mut(|a| a.truncate(mark));
            self.call_stack.record_struct_arena_base(arena_base(mark));
        }
    }
}

/// The part of a [`crate::vm::VmContext`] that JIT-compiled code reads at fixed offsets.
///
/// Every compiled function and JIT helper receives the **running thread's own**
/// `VmContext` as its context parameter, so these are per-thread values read
/// without a helper call:
///
/// - `stack_limit` — the prologue's stack-overflow bound
///   ([`crate::vm::VM_CONTEXT_STACK_LIMIT_OFFSET`]);
/// - `cctors` — the VM's cctor registry, whose package-init gate counters the
///   inline string intrinsics read ([`crate::vm::VM_CONTEXT_CCTORS_OFFSET`]).
///
/// It also caches the VM's neutral tier header pointer (`jit`). Backend state
/// remains owned by the registered tier; compiled reads use layout-derived offsets.
///
/// The safepoint throttle counter is the third JIT-read field; it is stored in
/// the context's ThreadLocalState (the interpreter decrements it too) and is
/// addressed by [`crate::vm::VM_CONTEXT_SAFEPOINT_SKIP_OFFSET`].
/// Default slot capacity of one per-thread virtual register slab chunk (4096 × 16 B = 64 KiB).
const REG_SLAB_CHUNK_SLOTS: usize = 4096;
/// Upper bound on idle overflow chunks cached per thread to keep deep-recursion memory bounded.
const MAX_FREE_REG_SLAB_CHUNKS: usize = 4;

type RegSlabChunk = Box<[core::mem::MaybeUninit<z42_abi::types::AbiValue>]>;

#[derive(Default)]
struct RegSlabState {
    active: Option<RegSlabChunk>,
    saved: Vec<(RegSlabChunk, z42_rs::engine::services::AbiRegBuffer)>,
    free_chunks: Vec<RegSlabChunk>,
}

// SAFETY: `AbiRegBuffer` inside `saved` is only touched by the owner thread.
unsafe impl Send for RegSlabState {}

#[repr(C)]
struct JitHead {
    /// Lowest stack address a JIT function may start at: `exec::stack_guard::limit()`
    /// of the thread driving this context, stored at its bottom frame push
    /// (`push_frame` → `EngineGuards::install`), i.e. before any compiled code
    /// runs on it. `0` until then (`sp < 0` never holds: no check). Written and
    /// read by the owner thread only; atomic only to keep the context `Sync`.
    stack_limit: std::sync::atomic::AtomicUsize,
    /// `Arc::as_ptr(cctors)` — stable for the core's life, set at
    /// construction.
    cctors: *const crate::metadata::statics::CctorRegistry,
    /// `1` while an async continuation chain is stored in `ThreadExecState::async_cont`;
    /// read directly by JIT-compiled `__async_suspend` / `__sync_await` fast paths.
    async_pending: AtomicU8,
    /// Opaque `EngineHandle` cached from `ActiveTier::raw_engine()` so external
    /// optimizing engine helpers (`z42-jit`) load their shared per-VM state in one
    /// Acquire load at `VmLayout::vm_optimizing_engine_offset`.
    optimizing_engine: std::sync::atomic::AtomicPtr<core::ffi::c_void>,
    /// Owner-thread contiguous virtual register slab header shared by `z42-interp` and `z42-jit`.
    reg_slab: UnsafeCell<z42_rs::engine::services::AbiRegBuffer>,
    /// The registered neutral tier header (null until installed):
    /// taken at construction, published by the tier installer for the
    /// installing context, and refreshed at the bottom frame push for a context
    /// that existed before the install. Points into the core this context keeps
    /// alive. Published with release ordering and borrowed with acquire ordering.
    #[cfg(feature = "jit")]
    jit: std::sync::atomic::AtomicPtr<crate::exec::engine::ActiveTier>,
}

// SAFETY: `cctors` points into the `Arc<CctorRegistry>` the context's own core
// keeps alive; the registry is `Sync` and only read through the pointer.
// `reg_slab` is mutated exclusively by the owner thread.
unsafe impl Send for JitHead {}
unsafe impl Sync for JitHead {}

impl JitHead {
    fn new(cctors: &Arc<crate::metadata::statics::CctorRegistry>, engines: &super::engine::EngineRegistry) -> Self {
        let tier = engines.tier();
        JitHead {
            stack_limit: std::sync::atomic::AtomicUsize::new(0),
            cctors: Arc::as_ptr(cctors),
            async_pending: AtomicU8::new(0),
            optimizing_engine: std::sync::atomic::AtomicPtr::new(
                tier.map_or(std::ptr::null_mut(), |rt| rt.raw_engine().cast_mut()),
            ),
            reg_slab: UnsafeCell::new(z42_rs::engine::services::AbiRegBuffer::EMPTY),
            #[cfg(feature = "jit")]
            jit: std::sync::atomic::AtomicPtr::new(
                tier.map_or(std::ptr::null_mut(), |rt| rt as *const _ as *mut _)),
        }
    }
}

impl ThreadExecState {
    /// Initialize the thread's base register-slab chunk (returning `0`) or stack a fresh/recycled
    /// overflow chunk on top of the active chunk (returning `1`) so all in-flight frame pointers
    /// remain pinned while the call stack grows past the active chunk.
    #[cold]
    #[inline(never)]
    pub(crate) fn push_reg_slab_chunk(&self, min_slots: usize) -> u8 {
        let need = min_slots.max(REG_SLAB_CHUNK_SLOTS);
        self.reg_slab_state.with_mut(|state| {
            let mut chunk = if need == REG_SLAB_CHUNK_SLOTS {
                state.free_chunks.pop()
            } else {
                None
            }
            .unwrap_or_else(|| vec![core::mem::MaybeUninit::uninit(); need].into_boxed_slice());

            let new_hdr = z42_rs::engine::services::AbiRegBuffer {
                ptr: chunk.as_mut_ptr().cast::<z42_abi::types::AbiValue>(),
                len: 0,
                cap: chunk.len(),
            };
            // SAFETY: owner-thread exclusive access to `jit_head.reg_slab`.
            let slab_slot = unsafe { &mut *self.jit_head.reg_slab.get() };
            let pushed = if let Some(prev_chunk) = state.active.replace(chunk) {
                let prev_hdr = *slab_slot;
                state.saved.push((prev_chunk, prev_hdr));
                1u8
            } else {
                0u8
            };
            *slab_slot = new_hdr;
            pushed
        })
    }

    /// Pop an overflow register-slab chunk stacked by [`Self::push_reg_slab_chunk`] and restore
    /// the previous active chunk header.
    #[cold]
    #[inline(never)]
    pub(crate) fn pop_reg_slab_chunk(&self) {
        self.reg_slab_state.with_mut(|state| {
            let Some((prev_chunk, prev_hdr)) = state.saved.pop() else {
                debug_assert!(false, "pop_reg_slab_chunk called with no saved chunk");
                return;
            };
            if let Some(old_chunk) = state.active.replace(prev_chunk) {
                if old_chunk.len() == REG_SLAB_CHUNK_SLOTS
                    && state.free_chunks.len() < MAX_FREE_REG_SLAB_CHUNKS
                {
                    state.free_chunks.push(old_chunk);
                }
            }
            // SAFETY: owner-thread exclusive access to `jit_head.reg_slab`.
            unsafe { *self.jit_head.reg_slab.get() = prev_hdr };
        });
    }
}


impl ThreadExecState {
    // ── JIT exception bridge ──────────────────────────────────────────────

    /// JIT helpers store a thrown user value here; the JIT entry sees the
    /// `extern "C"` return code = 1 and pulls the value via
    /// `take_exception()` to propagate as `ExecOutcome::Thrown`.
    #[inline]
    pub fn set_exception(&self, val: Value) {
        self.pending_exception.with_mut(|slot| *slot = Some(val));
    }

    /// Pop the pending exception (called once per `extern "C"` failure).
    #[inline]
    pub fn take_exception(&self) -> Option<Value> {
        self.pending_exception.with_mut(Option::take)
    }

    /// Peek at the pending exception without removing it. Used by JIT catch-type
    /// dispatch (catch-by-generic-type): the throw helper has set the
    /// exception, the dispatch helper inspects its class to decide which catch
    /// handler to jump to, and a later `take_exception` (via `jit_install_catch`)
    /// hands the value to the chosen catch register.
    #[inline]
    pub fn peek_exception(&self) -> Option<Value> {
        self.pending_exception.with(|slot| *slot)
    }

    /// Root `value` on this thread until the returned guard drops.
    ///
    /// Owner-thread only. Guards nest LIFO; dropping one truncates back to its own depth, so
    /// an inner guard left over by an unwinding path is released with its outer one.
    #[inline]
    pub(crate) fn scoped_root(&self, value: Value) -> ScopedRoot<'_> {
        let depth = self.scoped_roots.with_mut(|roots| {
            let depth = roots.len();
            roots.push(value);
            depth
        });
        ScopedRoot { exec: self, depth }
    }

    /// Visit the values held in the exception and async continuation handoffs during a root scan.
    ///
    /// # Safety
    /// Caller is the owner thread, or the owner stays parked for the duration of the scan.
    pub(crate) unsafe fn visit_exception_roots(&self, visit: &mut dyn FnMut(&Value)) {
        // SAFETY: caller's parked-owner contract.
        unsafe {
            self.pending_exception.scan_parked(|slot| {
                if let Some(value) = slot.as_ref() {
                    visit(value);
                }
            });
            self.scoped_roots.scan_parked(|roots| roots.iter().for_each(|v| visit(v)));
        }
        if let Some((head, _)) = self.async_state.cont.lock().as_ref() {
            let v = Value::Object(*head);
            visit(&v);
        }
        for (parent_opt, _) in self.async_state.active_parents.lock().iter() {
            if let Some(parent) = parent_opt {
                let v = Value::Object(*parent);
                visit(&v);
            }
        }
        let ambient_locals = self.sched.ambient_task_locals.lock();
        if !matches!(*ambient_locals, Value::Null) {
            visit(&ambient_locals);
        }
    }

    // ── Async continuation handoff ──────────────────────────────────────────

    #[inline(always)]
    pub fn has_async_cont(&self) -> bool {
        self.jit_head.async_pending.load(Ordering::Relaxed) != 0
    }

    pub(crate) fn set_async_cont(&self, head: ObjRef, tail: ObjRef) {
        let mut guard = self.async_state.cont.lock();
        *guard = Some((head, tail));
        self.jit_head.async_pending.store(1, Ordering::Relaxed);
    }

    pub(crate) fn take_async_cont(&self) -> Option<(ObjRef, ObjRef)> {
        let mut guard = self.async_state.cont.lock();
        let taken = guard.take();
        self.jit_head.async_pending.store(0, Ordering::Relaxed);
        taken
    }

    pub(crate) fn push_active_async_parent(&self, parent: Option<ObjRef>, split_depth: usize) {
        self.async_state.active_parents.lock().push((parent, split_depth));
    }

    pub(crate) fn set_top_active_async_parent(&self, parent: Option<ObjRef>) {
        if let Some(top) = self.async_state.active_parents.lock().last_mut() {
            top.0 = parent;
        }
    }

    pub(crate) fn pop_active_async_parent(&self) {
        self.async_state.active_parents.lock().pop();
    }

    /// Snapshot suspended async parent continuation chains (outermost-to-innermost per segment)
    /// paired with the active call-stack depth where each segment resumes.
    pub(crate) fn snapshot_async_parents(
        &self,
    ) -> Vec<(Vec<crate::exec::stack::FrameSnapshot>, usize)> {
        let parents: Vec<(Option<ObjRef>, usize)> = self.async_state.active_parents.lock().clone();
        let mut out = Vec::new();
        for (head_opt, split_depth) in parents {
            let Some(mut cur) = head_opt else { continue };
            let mut chain = Vec::new();
            loop {
                if let Some(meta) = crate::object::continuation_meta(&cur) {
                    if !meta.is_yield_sentinel {
                        chain.push(crate::exec::stack::FrameSnapshot {
                            func_name: Arc::clone(&meta.display_name),
                            file: Arc::clone(&meta.file),
                            line: meta.line,
                            column: meta.column,
                            offset: meta.call_site_offset,
                        });
                    }
                }
                match crate::object::continuation_next(&cur) {
                    Some(next) => cur = next,
                    None => break,
                }
            }
            if !chain.is_empty() {
                // `cur -> next` walks innermost-to-outermost; reverse to outermost-to-innermost
                // to match `snapshot_call_stack()`.
                chain.reverse();
                out.push((chain, split_depth));
            }
        }
        out
    }

    /// Return the top `VmFrame`'s `(func_ptr, pc)` on the owner thread.
    pub(crate) fn top_vm_frame_site(&self) -> Option<(*const crate::metadata::Function, u32)> {
        self.call_stack
            .with_frames(|frames| frames.last().map(|f| (f.func, f.pc.get())))
    }
}


#[cfg(test)]
#[path = "thread_state_tests.rs"]
mod tests;



impl ThreadExecState {
    // Owner-thread lock-free linear bump arenas; GC scans only while the owner is parked.

    /// Allocate a non-escaping object for the lifetime of its creating frame.
    #[cfg(test)]
    pub fn alloc_stack_object(&self, frame_id: u32, obj: crate::object::OwnedObject) -> Value {
        let (idx, obj_base, arr_base) = self.arenas.stack.with_mut(|a| {
            let idx = a.alloc_obj(frame_id, obj);
            let (o, ar) = a.bases();
            (idx, o, ar)
        });
        self.call_stack
            .record_stack_arena_bases(arena_base(obj_base), arena_base(arr_base));
        Value::StackObject { idx, frame_id }
    }

    /// Bump-allocate a non-escaping object directly in the linear stack slab (zero `malloc`).
    #[inline]
    pub(crate) fn alloc_stack_instance(
        &self,
        frame_id: u32,
        type_desc: Arc<crate::object::TypeDesc>,
        type_args: crate::object::TypeArgs,
    ) -> Value {
        let (idx, obj_base, arr_base) = self.arenas.stack.with_mut(|a| {
            let idx = a.alloc_instance(frame_id, type_desc, type_args);
            let (o, ar) = a.bases();
            (idx, o, ar)
        });
        self.call_stack
            .record_stack_arena_bases(arena_base(obj_base), arena_base(arr_base));
        Value::StackObject { idx, frame_id }
    }

    #[cfg(test)]
    pub(super) fn alloc_stack_array(&self, frame_id: u32, elems: Vec<Value>) -> Value {
        let (idx, obj_base, arr_base) = self.arenas.stack.with_mut(|a| {
            let idx = a.alloc_typed_arr(frame_id, crate::object::ElemType::empty(), elems);
            let (o, ar) = a.bases();
            (idx, o, ar)
        });
        self.call_stack
            .record_stack_arena_bases(arena_base(obj_base), arena_base(arr_base));
        Value::StackArray { idx, frame_id }
    }

    /// Bump-allocate a filled non-escaping array directly in the linear value slab.
    #[inline]
    pub(super) fn alloc_typed_stack_array_filled(
        &self,
        frame_id: u32,
        elem_type: crate::object::ElemType,
        kind: ElemKind,
        len: usize,
        fill: Value,
    ) -> Value {
        let (idx, obj_base, arr_base) = self.arenas.stack.with_mut(|a| {
            let idx = a.alloc_typed_arr_filled(frame_id, elem_type, kind, len, fill);
            let (o, ar) = a.bases();
            (idx, o, ar)
        });
        self.call_stack
            .record_stack_arena_bases(arena_base(obj_base), arena_base(arr_base));
        Value::StackArray { idx, frame_id }
    }

    /// Bump-allocate a non-escaping array from an iterator directly in the linear value slab.
    #[inline]
    pub(super) fn alloc_typed_stack_array_iter(
        &self,
        frame_id: u32,
        elem_type: crate::object::ElemType,
        kind: ElemKind,
        elems: impl ExactSizeIterator<Item = Value>,
    ) -> Value {
        let (idx, obj_base, arr_base) = self.arenas.stack.with_mut(|a| {
            let idx = a.alloc_typed_arr_iter(frame_id, elem_type, kind, elems);
            let (o, ar) = a.bases();
            (idx, o, ar)
        });
        self.call_stack
            .record_stack_arena_bases(arena_base(obj_base), arena_base(arr_base));
        Value::StackArray { idx, frame_id }
    }

    #[inline]
    pub(super) fn stack_array_elem_type(
        &self,
        idx: u32,
        frame_id: u32,
    ) -> anyhow::Result<crate::object::ElemType> {
        self.arenas.stack.with(|a| a.arr_elem_type(idx, frame_id))
    }

    /// Borrow the stack object directly from the owner-thread linear slab.
    /// The callback must not reenter the arena or trigger GC.
    #[inline]
    pub(super) fn with_stack_object<R>(
        &self, idx: u32, frame_id: u32, f: impl FnOnce(&crate::object::ScriptObject) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.stack.with(|a| a.with_obj(idx, frame_id, f))
    }

    #[inline]
    pub(super) fn with_stack_array<R>(
        &self, idx: u32, frame_id: u32, f: impl FnOnce(&[Value]) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.stack.with(|a| a.with_arr(idx, frame_id, f))
    }

    #[inline]
    pub(super) fn with_stack_array_mut<R>(
        &self, idx: u32, frame_id: u32, f: impl FnOnce(&mut [Value], ArrayMode) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.stack.with_mut(|a| a.with_arr_mut(idx, frame_id, f))
    }

    /// Visit heap values reachable from the live stack objects and arrays.
    ///
    /// # Safety
    /// Caller is the owner thread, or the owner stays parked for the duration of the scan.
    pub(crate) unsafe fn scan_stack_alloc_roots(&self, visit: &mut dyn FnMut(&Value)) {
        // SAFETY: caller's parked-owner contract.
        unsafe { self.arenas.stack.scan_parked(|a| a.scan_roots(visit)) };
    }

    /// Allocate a value-struct blob for the lifetime of its creating frame using a loaded
    /// [`TypeDesc`] directly (single `Arc` retain, zero redundant name/layout clones).
    #[inline]
    pub(super) fn alloc_struct_descriptor(
        &self,
        frame_id: u32,
        descriptor: Arc<crate::object::TypeDesc>,
        initialize: impl FnOnce(&mut [u8], &mut [Value]),
    ) -> Option<Value> {
        let (idx, base) = self.arenas.structs.with_mut(|a| {
            let idx = a.alloc_descriptor(frame_id, descriptor, initialize)?;
            Some((idx, a.base()))
        })?;
        self.call_stack.record_struct_arena_base(arena_base(base));
        Some(Value::StructRef { idx, frame_id })
    }

    /// Allocate a value-struct blob for the lifetime of its creating frame.
    #[inline]
    pub(super) fn alloc_struct(
        &self, frame_id: u32, descriptor: Option<Arc<crate::object::TypeDesc>>, type_name: Arc<str>,
        layout: Arc<crate::object::StructTypeLayout>,
    ) -> Value {
        self.alloc_initialized_struct(frame_id, descriptor, type_name, layout, |_, _| {})
    }

    #[inline]
    pub(super) fn alloc_initialized_struct(
        &self, frame_id: u32, descriptor: Option<Arc<crate::object::TypeDesc>>, type_name: Arc<str>,
        layout: Arc<crate::object::StructTypeLayout>,
        initialize: impl FnOnce(&mut [u8], &mut [Value]),
    ) -> Value {
        let (idx, base) = self.arenas.structs.with_mut(|a| {
            let idx = a.alloc(frame_id, descriptor, type_name, layout, initialize);
            (idx, a.base())
        });
        self.call_stack.record_struct_arena_base(arena_base(base));
        Value::StructRef { idx, frame_id }
    }

    /// Borrow a validated slot directly from the owner-thread linear struct arena.
    /// The callback must not reenter the arena or trigger GC.
    #[inline]
    pub(super) fn with_struct_slot<R>(
        &self, idx: u32, frame_id: u32, read: impl FnOnce(StructSlotRef<'_>) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.structs.with(|a| a.with(idx, frame_id, read))
    }

    #[inline]
    pub(super) fn with_struct_slot_mut<R>(
        &self, idx: u32, frame_id: u32, write: impl FnOnce(&mut StructSlotMut<'_>) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.structs.with_mut(|a| a.with_mut(idx, frame_id, write))
    }

    #[inline]
    pub(super) fn with_struct_bytes_mut<R>(
        &self, idx: u32, frame_id: u32, write: impl FnOnce(&mut [u8]) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.structs.with_mut(|a| a.with_bytes_mut(idx, frame_id, write))
    }

    #[inline]
    pub(super) fn struct_ref_leaf(&self, idx: u32, frame_id: u32, offset: u32) -> anyhow::Result<Value> {
        self.arenas.structs.with(|a| a.get_ref(idx, frame_id, offset))
    }

    #[inline]
    pub(super) fn set_struct_ref_leaf(
        &self, idx: u32, frame_id: u32, offset: u32, value: Value,
    ) -> anyhow::Result<()> {
        self.arenas.structs.with_mut(|a| a.set_ref(idx, frame_id, offset, value))
    }

    #[inline]
    pub(super) fn copy_struct_slots(
        &self, dst: (u32, u32), src: (u32, u32), size: Option<usize>,
    ) -> anyhow::Result<()> {
        self.arenas.structs
            .with_mut(|a| a.copy_slots(dst.0, dst.1, src.0, src.1, size))
    }

    #[inline]
    pub(super) fn struct_slots_equal(
        &self, lhs: (u32, u32), rhs: (u32, u32), same_type: bool,
    ) -> anyhow::Result<bool> {
        self.arenas.structs.with(|a| a.slots_equal(lhs, rhs, same_type))
    }

    /// Copy the type name, bytes and references while the source frame is live.
    pub(crate) fn snapshot_struct(
        &self, idx: u32, frame_id: u32,
    ) -> anyhow::Result<(Arc<str>, Vec<u8>, Vec<Value>)> {
        self.with_struct_slot(idx, frame_id, |slot| {
            (slot.shared_name(), slot.bytes.to_vec(), slot.refs.to_vec())
        })
    }

    /// Borrow the primitive bytes without copying.
    #[inline]
    pub(crate) fn with_struct_bytes<R>(
        &self, idx: u32, frame_id: u32, read: impl FnOnce(&[u8]) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.structs.with(|a| a.with_bytes(idx, frame_id, read))
    }

    /// Visit reference leaves in live struct slots.
    ///
    /// # Safety
    /// Caller is the owner thread, or the owner stays parked for the duration of the scan.
    pub(crate) unsafe fn scan_struct_roots(&self, visit: &mut dyn FnMut(&Value)) {
        // SAFETY: caller's parked-owner contract.
        unsafe { self.arenas.structs.scan_parked(|a| a.scan_roots(visit)) };
    }

    /// Allocate the address of a location for the lifetime of its creating frame.
    #[inline]
    pub fn alloc_ref(&self, frame_id: u32, kind: RefKind) -> Value {
        let idx = self.transient_alloc(frame_id, TransientPayload::Ref(kind));
        Value::Ref { idx, frame_id }
    }

    /// Register a borrowed native view on the current frame, keeping `owner` rooted
    /// across GC and running optional `cleanup` if the frame unwinds before `UnpinPtr`.
    #[inline]
    pub(crate) fn alloc_pinned_view(
        &self,
        frame_id: u32,
        data: PinnedViewData,
        owner: Value,
        cleanup: Option<crate::exec::call::transient_arena::PinCleanup>,
    ) -> Value {
        let idx = self.transient_alloc(
            frame_id,
            TransientPayload::PinView { data, owner, cleanup },
        );
        Value::PinnedView { idx, frame_id }
    }

    #[inline]
    pub(crate) fn alloc_struct_elem(&self, frame_id: u32, element: StructArrayElem) -> Value {
        self.alloc_struct_view(frame_id, StructView::Element(element))
    }

    #[inline]
    pub(super) fn alloc_struct_view(&self, frame_id: u32, view: StructView) -> Value {
        let idx = self.transient_alloc(frame_id, TransientPayload::Struct(view));
        Value::StructRefHeap { idx, frame_id }
    }

    /// Clone the reference descriptor after validating the handle's type and frame.
    #[inline]
    pub fn ref_kind(&self, idx: u32, frame_id: u32) -> anyhow::Result<RefKind> {
        self.arenas.transient.with(|a| a.ref_kind(idx, frame_id))
    }

    /// Copy the pinned view after validating the handle's type and frame.
    #[inline]
    pub fn pinned_view(&self, idx: u32, frame_id: u32) -> anyhow::Result<PinnedViewData> {
        self.arenas.transient.with(|a| a.pinned_view(idx, frame_id))
    }

    /// Disarm the unwind cleanup for a pinned view on explicit `UnpinPtr` and return its metadata.
    #[inline]
    pub(crate) fn release_pinned_view(&self, idx: u32, frame_id: u32) -> anyhow::Result<PinnedViewData> {
        self.arenas.transient.with_mut(|a| a.release_pinned_view(idx, frame_id))
    }

    /// Copy the projection metadata after validating the handle's type and frame.
    #[inline]
    pub(crate) fn struct_view(&self, idx: u32, frame_id: u32) -> anyhow::Result<StructView> {
        self.arenas.transient.with(|a| a.struct_view(idx, frame_id))
    }

    /// Visit GC roots held by live transient payloads.
    ///
    /// # Safety
    /// Caller is the owner thread, or the owner stays parked for the duration of the scan.
    pub(crate) unsafe fn scan_transient_roots(&self, visit: &mut dyn FnMut(&Value)) {
        // SAFETY: caller's parked-owner contract.
        unsafe { self.arenas.transient.scan_parked(|a| a.scan_roots(visit)) };
    }

    #[inline]
    pub(crate) fn with_transient_scratch<T>(&self, f: impl FnOnce() -> T) -> T {
        let mark = self.arenas.transient.with(|a| a.base());
        let result = f();
        let cleanups = self.arenas.transient.with_mut(|a| a.truncate(mark));
        self.call_stack.record_transient_arena_base(arena_base(mark));
        for cleanup in cleanups { cleanup(); }
        result
    }

    #[inline]
    fn transient_alloc(&self, frame_id: u32, payload: TransientPayload) -> u32 {
        let (idx, base) = self.arenas.transient.with_mut(|a| {
            let idx = a.alloc(frame_id, payload);
            (idx, a.base())
        });
        self.call_stack.record_transient_arena_base(arena_base(base));
        idx
    }

    /// Pop the most recently pushed frame. No-op when empty (defensive).
    pub fn pop_frame(&self) {
        let popped = self.call_stack.pop();
        if let Some(f) = popped {
            let (obj_base, arr_base) = (f.stack_obj_base as usize, f.stack_arr_base as usize);
            let (struct_base, transient_base) = (f.struct_base as usize, f.transient_base as usize);
            // For each owner-thread arena, truncate only when this frame actually grew it.
            let (cur_obj, cur_arr) = self.arenas.stack.with(|a| a.bases());
            if cur_obj != obj_base || cur_arr != arr_base {
                self.arenas.stack.with_mut(|a| a.truncate(obj_base, arr_base));
            }
            if self.arenas.structs.with(|a| a.base()) != struct_base {
                self.arenas.structs.with_mut(|a| a.truncate(struct_base));
            }
            if self.arenas.transient.with(|a| a.base()) != transient_base {
                let cleanups = self.arenas.transient.with_mut(|a| a.truncate(transient_base));
                for cleanup in cleanups {
                    cleanup();
                }
            }
            self.call_stack.restore_arena_state(
                f.stack_obj_base,
                f.stack_arr_base,
                f.struct_base,
                f.transient_base,
                f.arena_seq,
            );
            if self.call_stack.depth() == 0 {
                self.engine_guards.release();
            }
        }
    }

    /// A fresh frame id, never `0` (`0` = "this frame has not taken one yet").
    /// Called the first time a frame allocates an arena slot (interp
    /// `Frame::frame_id`, JIT `struct_ops::frame_id_of`). Owner thread only, so a
    /// plain load + store, no read-modify-write.
    pub fn next_frame_id(&self) -> u32 {
        use std::sync::atomic::Ordering::Relaxed;
        let id = self.next_frame_id.load(Relaxed);
        let next = id.wrapping_add(1);
        self.next_frame_id.store(if next == 0 { 1 } else { next }, Relaxed);
        id
    }

    /// Stamp the *top* (currently executing) frame's code offset — the packed
    /// `Function::linear_offset(block, instr)` of the call / throw site. Called
    /// right before invoking a callee (and at a throw), so a downstream
    /// snapshot shows that site rather than an earlier one. Line / column are
    /// resolved from it only when a stack trace is built.
    #[inline]
    pub fn set_top_frame_pc(&self, pc: u32) {
        self.call_stack.set_top_pc(pc);
    }

    /// Snapshot the entire call stack for diagnostics. Names, files and
    /// source positions are resolved here.
    pub(crate) fn snapshot_call_stack(&self) -> Vec<crate::exec::stack::FrameSnapshot> {
        self.call_stack.with_frames(crate::exec::stack::snapshots)
    }

    /// Reconstruct suspended callers on the owning mutator before it parks.
    pub(crate) fn logical_stack(&self) -> Vec<crate::exec::stack::FrameSnapshot> {
        let mut frames = self.snapshot_call_stack();
        for (segment, depth) in self.snapshot_async_parents().into_iter().rev() {
            let pos = depth.min(frames.len());
            frames.splice(pos..pos, segment);
        }
        frames
    }

    /// Capture owned names for the safepoint sampler, outermost first.
    pub(crate) fn sample_frame_names(&self) -> Vec<Arc<str>> {
        if !self.call_stack.owned_by_current_thread() {
            return Vec::new();
        }
        if !self.async_state.active_parents.lock().is_empty() {
            return self.logical_stack().into_iter().map(|frame| frame.func_name).collect();
        }
        self.call_stack.with_frames(|frames| {
            frames.iter().map(|frame| frame.func().frame_name_file().0).collect()
        })
    }

    /// Supply the crashing thread's frames or the published count of another
    /// context's frames. This takes no locks and copies no frames.
    ///
    /// # Safety
    /// The visitor must only read the frame chain and must not reenter execution.
    pub(crate) unsafe fn inspect_crash_frames(
        &self, visit: impl FnOnce(crate::exec::stack::CrashFrames<'_>),
    ) {
        use crate::exec::stack::CrashFrames;

        if self.call_stack.owned_by_current_thread() {
            // SAFETY: the current thread owns this stack and the visitor only reads it.
            unsafe { self.call_stack.scan_parked(|frames| visit(CrashFrames::CurrentThread(frames))) };
        } else {
            visit(CrashFrames::PublishedDepth(self.call_stack.published_depth()));
        }
    }

    /// Spec impl-ref-out-in-runtime (Decision R1): index into the frame
    /// chain and return raw `(ptr, len)` to that frame's register buffer
    /// (supporting both Core `Vec<Value>` and C-ABI `AbiRegBuffer` frames).
    /// Used by `Value::Ref { kind: RefKind::Stack { frame_idx, .. } }`
    /// transparent deref / writeback.
    ///
    /// # Safety
    /// Caller must use the returned pointer only while the corresponding frame
    /// is still alive (guaranteed by spec design Decision 9: refs never
    /// escape the call stack — popped frames cannot be referenced). Like every
    /// frame-stack accessor here, it runs on the context's owner thread.
    pub(super) fn frame_regs_at(&self, idx: usize) -> Option<(*mut Value, usize)> {
        self.call_stack.regs_slice_at(idx)
    }

    /// Current depth of the frame chain. `frame_state_at(depth - 1)` is
    /// the most recent frame. Used by codegen-generated `LoadLocalAddr`
    /// to produce a `RefKind::Stack { frame_idx }` referencing the
    /// current frame at emission time.
    pub fn frame_stack_depth(&self) -> usize {
        self.call_stack.depth()
    }

    /// Read this context's frames from the GC root scanners. Panics in debug
    /// builds when the scan is neither on the owner thread nor inside a
    /// collection (`collector_active`).
    ///
    /// # Safety
    /// The caller owns the frames, or the owner stays parked throughout the
    /// scan. The visitor must keep the frame borrow scoped to the call.
    pub(crate) unsafe fn scan_frames_parked<R>(
        &self, collector_active: bool, f: impl FnOnce(&[crate::exec::frames::VmFrame]) -> R,
    ) -> R {
        debug_assert!(
            self.call_stack.published_depth() == 0
                || self.call_stack.owned_by_current_thread()
                || collector_active,
            "another thread's frame stack scanned outside a GC pause"
        );
        // SAFETY: the caller's contract.
        unsafe { self.call_stack.scan_parked(f) }
    }

    /// # Safety
    /// The GC pause must cover the frame and register scan. Only text escapes.
    pub(crate) unsafe fn describe_parked_roots(&self, addr: usize, limit: usize, result: &mut Vec<String>) {
        // SAFETY: the caller holds the pause for the whole scan.
        unsafe {
            self.scan_frames_parked(true, |frames| {
                for frame in frames.iter().rev() {
                    if result.len() == limit { break; }
                    let mut found = false;
                    super::stack::visit_roots(std::slice::from_ref(frame), |value| {
                        found |= value.gc_block().is_some_and(|b| b.addr() == addr);
                    });
                    if found {
                        let frame = frame.snapshot();
                        result.push(if frame.line == 0 {
                            format!("StackFrame {}", frame.func_name)
                        } else {
                            format!("StackFrame {} ({}:{}:{})", frame.func_name, frame.file, frame.line, frame.column)
                        });
                    }
                }
            });
        }
    }

    /// Visit every register of this context's frames as a GC root. Same contract as
    /// [`Self::scan_frames_parked`].
    ///
    /// # Safety
    /// The caller owns the frames, or the owner stays parked throughout the
    /// scan. The visitor must keep the frame borrow scoped to the call.
    pub(crate) unsafe fn scan_frame_roots(
        &self, collector_active: bool, visit: &mut dyn FnMut(&Value),
    ) {
        // SAFETY: the caller's contract.
        unsafe { self.scan_frames_parked(collector_active, |frames| super::stack::visit_roots(frames, visit)) }
    }

    /// Visit every register root and record each active frame's `Function` address during a GC pause.
    ///
    /// # Safety
    /// Same contract as [`Self::scan_frames_parked`].
    pub(crate) unsafe fn scan_frame_roots_and_funcs(
        &self,
        collector_active: bool,
        active_funcs: &mut Vec<usize>,
        visit: &mut dyn FnMut(&Value),
    ) {
        // SAFETY: the caller's contract.
        unsafe {
            self.scan_frames_parked(collector_active, |frames| {
                for frame in frames {
                    active_funcs.push(frame.func() as *const crate::metadata::Function as usize);
                }
                super::stack::visit_roots(frames, visit);
            });
        }
    }
}

/// An arena length as a frame's `u32` truncation base. Arena slot indices are
/// `u32` (each frame-owned handle carries one), so a published length always fits.
#[inline]
fn arena_base(len: usize) -> u32 {
    debug_assert!(len <= u32::MAX as usize, "arena length {len} exceeds u32");
    len as u32
}

/// Register a frame in the running context and install its guards at the bottom frame.
pub fn push_frame(ctx: &crate::vm::VmContext, frame: crate::exec::frames::VmFrame) {
    let state = ctx.exec();
    if state.call_stack.push(frame) {
        // Bottom frame: a new activation chain on this thread. Scope this
        // context's VM / heap into the thread-locals until the stack is empty
        // again; nested frames run under them (see `engine_guards`).
        state.engine_guards.install(ctx);
    }
}

/// Borrow the active tier from the running context.
#[inline]
pub fn current_tier(ctx: &crate::vm::VmContext) -> Option<&super::engine::ActiveTier> {
    #[cfg(feature = "jit")]
    {
        if ctx.exec().sched.private_assembly.load(Ordering::Relaxed) != 0 { return None; }
        let pointer = ctx.exec().jit_head.jit.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: construction and refresh only cache tiers from the core the
        // context owns. The registry retains the installed tier for its lifetime.
        unsafe { pointer.as_ref() }
    }
    #[cfg(not(feature = "jit"))]
    {
        ctx.core().exec().engines.tier()
    }
}

/// Cache the tier from this context's own Core after attachment or at frame entry.
#[inline]
pub fn refresh_tier(ctx: &crate::vm::VmContext) {
    use std::sync::atomic::Ordering::{Relaxed, Release};

    let head = &ctx.exec().jit_head;
    if head.optimizing_engine.load(Relaxed).is_null() {
        if let Some(tier) = ctx.core().exec().engines.tier() {
            let raw = tier.raw_engine().cast_mut();
            if !raw.is_null() {
                head.optimizing_engine.store(raw, Release);
            }
            #[cfg(feature = "jit")]
            if head.jit.load(Relaxed).is_null() {
                head.jit.store(std::ptr::from_ref(tier).cast_mut(), Release);
            }
        }
    }
    #[cfg(feature = "jit")]
    {
        let slot = &head.jit;
        if slot.load(Relaxed).is_null() {
            if let Some(tier) = ctx.core().exec().engines.tier() {
                slot.store(std::ptr::from_ref(tier).cast_mut(), Release);
            }
        }
    }
}

pub(crate) struct NoSuspendGuard<'a>(&'a ThreadExecState);

impl Drop for NoSuspendGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        let cur = self.0.sched.no_suspend_depth.load(Ordering::Relaxed);
        self.0
            .sched
            .no_suspend_depth
            .store(cur.saturating_sub(1), Ordering::Relaxed);
    }
}

/// Keeps one value rooted on its owner thread; see [`ThreadExecState::scoped_root`].
#[must_use = "the value stays rooted only while the guard lives"]
pub(crate) struct ScopedRoot<'a> {
    exec: &'a ThreadExecState,
    depth: usize,
}

impl Drop for ScopedRoot<'_> {
    #[inline]
    fn drop(&mut self) {
        let depth = self.depth;
        self.exec.scoped_roots.with_mut(|roots| roots.truncate(depth));
    }
}

fn is_constructor_fn_name(name: &str) -> bool {
    let Some(dot) = crate::zpkg::index::type_names::last_top_dot(name) else {
        return false;
    };
    let owner = &name[..dot];
    let member = &name[dot + 1..];
    let member_base = member.split_once('$').map_or(member, |(base, _)| base);
    let member_base = member_base
        .split_once('<')
        .map_or(member_base, |(base, _)| base);
    !member_base.is_empty() && member_base == crate::zpkg::index::type_names::simple(owner)
}

