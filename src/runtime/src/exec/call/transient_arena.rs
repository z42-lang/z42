//! make-value-copy: per-`VmContext` arena for the **transient, frame-scoped,
//! immutable-after-creation** `Value` payloads that used to be boxed —
//! `Ref` / `PinnedView` / `StructRefHeap`.
//!
//! # Why
//! Those were the only `Box` variants left in `Value`; together with `ArrRef`'s
//! explicit no-op `Drop` they forced `Value: !Copy`, which made `Value::clone` a
//! discriminant-dispatched deep clone (profile #1 leaf, 11.4%) and `Vec<Value>`
//! drop a per-element drop-glue loop (`drop_in_place<Frame>`, 6.0%). Moving each
//! payload into this arena and leaving only an 8-byte `{ idx, frame_id }` handle in
//! the register file lets `Value` be `Copy` → clone is a plain 16B memcpy and the
//! frame register file drops in O(1).
//!
//! # Model
//! Mirrors [`super::struct_arena::StructArena`] / [`super::stack_alloc::StackArena`]:
//! a per-`VmContext` `Vec` guarded by a `Mutex`, `frame_id` staleness guard,
//! LIFO-truncated at `pop_frame` (base stamped by `push_frame`), scanned as a GC
//! root every collection. All payloads share **one** arena (one context field,
//! one frame base, one `scan_roots`) since they share the same LIFO lifetime; the
//! payload enum is only touched on the cold construct/consume paths, never on the
//! hot register-copy path (which just moves the 8B handle).
//!
//! # GC
//! The arena is a GC **root** (`scan_roots` wired into the context root scanners),
//! so every `ArrRef` a live payload holds (a `Ref`'s `RefKind::Array/Field` target,
//! a `StructRefHeap`'s backing array) stays marked without tracing *through* the
//! handle — `Value::visit_gc_children` / `mark_if_unmarked` are therefore no-ops for
//! these variants (exactly like `StructRef` / `StackObject`). No write barrier: the
//! arena is re-scanned as a root each collection.

use crate::object::{PinnedViewData, RefKind, StructArrayElem, TypeDesc, Value};
use smallvec::SmallVec;
use std::sync::Arc;

/// A live projection of a value struct stored outside the struct arena.
#[derive(Clone)]
pub(crate) enum StructView {
    Element(StructArrayElem),
    Inline { owner: Value, offset: u32, descriptor: Arc<TypeDesc> },
}
use anyhow::Result;

/// Frame-unwind cleanup for owned native buffers pinned via `PinPtr` when `UnpinPtr`
/// is skipped (for example on exception or fatal unwind).
pub(in crate::exec) type PinCleanup = Box<dyn FnOnce() + Send>;

/// One transient payload. All are immutable after creation (except clearing a
/// pin cleanup once `UnpinPtr` releases it), so a `Value` handle sharing an entry
/// never observes a mutation of its target.
pub(in crate::exec) enum TransientPayload {
    /// `Value::Ref` target descriptor (spec impl-ref-out-in-runtime).
    Ref(RefKind),
    /// `Value::PinnedView` FFI view: keeps `owner` rooted across GC while the
    /// pinned view lives in the frame, and runs `cleanup` on frame unwind if
    /// `UnpinPtr` did not release an owned native buffer.
    PinView {
        data: PinnedViewData,
        owner: Value,
        cleanup: Option<PinCleanup>,
    },
    /// `Value::StructRefHeap` — an array element or an inline class field.
    Struct(StructView),
}

/// One arena entry; `frame_id` = creating frame's id (staleness guard).
struct TransientSlot {
    frame_id: u32,
    payload: TransientPayload,
}

/// Per-`VmContext` transient-value arena. Guarded by a `Mutex` on the context
/// (owner-thread accesses uncontended; the GC scanner reads it at a safepoint).
#[derive(Default)]
pub(in crate::exec) struct TransientArena {
    slots: Vec<TransientSlot>,
    /// Diagnostics: number of transient allocations this run.
    allocs: u64,
}

impl TransientArena {
    /// Current length — captured by `push_frame` as a frame's truncation base.
    #[inline]
    pub(crate) fn base(&self) -> usize {
        self.slots.len()
    }

    /// LIFO free: remove every payload a frame allocated (called by `pop_frame`)
    /// and return any un-released pin cleanups so the caller can run them after
    /// releasing the arena lock.
    #[inline]
    pub(crate) fn truncate(&mut self, base: usize) -> SmallVec<[PinCleanup; 2]> {
        let mut cleanups = SmallVec::new();
        if base < self.slots.len() {
            for slot in self.slots.drain(base..) {
                if let TransientPayload::PinView { cleanup: Some(c), .. } = slot.payload {
                    cleanups.push(c);
                }
            }
        }
        cleanups
    }

