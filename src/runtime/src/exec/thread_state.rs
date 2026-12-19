//! Execution state owned by one running context, independent of concrete engines.
use std::sync::{Arc, atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering}};
use std::collections::VecDeque;
use parking_lot::Mutex;
use crate::object::{ObjRef, PinnedViewData, RefKind, StructArrayElem, Value};
use super::call::struct_arena::{StructArena, StructSlot};
use super::call::transient_arena::{StructView, TransientArena, TransientPayload};

pub struct ThreadExecState {
    /// GC-rooted handoff across a JIT error boundary.
    pending_exception: Mutex<Option<Value>>,
    /// GC-rooted `(head, tail)` continuation chain while an async suspension unwinds.
    async_cont: Mutex<Option<(ObjRef, ObjRef)>>,
    /// GC-rooted stack of `(parent_cont_head, split_frame_depth)` while resuming async frames.
    active_async_parents: Mutex<Vec<(Option<ObjRef>, usize)>>,
    /// Owner-thread only; other threads read only after the owner is parked.
    call_stack: super::call::frame_stack::FrameStack,
    reg_pool: super::call::reg_pool::RegPool,
    /// Installed at the bottom push and restored after the last pop.
    engine_guards: super::call::engine_guards::EngineGuards,
    /// LIFO frame-scoped payloads, scanned under each arena lock during a pause.
    stack_arena: Arc<Mutex<super::call::stack_alloc::StackArena>>,
    struct_arena: Arc<Mutex<StructArena>>,
    transient_arena: Arc<Mutex<TransientArena>>,
    /// Single-mutator published lengths; GC reads arena data under its locks.
    /// Relaxed reads let push/pop skip locks for unchanged arena lengths.
    stack_obj_len: AtomicUsize,
    stack_arr_len: AtomicUsize,
    struct_len: AtomicUsize,
    transient_len: AtomicUsize,
    /// Owner-thread source; zero is reserved for a frame that has taken no id.
    next_frame_id: AtomicU32,
    /// True while executing inside an uninterruptible cancellation shield (`using` async Dispose).
    cancel_shield: AtomicBool,
    /// Strictly non-nested `TaskId` (`0` outside scheduler task quantum).
    current_task: AtomicU64,
    /// Pool worker index (`usize::MAX` for non-pool threads such as main or user threads).
    scheduler_worker_id: AtomicUsize,
    /// Active scheduler driver nesting depth (`> 0` while driving `TaskRuntime`).
    scheduler_driver_depth: AtomicUsize,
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
    /// Active module override when invoking on a bare `VmContext::new()` with no entry module.
    active_module_override: std::sync::atomic::AtomicPtr<crate::metadata::Module>,
    jit_head: JitHead,
}

impl ThreadExecState {
    pub(crate) const STACK_LIMIT_OFFSET: usize = std::mem::offset_of!(Self, jit_head.stack_limit);
    pub(crate) const CCTORS_OFFSET: usize = std::mem::offset_of!(Self, jit_head.cctors);
    pub(crate) const ASYNC_PENDING_OFFSET: usize = std::mem::offset_of!(Self, jit_head.async_pending);
    pub(crate) const OPTIMIZING_ENGINE_OFFSET: usize = std::mem::offset_of!(Self, jit_head.optimizing_engine);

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

    /// Take a register file of the requested length, initialized to `Null`.
    /// Call only from the thread driving this execution context.
    #[inline]
    pub fn take_registers(&self, len: usize) -> Vec<Value> {
        self.reg_pool.take(len)
    }

    /// Owner-only preparation. The frame remains unpublished until all slots are valid.
    #[inline(always)]
    pub(crate) fn prepare_registers(
        &self, len: usize, args: super::args::CallArgs<'_>,
    ) -> anyhow::Result<Vec<Value>> {
        self.reg_pool.prepare(len, args)
    }

