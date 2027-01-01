//! Frame-scoped linear bump arenas (`StackArena`, `StructArena`, `TransientArena`).

use std::sync::Arc;

use crate::object::{ElemKind, PinnedViewData, RefKind, StructArrayElem, Value};
use crate::exec::call::struct_arena::{StructArena, StructSlotMut, StructSlotRef};
use crate::exec::call::transient_arena::{StructView, TransientArena, TransientPayload};
use super::{OwnerCell, ThreadExecState};

/// LIFO frame-scoped linear bump arenas; owner-thread lock-free, scanned while parked.
pub(super) struct FrameArenas {
    pub(super) stack: OwnerCell<crate::exec::call::stack_alloc::StackArena>,
    pub(super) structs: OwnerCell<StructArena>,
    pub(super) transient: OwnerCell<TransientArena>,
    /// Owner-thread staging slot holding a validated `RefKind` across `pop_frame` when a
    /// `ref`-returning function returns `Value::Ref` into its caller frame.
    pub(super) pending_return_ref: OwnerCell<Option<RefKind>>,
}

impl FrameArenas {
    pub(super) fn new() -> Self {
        Self {
            stack: OwnerCell::new(Default::default()),
            structs: OwnerCell::new(Default::default()),
            transient: OwnerCell::new(Default::default()),
            pending_return_ref: OwnerCell::new(None),
        }
    }
}

impl ThreadExecState {
    // Owner-thread lock-free linear bump arenas; GC scans only while the owner is parked.

    /// Stage a `RefKind` resolved before `pop_frame` so `take_pending_return_ref` can allocate it
    /// in the caller frame's `TransientArena` immediately after `pop_frame`.
    #[inline]
    pub(in crate::exec) fn stage_pending_return_ref(&self, kind: RefKind) {
        self.arenas.pending_return_ref.with_mut(|slot| *slot = Some(kind));
    }

    #[inline]
    pub(in crate::exec) fn take_pending_return_ref(&self) -> Option<RefKind> {
        self.arenas.pending_return_ref.with_mut(Option::take)
    }

    #[inline]
    pub(in crate::exec) fn top_frame_struct_base(&self) -> u32 {
        self.call_stack.with_frames(|frames| frames.last().map_or(0, |f| f.struct_base))
    }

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
    pub(in crate::exec) fn alloc_stack_array(&self, frame_id: u32, elems: Vec<Value>) -> Value {
        let (idx, obj_base, arr_base) = self.arenas.stack.with_mut(|a| {
            let idx = a.alloc_typed_arr(frame_id, crate::object::ElemType::empty(), elems);
            let (o, ar) = a.bases();
            (idx, o, ar)
        });
        self.call_stack
            .record_stack_arena_bases(arena_base(obj_base), arena_base(arr_base));
        Value::StackArray { idx, frame_id }
    }

