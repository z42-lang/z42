//! add-escape-analysis-stack-alloc: per-thread contiguous linear bump arena for
//! escape-analysis-proven non-escaping objects and arrays.
//!
//! # Model
//! The compiler's `IrEscapeAnalysis` pass marks `ObjNew`/`ArrayNew`/`ArrayNewLit`
//! whose result provably does not escape its creating frame with `stack_alloc`.
//! At runtime these objects and arrays bump-allocate directly into per-`VmContext`
//! contiguous slabs (`obj_slab` for 16-byte-aligned object blocks, `val_slab` for
//! stack array elements) — zero `malloc`/`free`, zero GC tracking, and zero lock
//! on owner-thread access.
//!
//! ## Lifetime — LIFO truncation
//! Frames nest (LIFO), so their stack allocations nest too. Each frame records the
//! arena slot lengths at entry (`VmFrame::stack_obj_base` / `stack_arr_base`,
//! stamped by `push_frame`); `pop_frame` truncates back to them, destroying any
//! popped object headers and rewinding both slabs in O(1).
//!
//! ## Diagnostics
//! Every access validates `idx < len` **and** `slot.frame_id == handle.frame_id`.
//! `Z42_STACKALLOC=off` bypasses stack allocation at runtime; `=stats` prints hit counts.

use std::ptr::NonNull;
use std::sync::Arc;

use anyhow::Result;

use crate::object::header::{BlockType, GcBlockHeader, GcWord, BLOCK_ALIGN};
#[cfg(test)]
use crate::object::header::KIND_WORD_OFFSET;
#[cfg(test)]
use crate::object::OwnedObject;
use crate::object::{ArrayMode, ElemKind, ElemType, ObjHeader, ScriptObject, TypeArgs, TypeDesc, Value};

/// Bytes of the trailing meta word on generic / native-backed objects.
const META_BYTES: usize = std::mem::size_of::<*const ()>();

/// 16-byte aligned storage unit matching [`BLOCK_ALIGN`].
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct SlabUnit([u64; 2]);

const _: () = assert!(std::mem::size_of::<SlabUnit>() == BLOCK_ALIGN);
const _: () = assert!(std::mem::align_of::<SlabUnit>() == BLOCK_ALIGN);

/// One stack-allocated object living directly inside [`StackArena::obj_slab`].
struct StackObjSlot {
    frame_id: u32,
    unit_off: u32,
    payload_bytes: u32,
}

/// One frame-owned stack array living directly inside [`StackArena::val_slab`].
#[derive(Clone, Copy)]
struct StackArrSlot {
    frame_id: u32,
    elem_type: ElemType,
    mode: ArrayMode,
    val_off: u32,
    len: u32,
}

/// Per-`VmContext` stack-allocation bump arena. Owner-thread writes lock-free;
/// GC root scanner reads only while the owner is parked.
#[derive(Default)]
pub(in crate::exec) struct StackArena {
    objs: Vec<StackObjSlot>,
    /// Contiguous 16-byte-aligned slab holding `GcBlockHeader + payload` for live stack objects.
    obj_slab: Vec<SlabUnit>,
    arrs: Vec<StackArrSlot>,
    /// Contiguous value slab holding elements of every live stack array.
    val_slab: Vec<Value>,
    /// Diagnostics: number of stack allocations this run (`Z42_STACKALLOC=stats`).
    obj_allocs: u64,
    arr_allocs: u64,
}

// SAFETY: `StackArena` holds owned object headers (whose `TypeDescRef` and `ObjExtras`
// are `Send + Sync`) and `Copy` `Value`s; access is serialized by owner-thread + parked-GC
// protocol just like `FrameStack`.
unsafe impl Send for StackArena {}

impl Drop for StackArena {
    fn drop(&mut self) {
        self.truncate(0, 0);
    }
}

impl StackArena {
    /// Current lengths — captured by `push_frame` as a frame's truncation base.
    #[inline]
    pub(crate) fn bases(&self) -> (usize, usize) {
        (self.objs.len(), self.arrs.len())
    }