    /// Recycle a register file on the thread driving this execution context
    /// after its frame has been removed from the GC root stack.
    #[inline(always)]
    pub fn recycle_registers(&self, regs: Vec<Value>) {
        self.reg_pool.give(regs)
    }

    pub(crate) fn new(cctors: &Arc<crate::metadata::statics::CctorRegistry>, engines: &super::engine::EngineRegistry) -> Self {
        Self {
            pending_exception: Mutex::new(None),
            async_cont: Mutex::new(None),
            active_async_parents: Mutex::new(Vec::new()),
            call_stack: Default::default(),
            reg_pool: Default::default(),
            engine_guards: Default::default(),
            stack_arena: Arc::new(Mutex::new(Default::default())),
            struct_arena: Arc::new(Mutex::new(Default::default())),
            transient_arena: Arc::new(Mutex::new(Default::default())),
            stack_obj_len: AtomicUsize::new(0),
            stack_arr_len: AtomicUsize::new(0),
            struct_len: AtomicUsize::new(0),
            transient_len: AtomicUsize::new(0),
            next_frame_id: AtomicU32::new(1),
            cancel_shield: AtomicBool::new(false),
            current_task: AtomicU64::new(0),
            scheduler_worker_id: AtomicUsize::new(usize::MAX),
            scheduler_driver_depth: AtomicUsize::new(0),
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
        if self.sched_id_rt_uid.load(Ordering::Relaxed) == rt_uid {
            let cur = self.sched_id_next.load(Ordering::Relaxed);
            if cur < self.sched_id_end.load(Ordering::Relaxed) {
                self.sched_id_next.store(cur + 1, Ordering::Relaxed);
                return cur;
            }
        }
        let base = alloc_batch(BATCH);
        self.sched_id_rt_uid.store(rt_uid, Ordering::Relaxed);
        self.sched_id_next.store(base + 1, Ordering::Relaxed);
        self.sched_id_end.store(base + BATCH, Ordering::Relaxed);
        base
    }

    #[inline]
    pub fn enter_cancel_shield(&self) -> bool {
        self.cancel_shield.swap(true, Ordering::Relaxed)
    }

    #[inline]
    pub fn exit_cancel_shield(&self, prev: bool) {
        self.cancel_shield.store(prev, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_cancel_shielded(&self) -> bool {
        self.cancel_shield.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn current_task_id(&self) -> u64 {
        self.current_task.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn set_current_task_id(&self, task_id: u64) -> u64 {
        self.current_task.swap(task_id, Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn scheduler_worker_id(&self) -> Option<usize> {
        let id = self.scheduler_worker_id.load(Ordering::Relaxed);
        (id != usize::MAX).then_some(id)
    }

    #[inline]
    pub(crate) fn set_scheduler_worker_id(&self, worker_id: Option<usize>) {
        self.scheduler_worker_id
            .store(worker_id.unwrap_or(usize::MAX), Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn enter_scheduler_driver(&self) {
        self.scheduler_driver_depth.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn exit_scheduler_driver(&self) {
        self.scheduler_driver_depth.fetch_sub(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn is_driving_scheduler(&self) -> bool {
        self.scheduler_driver_depth.load(Ordering::Relaxed) > 0
    }

    #[inline]
    pub(crate) fn set_scheduler_idle_park(&self, idle: bool) {
        self.scheduler_idle_park.store(idle, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn is_scheduler_idle_park(&self) -> bool {
        self.scheduler_idle_park.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn swap_local_runnext(&self, task_id: u64) -> Option<u64> {
        // Owner-thread only: plain load + store avoids x86 LOCK XCHG while keeping Sync.
        let prev = self.local_runnext.load(Ordering::Relaxed);
        self.local_runnext.store(task_id, Ordering::Relaxed);
        (prev != 0).then_some(prev)
    }

    #[inline]
    pub(crate) fn take_local_runnext(&self) -> Option<u64> {
        let cur = self.local_runnext.load(Ordering::Relaxed);
        if cur == 0 {
            return None;
        }
        self.local_runnext.store(0, Ordering::Relaxed);
        Some(cur)
    }

    #[inline]
    pub(crate) fn local_ready_count(&self) -> usize {
        self.local_ready_count.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn push_local_ready(&self, task_id: u64) -> usize {
        let mut q = self.local_ready_queue.lock();
        q.push_back(task_id);
        let len = q.len();
        self.local_ready_count.store(len, Ordering::Relaxed);
        len
    }

    /// Only the owning carrier advances the checkpoint counter.
    #[inline]
    pub(crate) fn cooperative_turn_due(&self) -> bool {
        let turn = self.cooperative_turn.load(Ordering::Relaxed).wrapping_add(1);
        self.cooperative_turn.store(turn, Ordering::Relaxed);
        turn % 32 == 0
    }

    pub(crate) fn has_local_work(&self) -> bool {
        self.local_runnext.load(Ordering::Relaxed) != 0 || self.local_ready_count() != 0
    }

    #[inline]
    pub(crate) fn next_ready_turn(&self) -> usize {
        // Only the owning driver advances this counter.
        let turn = self.ready_turn.load(Ordering::Relaxed);
        self.ready_turn.store(turn.wrapping_add(1), Ordering::Relaxed);
        turn
    }

    pub(crate) fn pop_local_ready(&self) -> Option<u64> {
        if self.local_ready_count.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let mut q = self.local_ready_queue.lock();
        let id = q.pop_front();
        self.local_ready_count.store(q.len(), Ordering::Relaxed);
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
            let mut q = self.local_ready_queue.lock();
            let (front, back) = q.as_slices();
            batch[..front.len()].copy_from_slice(front);
            batch[front.len()..count].copy_from_slice(back);
            q.clear();
            self.local_ready_count.store(0, Ordering::Relaxed);
        }
        if let Some(id) = newest {
            batch[count] = id;
        }
        consume(batch)
    }

    #[inline]
    pub(crate) fn get_ambient_task_locals(&self) -> Value {
        *self.ambient_task_locals.lock()
    }

    #[inline]
    pub(crate) fn set_ambient_task_locals(&self, val: Value) {
        *self.ambient_task_locals.lock() = val;
    }

    #[inline]
    pub(crate) fn ambient_deadline_ns(&self) -> i64 {
        self.ambient_deadline_ns.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn set_ambient_deadline_ns(&self, ns: i64) {
        self.ambient_deadline_ns.store(ns, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn ambient_cancel_node(&self) -> u64 {
        self.ambient_cancel_node.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn set_ambient_cancel_node(&self, node_id: u64) {
        self.ambient_cancel_node.store(node_id, Ordering::Relaxed);
    }

    pub(crate) fn push_sync_fired_callbacks(&self, ids: &[i64]) {
        if !ids.is_empty() {
            self.sync_fired_callbacks.lock().extend(ids.iter().copied());
        }
    }

    #[inline]
    pub(crate) fn pop_sync_fired_callback(&self) -> Option<i64> {
        self.sync_fired_callbacks.lock().pop_front()
    }

    pub(crate) fn drain_sync_fired_callbacks(&self, out: &mut Vec<i64>) {
        let mut q = self.sync_fired_callbacks.lock();
        if !q.is_empty() {
            out.extend(q.drain(..));
        }
    }

    #[inline]
    pub(crate) fn struct_arena_mark(&self) -> usize {
        self.struct_len.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn truncate_struct_arena(&self, mark: usize) {
        if self.struct_len.load(Ordering::Relaxed) > mark {
            let mut a = self.struct_arena.lock();
            a.truncate(mark);
            self.struct_len.store(a.base(), Ordering::Relaxed);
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
            #[cfg(feature = "jit")]
            jit: std::sync::atomic::AtomicPtr::new(
                tier.map_or(std::ptr::null_mut(), |rt| rt as *const _ as *mut _)),
        }
    }
}


impl ThreadExecState {
    // ── JIT exception bridge ──────────────────────────────────────────────

    /// JIT helpers store a thrown user value here; the JIT entry sees the
    /// `extern "C"` return code = 1 and pulls the value via
    /// `take_exception()` to propagate as `ExecOutcome::Thrown`.
    pub fn set_exception(&self, val: Value) {
        *self.pending_exception.lock() = Some(val);
    }

    /// Pop the pending exception (called once per `extern "C"` failure).
    pub fn take_exception(&self) -> Option<Value> {
        self.pending_exception.lock().take()
    }

    /// Peek at the pending exception without removing it. Used by JIT catch-type
    /// dispatch (catch-by-generic-type): the throw helper has set the
    /// exception, the dispatch helper inspects its class to decide which catch
    /// handler to jump to, and a later `take_exception` (via `jit_install_catch`)
    /// hands the value to the chosen catch register.
    pub fn peek_exception(&self) -> Option<Value> {
        *self.pending_exception.lock()
    }
    /// Visit the values held in the exception and async continuation handoffs during a root scan.
    /// The visitor runs under each slot's lock and must not access the handoff.
    pub(crate) fn visit_exception_roots(&self, visit: &mut dyn FnMut(&Value)) {
        if let Some(value) = self.pending_exception.lock().as_ref() {
            visit(value);
        }
        if let Some((head, _)) = self.async_cont.lock().as_ref() {
            let v = Value::Object(*head);
            visit(&v);
        }
        for (parent_opt, _) in self.active_async_parents.lock().iter() {
            if let Some(parent) = parent_opt {
                let v = Value::Object(*parent);
                visit(&v);
            }
        }
        let ambient_locals = self.ambient_task_locals.lock();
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
        let mut guard = self.async_cont.lock();
        *guard = Some((head, tail));
        self.jit_head.async_pending.store(1, Ordering::Relaxed);
    }

    pub(crate) fn take_async_cont(&self) -> Option<(ObjRef, ObjRef)> {
        let mut guard = self.async_cont.lock();
        let taken = guard.take();
        self.jit_head.async_pending.store(0, Ordering::Relaxed);
        taken
    }

    pub(crate) fn push_active_async_parent(&self, parent: Option<ObjRef>, split_depth: usize) {
        self.active_async_parents.lock().push((parent, split_depth));
    }

    pub(crate) fn set_top_active_async_parent(&self, parent: Option<ObjRef>) {
        if let Some(top) = self.active_async_parents.lock().last_mut() {
            top.0 = parent;
        }
    }

    pub(crate) fn pop_active_async_parent(&self) {
        self.active_async_parents.lock().pop();
    }

    /// Snapshot suspended async parent continuation chains (outermost-to-innermost per segment)
    /// paired with the active call-stack depth where each segment resumes.
    pub(crate) fn snapshot_async_parents(
        &self,
    ) -> Vec<(Vec<crate::exec::stack::FrameSnapshot>, usize)> {
        let parents: Vec<(Option<ObjRef>, usize)> = self.active_async_parents.lock().clone();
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


#[cfg(all(test, z42_test_facade))]
#[path = "thread_state_tests.rs"]
mod tests;



impl ThreadExecState {
    // Allocations and truncation publish the new length under the arena lock.
    // Frame entry reads these lengths to stamp its bases, and frame exit skips
    // locking arenas whose lengths did not change.

    /// Allocate a non-escaping object for the lifetime of its creating frame.
    pub fn alloc_stack_object(&self, frame_id: u32, obj: crate::object::OwnedObject) -> Value {
        use std::sync::atomic::Ordering::Relaxed;
        let mut a = self.stack_arena.lock();
        let idx = a.alloc_obj(frame_id, obj);
        self.stack_obj_len.store(idx as usize + 1, Relaxed);
        Value::StackObject { idx, frame_id }
    }

    #[cfg(test)]
    pub(super) fn alloc_stack_array(&self, frame_id: u32, elems: Vec<Value>) -> Value {
        self.alloc_typed_stack_array(frame_id, crate::object::ElemType::empty(), elems)
    }

    pub(super) fn alloc_typed_stack_array(
        &self,
        frame_id: u32,
        elem_type: crate::object::ElemType,
        elems: Vec<Value>,
    ) -> Value {
        use std::sync::atomic::Ordering::Relaxed;
        let mut a = self.stack_arena.lock();
        let idx = a.alloc_typed_arr(frame_id, elem_type, elems);
        self.stack_arr_len.store(idx as usize + 1, Relaxed);
        Value::StackArray { idx, frame_id }
    }

    pub(super) fn stack_array_elem_type(
        &self,
        idx: u32,
        frame_id: u32,
    ) -> anyhow::Result<crate::object::ElemType> {
        self.stack_arena.lock().arr_elem_type(idx, frame_id)
    }

    /// Borrow the stack object under the arena lock. The callback must not
    /// reenter the arena or trigger GC.
    pub(super) fn with_stack_object<R>(
        &self, idx: u32, frame_id: u32, f: impl FnOnce(&crate::object::ScriptObject) -> R,
    ) -> anyhow::Result<R> {
        self.stack_arena.lock().with_obj(idx, frame_id, f)
    }

    pub(super) fn with_stack_array<R>(
        &self, idx: u32, frame_id: u32, f: impl FnOnce(&[Value]) -> R,
    ) -> anyhow::Result<R> {
        self.stack_arena.lock().with_arr(idx, frame_id, f)
    }

    pub(super) fn with_stack_array_mut<R>(
        &self, idx: u32, frame_id: u32, f: impl FnOnce(&mut [Value]) -> R,
    ) -> anyhow::Result<R> {
        self.stack_arena.lock().with_arr_mut(idx, frame_id, f)
    }

    /// Visit heap values reachable from the live stack objects and arrays.
    pub(crate) fn scan_stack_alloc_roots(&self, visit: &mut dyn FnMut(&Value)) {
        self.stack_arena.lock().scan_roots(visit);
    }

    /// Allocate a value-struct blob for the lifetime of its creating frame.
    pub(super) fn alloc_struct(
        &self, frame_id: u32, descriptor: Option<Arc<crate::object::TypeDesc>>, type_name: Arc<str>,
        layout: Arc<crate::object::StructTypeLayout>,
    ) -> Value {
        self.alloc_initialized_struct(frame_id, descriptor, type_name, layout, |_, _| {})
    }

    pub(super) fn alloc_initialized_struct(
        &self, frame_id: u32, descriptor: Option<Arc<crate::object::TypeDesc>>, type_name: Arc<str>,
        layout: Arc<crate::object::StructTypeLayout>,
        initialize: impl FnOnce(&mut [u8], &mut [Value]),
    ) -> Value {
        use std::sync::atomic::Ordering::Relaxed;
        let mut a = self.struct_arena.lock();
        let idx = a.alloc(frame_id, descriptor, type_name, layout, initialize);
        self.struct_len.store(idx as usize + 1, Relaxed);
        Value::StructRef { idx, frame_id }
    }

    /// Borrow a validated slot under the arena lock. The callback must not
    /// reenter the arena or trigger GC.
    pub(super) fn with_struct_slot<R>(
        &self, idx: u32, frame_id: u32, read: impl FnOnce(&StructSlot) -> R,
    ) -> anyhow::Result<R> {
        self.struct_arena.lock().with(idx, frame_id, read)
    }

    pub(super) fn with_struct_slot_mut<R>(
        &self, idx: u32, frame_id: u32, write: impl FnOnce(&mut StructSlot) -> R,
    ) -> anyhow::Result<R> {
        self.struct_arena.lock().with_mut(idx, frame_id, write)
    }

    pub(super) fn with_struct_bytes_mut<R>(
        &self, idx: u32, frame_id: u32, write: impl FnOnce(&mut [u8]) -> R,
    ) -> anyhow::Result<R> {
        self.with_struct_slot_mut(idx, frame_id, |slot| write(&mut slot.bytes))
    }

    pub(super) fn struct_ref_leaf(&self, idx: u32, frame_id: u32, offset: u32) -> anyhow::Result<Value> {
        self.struct_arena.lock().get_ref(idx, frame_id, offset)
    }

    pub(super) fn set_struct_ref_leaf(
        &self, idx: u32, frame_id: u32, offset: u32, value: Value,
    ) -> anyhow::Result<()> {
        self.struct_arena.lock().set_ref(idx, frame_id, offset, value)
    }

    pub(super) fn copy_struct_slots(
        &self, dst: (u32, u32), src: (u32, u32), size: Option<usize>,
    ) -> anyhow::Result<()> {
        self.struct_arena.lock().copy_slots(dst.0, dst.1, src.0, src.1, size)
    }

    pub(super) fn struct_slots_equal(
        &self, lhs: (u32, u32), rhs: (u32, u32), same_type: bool,
    ) -> anyhow::Result<bool> {
        let arena = self.struct_arena.lock();
        arena.with(lhs.0, lhs.1, |a| {
            arena.with(rhs.0, rhs.1, |b| {
                (same_type || a.type_name == b.type_name) && a.bytes == b.bytes && a.refs == b.refs
            })
        })?
    }

    /// Copy the type name, bytes and references while the source frame is live.
    pub(crate) fn snapshot_struct(
        &self, idx: u32, frame_id: u32,
    ) -> anyhow::Result<(Arc<str>, Vec<u8>, Vec<Value>)> {
        self.with_struct_slot(idx, frame_id, |slot| {
            (slot.type_name.clone(), slot.bytes.to_vec(), slot.refs.to_vec())
        })
    }

    /// Borrow the primitive bytes without copying. The callback runs under the arena lock.
    pub(crate) fn with_struct_bytes<R>(
        &self, idx: u32, frame_id: u32, read: impl FnOnce(&[u8]) -> R,
    ) -> anyhow::Result<R> {
        self.with_struct_slot(idx, frame_id, |slot| read(&slot.bytes))
    }

    pub(crate) fn scan_struct_roots(&self, visit: &mut dyn FnMut(&Value)) {
        self.struct_arena.lock().scan_roots(visit);
    }

    /// Allocate the address of a location for the lifetime of its creating frame.
    pub fn alloc_ref(&self, frame_id: u32, kind: RefKind) -> Value {
        let idx = self.transient_alloc(frame_id, TransientPayload::Ref(kind));
        Value::Ref { idx, frame_id }
    }

    /// Register a borrowed native view on the current frame, keeping `owner` rooted
    /// across GC and running optional `cleanup` if the frame unwinds before `UnpinPtr`.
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

    pub(crate) fn alloc_struct_elem(&self, frame_id: u32, element: StructArrayElem) -> Value {
        self.alloc_struct_view(frame_id, StructView::Element(element))
    }

    pub(super) fn alloc_struct_view(&self, frame_id: u32, view: StructView) -> Value {
        let idx = self.transient_alloc(frame_id, TransientPayload::Struct(view));
        Value::StructRefHeap { idx, frame_id }
    }

    /// Clone the reference descriptor after validating the handle's type and frame.
    pub fn ref_kind(&self, idx: u32, frame_id: u32) -> anyhow::Result<RefKind> {
        self.transient_arena.lock().ref_kind(idx, frame_id)
    }

    /// Copy the pinned view after validating the handle's type and frame.
    pub fn pinned_view(&self, idx: u32, frame_id: u32) -> anyhow::Result<PinnedViewData> {
        self.transient_arena.lock().pinned_view(idx, frame_id)
    }

    /// Disarm the unwind cleanup for a pinned view on explicit `UnpinPtr` and return its metadata.
    pub(crate) fn release_pinned_view(&self, idx: u32, frame_id: u32) -> anyhow::Result<PinnedViewData> {
        self.transient_arena.lock().release_pinned_view(idx, frame_id)
    }

    /// Copy the projection metadata after validating the handle's type and frame.
    pub(super) fn struct_view(&self, idx: u32, frame_id: u32) -> anyhow::Result<StructView> {
        self.transient_arena.lock().struct_view(idx, frame_id)
    }

    pub(crate) fn scan_transient_roots(&self, visit: &mut dyn FnMut(&Value)) {
        self.transient_arena.lock().scan_roots(visit);
    }

    // Publish while holding the arena lock so frame exit sees every allocation.
    fn transient_alloc(&self, frame_id: u32, payload: TransientPayload) -> u32 {
        use std::sync::atomic::Ordering::Relaxed;
        let mut a = self.transient_arena.lock();
        let idx = a.alloc(frame_id, payload);
        self.transient_len.store(idx as usize + 1, Relaxed);
        idx
    }

    /// Pop the most recently pushed frame. No-op when empty (defensive).
    pub fn pop_frame(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        let popped = self.call_stack.pop();
        if let Some(f) = popped {
            let (obj_base, arr_base) = (f.stack_obj_base as usize, f.stack_arr_base as usize);
            let (struct_base, transient_base) = (f.struct_base as usize, f.transient_base as usize);
            // For each arena, lock + truncate only when this frame actually grew it.
            if self.stack_obj_len.load(Relaxed) != obj_base
                || self.stack_arr_len.load(Relaxed) != arr_base
            {
                let mut a = self.stack_arena.lock();
                a.truncate(obj_base, arr_base);
                let (o, r) = a.bases();
                self.stack_obj_len.store(o, Relaxed);
                self.stack_arr_len.store(r, Relaxed);
            }
            if self.struct_len.load(Relaxed) != struct_base {
                let mut a = self.struct_arena.lock();
                a.truncate(struct_base);
                self.struct_len.store(a.base(), Relaxed);
            }
            if self.transient_len.load(Relaxed) != transient_base {
                let cleanups = {
                    let mut a = self.transient_arena.lock();
                    let cleanups = a.truncate(transient_base);
                    self.transient_len.store(a.base(), Relaxed);
                    cleanups
                };
                for cleanup in cleanups {
                    cleanup();
                }
            }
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
        if !self.active_async_parents.lock().is_empty() {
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
}

/// An arena length as a frame's `u32` truncation base. Arena slot indices are
/// `u32` (each frame-owned handle carries one), so a published length always fits.
#[inline]
fn arena_base(len: usize) -> u32 {
    debug_assert!(len <= u32::MAX as usize, "arena length {len} exceeds u32");
    len as u32
}

/// Register a frame in the running context and install its guards at the bottom frame.
pub fn push_frame(ctx: &crate::vm::VmContext, mut frame: crate::exec::frames::VmFrame) {
    use std::sync::atomic::Ordering::Relaxed;
    // perf interp-frame-lock-slim: capture each arena's truncation base from its
    // published-length atomic — a lock-free `Relaxed` load — instead of locking
    // the three arenas. This is the mutator thread (the sole writer of these
    // atomics), so the load observes its own latest publish; `pop_frame`
    // LIFO-truncates each arena back to the base captured here.
    let state = ctx.exec();
    frame.stack_obj_base = arena_base(state.stack_obj_len.load(Relaxed));
    frame.stack_arr_base = arena_base(state.stack_arr_len.load(Relaxed));
    frame.struct_base = arena_base(state.struct_len.load(Relaxed));
    frame.transient_base = arena_base(state.transient_len.load(Relaxed));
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
