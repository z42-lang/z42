//! add-struct-value-semantics: per-`VmContext` contiguous linear bump arena for
//! blob value types (multi-field structs stored inline, not as GC heap objects).
//!
//! # Model
//! A value-struct local/temp/param lives as a **byte blob** in this per-context
//! linear bump arena (`byte_slab` for primitive leaves, `ref_slab` for reference
//! leaves); registers hold a `Value::StructRef { idx, frame_id }` handle into it.
//! Field access reads/writes leaves at compile-time-baked byte offsets;
//! assignment/param/return copy the blob (value semantics). No per-struct
//! `malloc`/`free`, no GC heap object, and no lock on owner-thread access.
//!
//! Mirrors [`super::stack_alloc::StackArena`] (per-context, LIFO-truncated at
//! `pop_frame`, `frame_id` staleness guard) — see that module for the rationale
//! on per-context (not per-frame) arenas and the LIFO lifetime contract.
//!
//! ## Primitives vs. reference leaves (A-use)
//! Primitive leaves (`int`/`bool`/`char`/`double`/…) are stored **byte-packed**
//! in `byte_slab` at their layout offset — this is the γ byte-density goal.
//! Reference leaves (`string` / object / array fields) live as real `Value`s in
//! the parallel contiguous `ref_slab`, ordered by the type's reference bitmap
//! ([`StructTypeLayout::ref_offsets`]).
//!
//! ## GC: no write barrier needed (A-use P1 scope)
//! The struct arena is scanned as a **GC root** every collection (`scan_roots`
//! is wired into the mark + categorized root scanners in `threads/roots.rs`,
//! running while the owner mutator is parked).

use crate::object::{StructTypeLayout, TypeDesc, Value};
use anyhow::Result;
use std::ptr::NonNull;
use std::sync::Arc;

/// Type metadata stored per struct slot.
///
/// The common runtime path (`Descriptor`) retains only the single `Arc<TypeDesc>`
/// that already owns both the type name and `StructTypeLayout`, avoiding two
/// redundant `Arc` clone/drop pairs per struct allocation.
enum SlotTypeMeta {
    Descriptor {
        descriptor: Arc<TypeDesc>,
        /// Borrowed from `descriptor`'s immutable `StructTypeLayout` (`Arc` owned by `descriptor`).
        layout: NonNull<StructTypeLayout>,
    },
    Owned {
        type_name: Arc<str>,
        layout: Arc<StructTypeLayout>,
    },
}

// SAFETY: `Descriptor::layout` points into the immutable `StructTypeLayout` (`Sync`)
// owned by `Descriptor::descriptor: Arc<TypeDesc>`.
unsafe impl Send for SlotTypeMeta {}

impl SlotTypeMeta {
    #[inline]
    fn type_name(&self) -> &str {
        match self {
            Self::Descriptor { descriptor, .. } => descriptor.name.as_str(),
            Self::Owned { type_name, .. } => type_name,
        }
    }

    #[inline]
    fn shared_name(&self) -> Arc<str> {
        match self {
            Self::Descriptor { descriptor, .. } => descriptor.shared_name(),
            Self::Owned { type_name, .. } => Arc::clone(type_name),
        }
    }

    #[inline]
    fn layout(&self) -> &StructTypeLayout {
        match self {
            // SAFETY: `descriptor` owns the `Arc<StructTypeLayout>` for at least `&self`.
            Self::Descriptor { layout, .. } => unsafe { layout.as_ref() },
            Self::Owned { layout, .. } => layout,
        }
    }

    #[inline]
    fn descriptor(&self) -> Option<&Arc<TypeDesc>> {
        match self {
            Self::Descriptor { descriptor, .. } => Some(descriptor),
            Self::Owned { .. } => None,
        }
    }
}

/// Compact per-slot header stored in `StructArena::slots`.
/// All primitive bytes and reference leaves live in contiguous bump slabs.
pub(in crate::exec) struct StructSlot {
    frame_id: u32,
    byte_off: u32,
    byte_len: u32,
    ref_off: u32,
    ref_len: u32,
    meta: SlotTypeMeta,
}

impl StructSlot {
    #[inline]
    fn byte_range(&self) -> std::ops::Range<usize> {
        let start = self.byte_off as usize;
        start..start + self.byte_len as usize
    }