    /// LIFO free: destroy popped stack objects and rewind both bump slabs in O(1).
    #[inline]
    pub(crate) fn truncate(&mut self, obj_base: usize, arr_base: usize) {
        if obj_base < self.objs.len() {
            let unit_base = self.objs[obj_base].unit_off as usize;
            let slab_ptr = self.obj_slab.as_mut_ptr().cast::<u8>();
            for slot in &self.objs[obj_base..] {
                // SAFETY: each live `StackObjSlot` was initialized with a valid `GcBlockHeader`
                // and `ObjHeader::install` at `unit_off * 16`, and is destroyed exactly once here.
                unsafe {
                    let hdr = NonNull::new_unchecked(slab_ptr.add(slot.unit_off as usize * BLOCK_ALIGN));
                    let obj = ScriptObject::from_block(hdr, slot.payload_bytes as usize);
                    let _ = ScriptObject::destroy(obj);
                }
            }
            self.obj_slab.truncate(unit_base);
            self.objs.truncate(obj_base);
        }
        if arr_base < self.arrs.len() {
            let val_base = self.arrs[arr_base].val_off as usize;
            self.val_slab.truncate(val_base);
            self.arrs.truncate(arr_base);
        }
    }

    /// Bump-allocate a stack instance directly inside `obj_slab` with zero `malloc`/`free`.
    #[inline]
    pub(crate) fn alloc_instance(
        &mut self,
        frame_id: u32,
        type_desc: Arc<TypeDesc>,
        type_args: TypeArgs,
    ) -> u32 {
        let field_bytes = type_desc.object_bytes_len();
        let has_meta = !type_args.is_empty();
        let payload = field_bytes + if has_meta { META_BYTES } else { 0 };
        debug_assert!(payload <= u32::MAX as usize);

        let total_bytes = GcBlockHeader::DATA_OFFSET + payload;
        let units = total_bytes.div_ceil(BLOCK_ALIGN);
        let unit_off = self.obj_slab.len();
        self.obj_slab.resize(unit_off + units, SlabUnit([0, 0]));

        // SAFETY: `hdr` points to `units * 16` zeroed, 16-byte-aligned bytes exclusively owned
        // inside `self.obj_slab`. Initializing `GcWord` + `ObjHeader` mirrors `OwnedObject::new_instance`.
        unsafe {
            let hdr_ptr = self
                .obj_slab
                .as_mut_ptr()
                .add(unit_off)
                .cast::<GcBlockHeader>();
            let word = &(*hdr_ptr).word;
            word.size.store(payload as u32, std::sync::atomic::Ordering::Relaxed);
            word.type_tag.store(
                GcWord::pack_tag(BlockType::Object, 0),
                std::sync::atomic::Ordering::Relaxed,
            );
            if has_meta {
                (*hdr_ptr).set_obj_meta();
            }
            let hdr_nn = NonNull::new_unchecked(hdr_ptr.cast::<u8>());
            ObjHeader::install(hdr_nn, type_desc);
            let obj = &mut *ScriptObject::from_block(hdr_nn, payload);
            obj.install_type_args(type_args);
        }

        let idx = self.objs.len() as u32;
        self.objs.push(StackObjSlot {
            frame_id,
            unit_off: unit_off as u32,
            payload_bytes: payload as u32,
        });
        self.obj_allocs += 1;
        idx
    }

