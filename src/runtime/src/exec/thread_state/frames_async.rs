//! Exception handoff, async continuation chains, GC root scanning, and call-stack frame operations.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::object::{ObjRef, Value};
use super::{OwnerCell, ScopedRoot, ThreadExecState};

/// GC-rooted async continuation unwind/resume state for one OS thread.
///
/// Owner-thread mutable; scanned by the GC only while the owner is parked.
pub(super) struct AsyncSuspendState {
    /// GC-rooted `(head, tail)` continuation chain while an async suspension unwinds.
    cont: OwnerCell<Option<(ObjRef, ObjRef)>>,
    /// Pending `WaitSlot` ID carried alongside an unwinding async suspension (`0` = plain yield).
    /// Stored directly on the thread state to avoid allocating a sentinel GC `Object` + `Arc` per park.
    park_slot: AtomicU64,
    /// GC-rooted stack of `(parent_cont_head, split_frame_depth)` while resuming async frames.
    active_parents: OwnerCell<Vec<(Option<ObjRef>, usize)>>,
}

impl AsyncSuspendState {
    pub(super) fn new() -> Self {
        Self {
            cont: OwnerCell::new(None),
            park_slot: AtomicU64::new(0),
            active_parents: OwnerCell::new(Vec::new()),
        }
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

    /// Open a lock-free owner-thread root scope for pinning multiple values (LIFO).
    #[inline]
    pub(crate) fn scoped_roots(&self) -> ScopedRoot<'_> {
        let depth = self.scoped_roots.with(Vec::len);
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
            self.async_state.cont.scan_parked(|slot| {
                if let Some((head, _)) = slot.as_ref() {
                    let v = Value::Object(*head);
                    visit(&v);
                }
            });
            self.async_state.active_parents.scan_parked(|parents| {
                for (parent_opt, _) in parents.iter() {
                    if let Some(parent) = parent_opt {
                        let v = Value::Object(*parent);
                        visit(&v);
                    }
                }
            });
            self.sched.ambient_task_locals.scan_parked(|ambient_locals| {
                if !matches!(*ambient_locals, Value::Null) {
                    visit(ambient_locals);
                }
            });
        }
    }

    // ── Async continuation handoff ──────────────────────────────────────────

    #[inline(always)]
    pub fn has_async_cont(&self) -> bool {
        self.jit_head.async_pending.load(Ordering::Relaxed) != 0
    }

    /// Record a pending leaf async park/yield (`wait_slot_id == 0` for plain yield)
    /// without allocating a sentinel GC `Object` or `Arc<ContinuationInfo>`.
    #[inline]
    pub(crate) fn set_async_park(&self, wait_slot_id: u64) {
        self.async_state.cont.with_mut(|slot| *slot = None);
        self.async_state.park_slot.store(wait_slot_id, Ordering::Relaxed);
        self.jit_head.async_pending.store(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn set_async_cont(&self, head: ObjRef, tail: ObjRef) {
        self.set_async_cont_with_slot(head, tail, 0);
    }

    #[inline]
    pub(crate) fn set_async_cont_with_slot(&self, head: ObjRef, tail: ObjRef, wait_slot_id: u64) {
        self.async_state.cont.with_mut(|slot| *slot = Some((head, tail)));
        self.async_state.park_slot.store(wait_slot_id, Ordering::Relaxed);
        self.jit_head.async_pending.store(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn take_async_cont(&self) -> Option<(ObjRef, ObjRef)> {
        let taken = self.async_state.cont.with_mut(Option::take);
        self.async_state.park_slot.store(0, Ordering::Relaxed);
        self.jit_head.async_pending.store(0, Ordering::Relaxed);
        taken
    }

    /// Take a pending async suspension (`(wait_slot_id, Option<(head, tail)>)`).
    /// Returns `None` iff no async suspension is pending.
    #[inline]
    pub(crate) fn take_async_suspend(&self) -> Option<(u64, Option<(ObjRef, ObjRef)>)> {
        if self.jit_head.async_pending.swap(0, Ordering::Relaxed) == 0 {
            return None;
        }
        let slot = self.async_state.park_slot.swap(0, Ordering::Relaxed);
        let cont = self.async_state.cont.with_mut(Option::take);
        Some((slot, cont))
    }

    #[inline]
    pub(crate) fn push_active_async_parent(&self, parent: Option<ObjRef>, split_depth: usize) {
        self.async_state.active_parents.with_mut(|parents| parents.push((parent, split_depth)));
    }

    #[inline]
    pub(crate) fn set_top_active_async_parent(&self, parent: Option<ObjRef>) {
        self.async_state.active_parents.with_mut(|parents| {
            if let Some(top) = parents.last_mut() {
                top.0 = parent;
            }
        });
    }

    #[inline]
    pub(crate) fn pop_active_async_parent(&self) {
        self.async_state.active_parents.with_mut(|parents| {
            parents.pop();
        });
    }

    /// Snapshot suspended async parent continuation chains (outermost-to-innermost per segment)
    /// paired with the active call-stack depth where each segment resumes.
    pub(crate) fn snapshot_async_parents(
        &self,
    ) -> Vec<(Vec<crate::exec::stack::FrameSnapshot>, usize)> {
        let parents: Vec<(Option<ObjRef>, usize)> = self.async_state.active_parents.with(Clone::clone);
        let mut out = Vec::new();
        for (head_opt, split_depth) in parents {
            let Some(mut cur) = head_opt else { continue };
            let mut chain = Vec::new();
            loop {
                if let Some(meta) = crate::object::continuation_meta(&cur) {
                    if !meta.is_yield_sentinel {
                        let (file, line, column) = if meta.line == 0
                            && meta.call_site_offset != u32::MAX
                        {
                            if let Some((sidecar, slot)) = meta.lazy_debug.as_ref() {
                                let table = sidecar.line_table(*slot as usize);
                                let file = table
                                    .first()
                                    .and_then(|e| e.file.clone())
                                    .unwrap_or_else(|| Arc::clone(&meta.file));
                                let (l, c) = crate::zpkg::debug::resolve_line(
                                    table,
                                    meta.call_site_offset >> 16,
                                    meta.call_site_offset & 0xffff,
                                );
                                (file, l, c)
                            } else {
                                (Arc::clone(&meta.file), meta.line, meta.column)
                            }
                        } else {
                            (Arc::clone(&meta.file), meta.line, meta.column)
                        };
                        chain.push(crate::exec::stack::FrameSnapshot {
                            func_name: Arc::clone(&meta.display_name),
                            file,
                            line,
                            column,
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

impl ThreadExecState {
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
        if !self.async_state.active_parents.with(Vec::is_empty) {
            return self.logical_stack().into_iter().map(|frame| frame.func_name).collect();
        }
        self.call_stack.with_frames(|frames| {
            frames.iter().map(|frame| frame.func().display_name()).collect()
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
    pub(in crate::exec) fn frame_regs_at(&self, idx: usize) -> Option<(*mut Value, usize)> {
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
                    crate::exec::stack::visit_roots(std::slice::from_ref(frame), |value| {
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
        unsafe { self.scan_frames_parked(collector_active, |frames| crate::exec::stack::visit_roots(frames, visit)) }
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
                super::super::stack::visit_roots(frames, visit);
            });
        }
    }
}