    #[inline]
    fn ref_range(&self) -> std::ops::Range<usize> {
        let start = self.ref_off as usize;
        start..start + self.ref_len as usize
    }

    #[inline]
    fn is_reference_union(&self) -> bool {
        self.ref_len != 0 && self.meta.type_name().starts_with("$union.")
    }
}

/// Shared view of one live value-struct slot inside [`StructArena`].
pub(in crate::exec) struct StructSlotRef<'a> {
    pub(crate) type_name: &'a str,
    pub(crate) bytes: &'a [u8],
    pub(crate) refs: &'a [Value],
    pub(crate) layout: &'a StructTypeLayout,
    pub(crate) descriptor: Option<&'a Arc<TypeDesc>>,
    meta: &'a SlotTypeMeta,
}

impl<'a> StructSlotRef<'a> {
    #[inline]
    pub(crate) fn is_reference_union(&self) -> bool {
        !self.refs.is_empty() && self.type_name.starts_with("$union.")
    }

    #[inline]
    pub(crate) fn shared_name(&self) -> Arc<str> {
        self.meta.shared_name()
    }

    #[inline]
    pub(crate) fn shared_layout(&self) -> Option<Arc<StructTypeLayout>> {
        match self.meta {
            SlotTypeMeta::Descriptor { descriptor, .. } => descriptor.struct_layout(),
            SlotTypeMeta::Owned { layout, .. } => Some(Arc::clone(layout)),
        }
    }
}

/// Mutable view of one live value-struct slot inside [`StructArena`].
pub(in crate::exec) struct StructSlotMut<'a> {
    pub(crate) type_name: &'a str,
    pub(crate) bytes: &'a mut [u8],
    pub(crate) refs: &'a mut [Value],
    pub(crate) layout: &'a StructTypeLayout,
    pub(crate) descriptor: Option<&'a Arc<TypeDesc>>,
    meta: &'a SlotTypeMeta,
}

impl<'a> StructSlotMut<'a> {
    #[inline]
    pub(crate) fn as_ref(&self) -> StructSlotRef<'_> {
        StructSlotRef {
            type_name: self.type_name,
            bytes: self.bytes,
            refs: self.refs,
            layout: self.layout,
            descriptor: self.descriptor,
            meta: self.meta,
        }
    }
}

#[derive(Default)]
pub(in crate::exec) struct StructArena {
    slots: Vec<StructSlot>,
    /// Contiguous bump buffer holding primitive bytes for every live struct slot.
    byte_slab: Vec<u8>,
    /// Contiguous bump buffer holding reference leaves for every live struct slot.
    ref_slab: Vec<Value>,
    /// Indices of the slots that hold reference leaves, ascending. The root scan visits
    /// those alone, so a frame that allocated nothing but primitive blobs costs a collection
    /// nothing, however long it has been running.
    with_refs: Vec<u32>,
    /// Diagnostics: number of struct allocations this run.
    allocs: u64,
}

impl StructArena {
    /// Current length — captured by `push_frame` as a frame's truncation base.
    #[inline]
    pub(crate) fn base(&self) -> usize {
        self.slots.len()
    }

    /// LIFO free: drop every blob a frame allocated (called by `pop_frame`) in O(1)
    /// without per-slot heap deallocations.
    #[inline]
    pub(crate) fn truncate(&mut self, base: usize) {
        if base < self.slots.len() {
            let first = &self.slots[base];
            let byte_base = first.byte_off as usize;
            let ref_base = first.ref_off as usize;
            self.byte_slab.truncate(byte_base);
            self.ref_slab.truncate(ref_base);
            self.slots.truncate(base);
            self.with_refs
                .truncate(self.with_refs.partition_point(|&idx| idx < base as u32));
        }
    }

    /// Allocate a slot backed by a loaded [`TypeDesc`] whose struct layout is present,
    /// retaining only one `Arc<TypeDesc>` (zero redundant name/layout clones).
    /// Returns `None` if `descriptor` has no struct layout.
    #[inline]
    pub(crate) fn alloc_descriptor(
        &mut self,
        frame_id: u32,
        descriptor: Arc<TypeDesc>,
        initialize: impl FnOnce(&mut [u8], &mut [Value]),
    ) -> Option<u32> {
        let (layout_ptr, byte_len, ref_len) = {
            let layout = descriptor.struct_layout_ref()?;
            (NonNull::from(layout), layout.size, layout.ref_count())
        };
        Some(self.alloc_inner(
            frame_id,
            byte_len,
            ref_len,
            SlotTypeMeta::Descriptor {
                descriptor,
                layout: layout_ptr,
            },
            initialize,
        ))
    }