    /// Move a pre-constructed [`OwnedObject`] into `obj_slab` (test helper).
    #[cfg(test)]
    #[inline]
    pub(crate) fn alloc_obj(&mut self, frame_id: u32, obj: OwnedObject) -> u32 {
        let payload = obj.payload_len() + if obj.has_meta() { META_BYTES } else { 0 };
        let has_meta = obj.has_meta();
        let detached = obj.into_detached();

        let total_bytes = GcBlockHeader::DATA_OFFSET + payload;
        let units = total_bytes.div_ceil(BLOCK_ALIGN);
        let unit_off = self.obj_slab.len();
        self.obj_slab.resize(unit_off + units, SlabUnit([0, 0]));

        // SAFETY: moves the constructed type word and payload bytes (including optional meta word
        // / `ObjExtras` box pointer) verbatim into `obj_slab`; `detached` is dropped as raw memory
        // without running `ScriptObject::destroy` (same ownership transfer as `OwnedObject::ensure_meta`).
        unsafe {
            let dst_hdr = self
                .obj_slab
                .as_mut_ptr()
                .add(unit_off)
                .cast::<GcBlockHeader>();
            let word = &(*dst_hdr).word;
            word.size.store(payload as u32, std::sync::atomic::Ordering::Relaxed);
            word.type_tag.store(
                GcWord::pack_tag(BlockType::Object, 0),
                std::sync::atomic::Ordering::Relaxed,
            );
            if has_meta {
                (*dst_hdr).set_obj_meta();
            }
            let src_bytes = detached.header_ptr().cast::<u8>().as_ptr();
            let dst_bytes = dst_hdr.cast::<u8>();
            std::ptr::copy_nonoverlapping(
                src_bytes.add(KIND_WORD_OFFSET),
                dst_bytes.add(KIND_WORD_OFFSET),
                std::mem::size_of::<usize>(),
            );
            std::ptr::copy_nonoverlapping(
                detached.payload_ptr(),
                dst_bytes.add(GcBlockHeader::DATA_OFFSET),
                payload,
            );
        }
        drop(detached);

        let idx = self.objs.len() as u32;
        self.objs.push(StackObjSlot {
            frame_id,
            unit_off: unit_off as u32,
            payload_bytes: payload as u32,
        });
        self.obj_allocs += 1;
        idx
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn alloc_arr(&mut self, frame_id: u32, elems: Vec<Value>) -> u32 {
        self.alloc_typed_arr(frame_id, ElemType::empty(), elems)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn alloc_typed_arr(
        &mut self,
        frame_id: u32,
        elem_type: ElemType,
        elems: Vec<Value>,
    ) -> u32 {
        self.alloc_typed_arr_iter(frame_id, elem_type, elem_type.kind(), elems.into_iter())
    }

    /// Bump-allocate a filled stack array directly into `val_slab` (zero intermediate `Vec`).
    #[inline]
    pub(crate) fn alloc_typed_arr_filled(
        &mut self,
        frame_id: u32,
        elem_type: ElemType,
        kind: ElemKind,
        len: usize,
        fill: Value,
    ) -> u32 {
        let val_off = self.val_slab.len();
        let mode = ArrayMode::of_kind(kind);
        self.val_slab.resize(val_off + len, mode.stored_value(fill));
        self.record_arr(frame_id, elem_type, mode, val_off)
    }

    /// Bump-allocate a stack array from an exact-size iterator directly into `val_slab`.
    #[inline]
    pub(crate) fn alloc_typed_arr_iter(
        &mut self,
        frame_id: u32,
        elem_type: ElemType,
        kind: ElemKind,
        elems: impl ExactSizeIterator<Item = Value>,
    ) -> u32 {
        let val_off = self.val_slab.len();
        let mode = ArrayMode::of_kind(kind);
        self.val_slab.extend(elems.map(|v| mode.stored_value(v)));
        self.record_arr(frame_id, elem_type, mode, val_off)
    }

    #[inline]
    fn record_arr(&mut self, frame_id: u32, elem_type: ElemType, mode: ArrayMode, val_off: usize) -> u32 {
        let idx = self.arrs.len() as u32;
        self.arrs.push(StackArrSlot {
            frame_id,
            elem_type,
            mode,
            val_off: val_off as u32,
            len: (self.val_slab.len() - val_off) as u32,
        });
        self.arr_allocs += 1;
        idx
    }

    /// Validated shared access to a stack object.
    #[inline]
    pub fn with_obj<R>(
        &self,
        idx: u32,
        frame_id: u32,
        f: impl FnOnce(&ScriptObject) -> R,
    ) -> Result<R> {
        let slot = self
            .objs
            .get(idx as usize)
            .ok_or_else(|| stack_stale_err("object", idx, frame_id))?;
        if slot.frame_id != frame_id {
            return Err(stack_stale_err("object", idx, frame_id));
        }
        // SAFETY: `self` is borrowed immutably so `obj_slab` cannot reallocate during `f`.
        // The slot holds a valid constructed `ScriptObject` at `unit_off * 16`.
        let obj = unsafe {
            let hdr = NonNull::new_unchecked(
                self.obj_slab
                    .as_ptr()
                    .add(slot.unit_off as usize)
                    .cast::<u8>()
                    .cast_mut(),
            );
            &*ScriptObject::from_block(hdr, slot.payload_bytes as usize)
        };
        Ok(f(obj))
    }

    #[inline]
    fn arr_slot(&self, idx: u32, frame_id: u32) -> Result<StackArrSlot> {
        let slot = self
            .arrs
            .get(idx as usize)
            .ok_or_else(|| stack_stale_err("array", idx, frame_id))?;
        if slot.frame_id != frame_id {
            return Err(stack_stale_err("array", idx, frame_id));
        }
        Ok(*slot)
    }

    #[inline]
    pub fn with_arr<R>(&self, idx: u32, frame_id: u32, f: impl FnOnce(&[Value]) -> R) -> Result<R> {
        let slot = self.arr_slot(idx, frame_id)?;
        let start = slot.val_off as usize;
        Ok(f(&self.val_slab[start..start + slot.len as usize]))
    }

    #[inline]
    pub fn arr_elem_type(&self, idx: u32, frame_id: u32) -> Result<ElemType> {
        Ok(self.arr_slot(idx, frame_id)?.elem_type)
    }

    #[inline]
    pub fn with_arr_mut<R>(
        &mut self,
        idx: u32,
        frame_id: u32,
        f: impl FnOnce(&mut [Value], ArrayMode) -> R,
    ) -> Result<R> {
        let slot = self.arr_slot(idx, frame_id)?;
        let start = slot.val_off as usize;
        let end = start + slot.len as usize;
        Ok(f(&mut self.val_slab[start..end], slot.mode))
    }

    /// GC root scan: visit every heap `Value` reachable from live stack objects and arrays.
    pub(crate) fn scan_roots(&self, visit: &mut dyn FnMut(&Value)) {
        let slab_ptr = self.obj_slab.as_ptr().cast::<u8>().cast_mut();
        for slot in &self.objs {
            // SAFETY: every live slot holds a valid constructed `ScriptObject` at `unit_off * 16`.
            let obj = unsafe {
                let hdr = NonNull::new_unchecked(slab_ptr.add(slot.unit_off as usize * BLOCK_ALIGN));
                &*ScriptObject::from_block(hdr, slot.payload_bytes as usize)
            };
            obj.visit_refs(visit);
        }
        for value in &self.val_slab {
            visit(value);
        }
    }
}

/// Clear diagnostic for a stale / out-of-range stack handle — the escape-analysis
/// optimization's one dangerous failure mode, surfaced instead of silent UB.
fn stack_stale_err(kind: &str, idx: u32, frame_id: u32) -> anyhow::Error {
    anyhow::anyhow!(
        "stack-alloc {kind} handle used after its creating frame exited \
         (idx={idx}, frame_id={frame_id}) — escape analysis miscompiled; \
         run with Z42_STACKALLOC=off to confirm and bisect"
    )
}

// ── Runtime toggle / diagnostics ────────────────────────────────────────────────

/// Resolved by the facade; execution never interprets process configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackAllocPolicy { On, Off, Stats }

/// Whether this VM permits interpreter stack-allocation hints.
#[inline]
pub fn stack_alloc_enabled(ctx: &crate::vm::VmContext) -> bool {
    ctx.core().exec().stack_alloc != StackAllocPolicy::Off
}

/// Whether this VM requests the existing stack-allocation statistics.
#[inline]
pub fn stats_enabled(ctx: &crate::vm::VmContext) -> bool {
    ctx.core().exec().stack_alloc == StackAllocPolicy::Stats
}

#[cfg(test)]
#[path = "stack_alloc_tests.rs"]
mod stack_alloc_tests;