    /// Allocate a payload for `frame_id`; returns its arena index (paired with
    /// `frame_id` into a `Value::Variant { idx, frame_id }` handle by the caller).
    #[inline]
    pub(crate) fn alloc(&mut self, frame_id: u32, payload: TransientPayload) -> u32 {
        let idx = self.slots.len() as u32;
        self.slots.push(TransientSlot { frame_id, payload });
        self.allocs += 1;
        idx
    }

    /// Validated shared access to a payload.
    fn with<R>(&self, idx: u32, frame_id: u32, f: impl FnOnce(&TransientPayload) -> R) -> Result<R> {
        let slot = self.slots.get(idx as usize)
            .ok_or_else(|| stale_err(idx, frame_id))?;
        if slot.frame_id != frame_id {
            return Err(stale_err(idx, frame_id));
        }
        Ok(f(&slot.payload))
    }

    /// Clone the `RefKind` behind a `Value::Ref` handle (payload is `Clone`), so the
    /// caller can release the arena lock before touching heap / other locks.
    pub(crate) fn ref_kind(&self, idx: u32, frame_id: u32) -> Result<RefKind> {
        self.with(idx, frame_id, |p| match p {
            TransientPayload::Ref(k) => Ok(k.clone()),
            _ => Err(stale_err(idx, frame_id)),
        })?
    }

    pub(crate) fn pinned_view(&self, idx: u32, frame_id: u32) -> Result<PinnedViewData> {
        self.with(idx, frame_id, |payload| match payload {
            TransientPayload::PinView { data, .. } => Ok(data.clone()),
            _ => Err(stale_err(idx, frame_id)),
        })?
    }

    /// Mark a pinned view as explicitly released by `UnpinPtr`, disarming its
    /// frame-unwind cleanup and returning the view metadata.
    pub(crate) fn release_pinned_view(&mut self, idx: u32, frame_id: u32) -> Result<PinnedViewData> {
        let slot = self.slots.get_mut(idx as usize)
            .ok_or_else(|| stale_err(idx, frame_id))?;
        if slot.frame_id != frame_id {
            return Err(stale_err(idx, frame_id));
        }
        match &mut slot.payload {
            TransientPayload::PinView { data, cleanup, .. } => {
                *cleanup = None;
                Ok(data.clone())
            }
            _ => Err(stale_err(idx, frame_id)),
        }
    }

    /// Release the arena lock before touching the view's storage.
    pub(crate) fn struct_view(&self, idx: u32, frame_id: u32) -> Result<StructView> {
        self.with(idx, frame_id, |p| match p {
            TransientPayload::Struct(view) => Ok(view.clone()),
            _ => Err(stale_err(idx, frame_id)),
        })?
    }

    /// GC root scan: visit every heap `Value` reachable from a live transient
    /// payload (`Ref` targets, `StructRefHeap` backing storage, and `PinView`
    /// owners such as pinned `Value::Str` / `Value::Array`).
    pub(crate) fn scan_roots(&self, visit: &mut dyn FnMut(&Value)) {
        for slot in &self.slots {
            match &slot.payload {
                TransientPayload::Ref(RefKind::Array { gc_ref, .. }) => {
                    visit(&Value::Array(*gc_ref));
                }
                TransientPayload::Ref(RefKind::Field { gc_ref, .. }) => {
                    visit(&Value::Object(*gc_ref));
                }
                TransientPayload::Ref(RefKind::InlineElem { owner, .. }) => {
                    use crate::object::InlineRefOwner;
                    match owner {
                        InlineRefOwner::HeapObject { gc_ref, is_boxed_struct: false } => {
                            visit(&Value::Object(*gc_ref));
                        }
                        InlineRefOwner::HeapObject { gc_ref, is_boxed_struct: true } => {
                            visit(&Value::BoxedStruct(*gc_ref));
                        }
                        InlineRefOwner::StructArray { gc_ref, .. } => {
                            visit(&Value::Array(*gc_ref));
                        }
                        InlineRefOwner::FrameStruct { .. } | InlineRefOwner::StackObject { .. } => {}
                    }
                }
                TransientPayload::Struct(StructView::Element(e)) => visit(&Value::Array(e.arr)),
                TransientPayload::Struct(StructView::Inline { owner, .. }) => visit(owner),
                TransientPayload::PinView { owner, .. } => visit(owner),
                TransientPayload::Ref(RefKind::Stack { .. }) => {}
            }
        }
    }
}

impl Drop for TransientArena {
    fn drop(&mut self) {
        for slot in self.slots.drain(..) {
            if let TransientPayload::PinView { cleanup: Some(c), .. } = slot.payload {
                c();
            }
        }
    }
}

/// Clear diagnostic for a stale / out-of-range transient handle — surfaced instead
/// of silent UB (mirrors the stack / struct arena staleness guards).
fn stale_err(idx: u32, frame_id: u32) -> anyhow::Error {
    anyhow::anyhow!(
        "transient-value handle used after its creating frame exited \
         (idx={idx}, frame_id={frame_id}) — Ref/PinnedView/StructRefHeap \
         lifetime unsound"
    )
}

#[cfg(test)]
#[path = "transient_arena_tests.rs"]
mod transient_arena_tests;