    /// Start from zero bytes and null reference leaves. Initialize the payload
    /// before publishing the slot.
    #[inline]
    pub(crate) fn alloc(
        &mut self,
        frame_id: u32,
        descriptor: Option<Arc<TypeDesc>>,
        type_name: Arc<str>,
        layout: Arc<StructTypeLayout>,
        initialize: impl FnOnce(&mut [u8], &mut [Value]),
    ) -> u32 {
        if let Some(td) = descriptor {
            if td
                .struct_layout_arc_ref()
                .is_some_and(|l| Arc::ptr_eq(l, &layout))
                && td.name.as_str() == type_name.as_ref()
            {
                if let Some(idx) = self.alloc_descriptor(frame_id, td, initialize) {
                    return idx;
                }
                unreachable!("verified struct_layout_arc_ref is Some")
            }
        }
        let byte_len = layout.size;
        let ref_len = layout.ref_count();
        self.alloc_inner(
            frame_id,
            byte_len,
            ref_len,
            SlotTypeMeta::Owned { type_name, layout },
            initialize,
        )
    }

    #[inline]
    fn alloc_inner(
        &mut self,
        frame_id: u32,
        byte_len: usize,
        ref_len: usize,
        meta: SlotTypeMeta,
        initialize: impl FnOnce(&mut [u8], &mut [Value]),
    ) -> u32 {
        let idx = self.slots.len() as u32;
        let byte_off = self.byte_slab.len();
        self.byte_slab.resize(byte_off + byte_len, 0);
        let ref_off = self.ref_slab.len();
        if ref_len != 0 {
            self.ref_slab.resize(ref_off + ref_len, Value::Null);
            self.with_refs.push(idx);
        }
        initialize(
            &mut self.byte_slab[byte_off..byte_off + byte_len],
            &mut self.ref_slab[ref_off..ref_off + ref_len],
        );
        self.slots.push(StructSlot {
            frame_id,
            byte_off: byte_off as u32,
            byte_len: byte_len as u32,
            ref_off: ref_off as u32,
            ref_len: ref_len as u32,
            meta,
        });
        self.allocs += 1;
        idx
    }