    /// Bump-allocate a filled non-escaping array directly in the linear slab.
    #[inline]
    pub(in crate::exec) fn alloc_typed_stack_array_filled(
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

    /// Bump-allocate a non-escaping array from an iterator directly in the linear slab.
    #[inline]
    pub(in crate::exec) fn alloc_typed_stack_array_iter(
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
    pub(in crate::exec) fn stack_array_elem_type(
        &self,
        idx: u32,
        frame_id: u32,
    ) -> anyhow::Result<crate::object::ElemType> {
        self.arenas.stack.with(|a| a.arr_elem_type(idx, frame_id))
    }

    /// Borrow the stack object directly from the owner-thread linear slab.
    /// The callback must not reenter the arena or trigger GC.
    #[inline]
    pub(in crate::exec) fn with_stack_object<R>(
        &self, idx: u32, frame_id: u32, f: impl FnOnce(&crate::object::ScriptObject) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.stack.with(|a| a.with_obj(idx, frame_id, f))
    }

    #[inline]
    pub(in crate::exec) fn stack_array_len(&self, idx: u32, frame_id: u32) -> anyhow::Result<usize> {
        self.arenas.stack.with(|a| a.arr_len(idx, frame_id))
    }

    #[inline]
    pub(in crate::exec) fn stack_array_get(
        &self,
        idx: u32,
        frame_id: u32,
        pick_index: impl FnOnce(usize) -> anyhow::Result<usize, crate::exec::ops::object::OpError>,
    ) -> anyhow::Result<anyhow::Result<Value, crate::exec::ops::object::OpError>> {
        self.arenas.stack.with(|a| a.arr_get_with_len(idx, frame_id, pick_index))
    }

    #[inline]
    pub(in crate::exec) fn stack_array_set(
        &self,
        idx: u32,
        frame_id: u32,
        val: Value,
        pick_index: impl FnOnce(usize) -> anyhow::Result<usize, crate::exec::ops::object::OpError>,
    ) -> anyhow::Result<anyhow::Result<(), crate::exec::ops::object::OpError>> {
        self.arenas.stack.with_mut(|a| a.arr_set_with_len(idx, frame_id, val, pick_index))
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::exec) fn with_stack_array<R>(
        &self, idx: u32, frame_id: u32, f: impl FnOnce(&[Value]) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.stack.with(|a| a.with_arr(idx, frame_id, f))
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::exec) fn with_stack_array_mut<R>(
        &self, idx: u32, frame_id: u32, f: impl FnOnce(&mut [Value], crate::object::ArrayMode) -> R,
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
    pub(in crate::exec) fn alloc_struct_descriptor(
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
    pub(in crate::exec) fn alloc_struct(
        &self, frame_id: u32, descriptor: Option<Arc<crate::object::TypeDesc>>, type_name: Arc<str>,
        layout: Arc<crate::object::StructTypeLayout>,
    ) -> Value {
        self.alloc_initialized_struct(frame_id, descriptor, type_name, layout, |_, _| {})
    }

    #[inline]
    pub(in crate::exec) fn alloc_initialized_struct(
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
    pub(in crate::exec) fn with_struct_slot<R>(
        &self, idx: u32, frame_id: u32, read: impl FnOnce(StructSlotRef<'_>) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.structs.with(|a| a.with(idx, frame_id, read))
    }

    #[inline]
    pub(in crate::exec) fn with_struct_slot_mut<R>(
        &self, idx: u32, frame_id: u32, write: impl FnOnce(&mut StructSlotMut<'_>) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.structs.with_mut(|a| a.with_mut(idx, frame_id, write))
    }

    #[inline]
    pub(crate) fn with_struct_bytes_mut<R>(
        &self, idx: u32, frame_id: u32, write: impl FnOnce(&mut [u8]) -> R,
    ) -> anyhow::Result<R> {
        self.arenas.structs.with_mut(|a| a.with_bytes_mut(idx, frame_id, write))
    }

    #[inline]
    pub(in crate::exec) fn struct_ref_leaf(&self, idx: u32, frame_id: u32, offset: u32) -> anyhow::Result<Value> {
        self.arenas.structs.with(|a| a.get_ref(idx, frame_id, offset))
    }

    #[inline]
    pub(in crate::exec) fn set_struct_ref_leaf(
        &self, idx: u32, frame_id: u32, offset: u32, value: Value,
    ) -> anyhow::Result<()> {
        self.arenas.structs.with_mut(|a| a.set_ref(idx, frame_id, offset, value))
    }

    #[inline]
    pub(in crate::exec) fn copy_struct_slots(
        &self, dst: (u32, u32), src: (u32, u32), size: Option<usize>,
    ) -> anyhow::Result<()> {
        self.arenas.structs
            .with_mut(|a| a.copy_slots(dst.0, dst.1, src.0, src.1, size))
    }

    #[inline]
    pub(in crate::exec) fn struct_slots_equal(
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
    pub(in crate::exec) fn alloc_struct_view(&self, frame_id: u32, view: StructView) -> Value {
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
}

pub(super) fn arena_base(len: usize) -> u32 {
    debug_assert!(len <= u32::MAX as usize, "arena length {len} exceeds u32");
    len as u32
}