    /// Validated shared access to a blob.
    #[inline]
    pub(crate) fn with<R>(
        &self,
        idx: u32,
        frame_id: u32,
        f: impl FnOnce(StructSlotRef<'_>) -> R,
    ) -> Result<R> {
        let slot = self
            .slots
            .get(idx as usize)
            .ok_or_else(|| stale_err(idx, frame_id))?;
        if slot.frame_id != frame_id {
            return Err(stale_err(idx, frame_id));
        }
        let view = StructSlotRef {
            type_name: slot.meta.type_name(),
            bytes: &self.byte_slab[slot.byte_range()],
            refs: &self.ref_slab[slot.ref_range()],
            layout: slot.meta.layout(),
            descriptor: slot.meta.descriptor(),
            meta: &slot.meta,
        };
        Ok(f(view))
    }

    /// Validated mutable access to a blob.
    #[inline]
    pub(crate) fn with_mut<R>(
        &mut self,
        idx: u32,
        frame_id: u32,
        f: impl FnOnce(&mut StructSlotMut<'_>) -> R,
    ) -> Result<R> {
        let slot = self
            .slots
            .get(idx as usize)
            .ok_or_else(|| stale_err(idx, frame_id))?;
        if slot.frame_id != frame_id {
            return Err(stale_err(idx, frame_id));
        }
        let br = slot.byte_range();
        let rr = slot.ref_range();
        let mut view = StructSlotMut {
            type_name: slot.meta.type_name(),
            bytes: &mut self.byte_slab[br],
            refs: &mut self.ref_slab[rr],
            layout: slot.meta.layout(),
            descriptor: slot.meta.descriptor(),
            meta: &slot.meta,
        };
        Ok(f(&mut view))
    }

    /// Validated shared access to primitive bytes only.
    #[inline]
    pub(crate) fn with_bytes<R>(
        &self,
        idx: u32,
        frame_id: u32,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R> {
        let slot = self
            .slots
            .get(idx as usize)
            .ok_or_else(|| stale_err(idx, frame_id))?;
        if slot.frame_id != frame_id {
            return Err(stale_err(idx, frame_id));
        }
        Ok(f(&self.byte_slab[slot.byte_range()]))
    }

    /// Validated mutable access to primitive bytes only.
    #[inline]
    pub(crate) fn with_bytes_mut<R>(
        &mut self,
        idx: u32,
        frame_id: u32,
        f: impl FnOnce(&mut [u8]) -> R,
    ) -> Result<R> {
        let slot = self
            .slots
            .get(idx as usize)
            .ok_or_else(|| stale_err(idx, frame_id))?;
        if slot.frame_id != frame_id {
            return Err(stale_err(idx, frame_id));
        }
        let br = slot.byte_range();
        Ok(f(&mut self.byte_slab[br]))
    }

    /// Read a reference leaf (`string`/object/array field) at `byte_off` of blob
    /// `idx`, returning a copy of the held `Value`.
    #[inline]
    pub(crate) fn get_ref(&self, idx: u32, frame_id: u32, byte_off: u32) -> Result<Value> {
        self.with(idx, frame_id, |s| {
            let ri = s.layout.ref_index(byte_off).ok_or_else(|| {
                anyhow::anyhow!("struct ref leaf at byte offset {byte_off} not in type layout")
            })?;
            Ok(s.refs[ri])
        })?
    }

    /// Write a reference leaf at `byte_off` of blob `idx` (in place; the lvalue
    /// write). No write barrier: the arena is a GC root (see module docs).
    #[inline]
    pub(crate) fn set_ref(
        &mut self,
        idx: u32,
        frame_id: u32,
        byte_off: u32,
        val: Value,
    ) -> Result<()> {
        self.with_mut(idx, frame_id, |s| {
            let ri = s.layout.ref_index(byte_off).ok_or_else(|| {
                anyhow::anyhow!("struct ref leaf at byte offset {byte_off} not in type layout")
            })?;
            s.refs[ri] = val;
            Ok(())
        })?
    }

    /// Compare two validated struct slots for value equality.
    #[inline]
    pub(crate) fn slots_equal(
        &self,
        lhs: (u32, u32),
        rhs: (u32, u32),
        same_type: bool,
    ) -> Result<bool> {
        let a = self
            .slots
            .get(lhs.0 as usize)
            .ok_or_else(|| stale_err(lhs.0, lhs.1))?;
        if a.frame_id != lhs.1 {
            return Err(stale_err(lhs.0, lhs.1));
        }
        let b = self
            .slots
            .get(rhs.0 as usize)
            .ok_or_else(|| stale_err(rhs.0, rhs.1))?;
        if b.frame_id != rhs.1 {
            return Err(stale_err(rhs.0, rhs.1));
        }
        Ok((same_type || a.meta.type_name() == b.meta.type_name())
            && self.byte_slab[a.byte_range()] == self.byte_slab[b.byte_range()]
            && self.ref_slab[a.ref_range()] == self.ref_slab[b.ref_range()])
    }

    /// Copy blob `src` into blob `dst` (both pre-allocated, same type) directly within
    /// the contiguous byte and ref slabs with zero intermediate allocation.
    pub(crate) fn copy_slots(
        &mut self,
        dst_idx: u32,
        dst_frame_id: u32,
        src_idx: u32,
        src_frame_id: u32,
        static_size: Option<usize>,
    ) -> Result<()> {
        let (src_bo, src_bl, src_ro, src_rl, dst_bo, dst_bl, dst_ro, dst_rl) = {
            let s = self
                .slots
                .get(src_idx as usize)
                .ok_or_else(|| stale_err(src_idx, src_frame_id))?;
            if s.frame_id != src_frame_id {
                return Err(stale_err(src_idx, src_frame_id));
            }
            let d = self
                .slots
                .get(dst_idx as usize)
                .ok_or_else(|| stale_err(dst_idx, dst_frame_id))?;
            if d.frame_id != dst_frame_id {
                return Err(stale_err(dst_idx, dst_frame_id));
            }
            if (s.is_reference_union() || d.is_reference_union())
                && (s.meta.type_name() != d.meta.type_name()
                    || s.byte_len != d.byte_len
                    || s.ref_len != d.ref_len)
            {
                anyhow::bail!(
                    "incompatible union slots for `{}` and `{}`",
                    s.meta.type_name(),
                    d.meta.type_name()
                );
            }
            if let Some(size) = static_size {
                Self::check_copy_invariant(s, d, size)?;
            } else if s.meta.type_name() != d.meta.type_name()
                || (!std::ptr::eq(s.meta.layout(), d.meta.layout())
                    && s.meta.layout() != d.meta.layout())
            {
                anyhow::bail!(
                    "StructCopyDynamic: incompatible layouts for `{}` and `{}`",
                    s.meta.type_name(),
                    d.meta.type_name()
                );
            }
            (
                s.byte_off as usize,
                s.byte_len as usize,
                s.ref_off as usize,
                s.ref_len as usize,
                d.byte_off as usize,
                d.byte_len as usize,
                d.ref_off as usize,
                d.ref_len as usize,
            )
        };
        if src_idx == dst_idx {
            return Ok(());
        }
        let n = src_bl.min(dst_bl);
        if n != 0 {
            self.byte_slab.copy_within(src_bo..src_bo + n, dst_bo);
        }
        let rn = src_rl.min(dst_rl);
        if rn != 0 {
            self.ref_slab.copy_within(src_ro..src_ro + rn, dst_ro);
        }
        Ok(())
    }

    #[inline]
    fn check_copy_invariant(src: &StructSlot, dst: &StructSlot, size: usize) -> Result<()> {
        #[cfg(debug_assertions)]
        {
            if src.byte_len != dst.byte_len || src.ref_len != dst.ref_len {
                anyhow::bail!(
                    "StructCopy between blobs of different shape — `{}` is {} byte(s) / {} ref(s) \
                     but `{}` is {} byte(s) / {} ref(s). StructCopy's invariant is that both \
                     blobs are the same type; copying anyway would silently truncate. This is a \
                     compiler or type-layout bug, not user code (release builds copy min(..) \
                     rather than raising).",
                    src.meta.type_name(),
                    src.byte_len,
                    src.ref_len,
                    dst.meta.type_name(),
                    dst.byte_len,
                    dst.ref_len,
                );
            }
            if size != dst.byte_len as usize {
                anyhow::bail!(
                    "StructCopy size skew — the compiler encoded {size} byte(s) for `{}`, but the \
                     runtime layout says {}. The two disagree about this struct's size, which is \
                     how instantiated-generic layout splits have shown up before. This is a \
                     compiler or type-layout bug, not user code (release builds ignore the \
                     encoded size entirely).",
                    dst.meta.type_name(),
                    dst.byte_len,
                );
            }
        }
        #[cfg(not(debug_assertions))]
        {
            let _ = (src, dst, size);
        }
        Ok(())
    }

    /// GC root scan: visit every reference leaf of every live blob that has any, so heap
    /// refs held in value structs stay marked. Primitive blobs are not in `with_refs` and
    /// are never visited.
    pub(crate) fn scan_roots(&self, visit: &mut dyn FnMut(&Value)) {
        for &idx in &self.with_refs {
            let slot = &self.slots[idx as usize];
            let refs = &self.ref_slab[slot.ref_range()];
            if slot.is_reference_union() {
                for value in refs.iter().filter(|value| !matches!(value, Value::Null)) {
                    visit(value);
                }
                continue;
            }
            for v in refs {
                visit(v);
            }
        }
    }
}

/// Clear diagnostic for a stale / out-of-range struct handle — surfaced instead
/// of silent UB (mirrors the stack-arena staleness guard).
fn stale_err(idx: u32, frame_id: u32) -> anyhow::Error {
    anyhow::anyhow!(
        "struct-value handle used after its creating frame exited \
         (idx={idx}, frame_id={frame_id}) — value-struct lifetime unsound"
    )
}

#[cfg(test)]
#[path = "struct_arena_tests.rs"]
mod struct_arena_tests;
