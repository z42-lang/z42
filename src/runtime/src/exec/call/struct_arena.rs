//! add-struct-value-semantics: per-`VmContext` byte arena for blob value types
//! (multi-field structs stored inline, not as GC heap objects).
//!
//! # Model
//! A value-struct local/temp/param lives as a **byte blob** in this per-context
//! arena; registers hold a `Value::StructRef { idx, frame_id }` handle into it.
//! Field access reads/writes leaves at compile-time-baked byte offsets;
//! assignment/param/return copy the blob (value semantics). No GC heap object, no
//! per-struct allocation lock / mark / sweep.
//!
//! Mirrors [`super::stack_alloc::StackArena`] (per-context, LIFO-truncated at
//! `pop_frame`, `frame_id` staleness guard) — see that module for the rationale
//! on per-context (not per-frame) arenas and the LIFO lifetime contract.
//!
//! ## Primitives vs. reference leaves (A-use)
//! Primitive leaves (`int`/`bool`/`char`/`double`/…) are stored **byte-packed**
//! in `StructSlot::bytes` at their layout offset — this is the γ byte-density
//! goal. Reference leaves (`string` / object / array fields) are **not** stored
//! as raw handle bytes inside the `[u8]` blob (that would be memory-unsafe in
//! Rust: an `Arc<str>` / `ArrRef` is a managed value whose refcount the byte Vec
//! could not clone/drop, and a moving GC could not rewrite). Instead they live as
//! real `Value`s in a parallel [`StructSlot::refs`] side-slice, ordered by the
//! type's reference bitmap ([`StructTypeLayout::ref_offsets`]). This gives:
//!   * correct per-kind clone/drop on copy (`Value::clone` = `Arc::clone` for
//!     strings, handle copy for objects/arrays);
//!   * trivial, safe GC root scanning (walk the `refs` slice — see `scan_roots`).
//!
//! ## GC: no write barrier needed (A-use P1 scope)
//! The struct arena is scanned as a **GC root** every collection (`scan_roots`
//! is wired into the mark + categorized root scanners in `context`, exactly
//! like `stack_alloc`). References stored into an arena blob are therefore always
//! re-marked, so writing one needs no write barrier. Write barriers are only for
//! references stored into *heap* objects (which are not re-scanned as roots) —
//! that is P3 (struct inlined into a heap object / array), not P1 local structs.

use crate::object::{StructTypeLayout, TypeDesc, Value};
use anyhow::Result;
use std::sync::Arc;

/// One value-struct blob. `frame_id` = creating frame's id (staleness guard);
/// `type_name` = FQ value-type name; `bytes` = byte-packed primitive leaves;
/// `refs` = reference leaves as `Value`s (see module docs); `layout` = shared type layout
/// (offset→ref-index + copy); `descriptor` = the loaded type the layout came from, when there
/// is one — boxing takes the type from there instead of looking the name up again.
pub(in crate::exec) struct StructSlot {
    frame_id: u32,
    pub(crate) type_name: Arc<str>,
    pub(crate) bytes: StructBytes,
    pub(crate) refs: Box<[Value]>,
    pub(crate) layout: Arc<StructTypeLayout>,
    pub(crate) descriptor: Option<Arc<TypeDesc>>,
}

impl StructSlot {
    pub(crate) fn is_reference_union(&self) -> bool {
        !self.refs.is_empty() && self.type_name.starts_with("$union.")
    }
}

/// Per-`VmContext` value-struct byte arena. Guarded by a `Mutex` on the context
/// (owner-thread accesses uncontended; GC scanner reads it at a safepoint).
/// A blob's primitive bytes. Up to [`INLINE_BYTES`] live in the slot itself; a larger blob goes
/// to the heap. Most value structs are small, and this saves an allocation each time one
/// is constructed, copied out or unboxed.
#[derive(Clone, Debug)]
pub(in crate::exec) enum StructBytes {
    Inline(u8, [u8; INLINE_BYTES]),
    Heap(Box<[u8]>),
}

/// The bytes a slot keeps inline; chosen to cover the common two-reference and four-integer
/// shapes without growing the slot.
const INLINE_BYTES: usize = 16;

impl StructBytes {
    fn zeroed(len: usize) -> Self {
        if len <= INLINE_BYTES {
            Self::Inline(len as u8, [0; INLINE_BYTES])
        } else {
            Self::Heap(vec![0u8; len].into_boxed_slice())
        }
    }

    #[cfg(test)]
    pub(crate) fn is_inline(&self) -> bool {
        matches!(self, Self::Inline(..))
    }
}

/// Two storages are equal when their bytes are, wherever each keeps them.
impl PartialEq for StructBytes {
    fn eq(&self, other: &Self) -> bool {
        self[..] == other[..]
    }
}

impl Eq for StructBytes {}

impl std::ops::Deref for StructBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Inline(len, bytes) => &bytes[..*len as usize],
            Self::Heap(bytes) => bytes,
        }
    }
}

impl std::ops::DerefMut for StructBytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Inline(len, bytes) => &mut bytes[..*len as usize],
            Self::Heap(bytes) => bytes,
        }
    }
}

#[derive(Default)]
pub(in crate::exec) struct StructArena {
    slots: Vec<StructSlot>,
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

    /// LIFO free: drop every blob a frame allocated (called by `pop_frame`).
    #[inline]
    pub(crate) fn truncate(&mut self, base: usize) {
        if base < self.slots.len() {
            self.slots.truncate(base);
            self.with_refs.truncate(self.with_refs.partition_point(|&idx| idx < base as u32));
        }
    }

    /// Start from zero bytes and null reference leaves. Initialize the payload
    /// before publishing the slot.
    #[inline]
    pub(crate) fn alloc(
        &mut self, frame_id: u32, descriptor: Option<Arc<TypeDesc>>, type_name: Arc<str>,
        layout: Arc<StructTypeLayout>, initialize: impl FnOnce(&mut [u8], &mut [Value]),
    ) -> u32 {
        let idx = self.slots.len() as u32;
        let mut bytes = StructBytes::zeroed(layout.size);
        let mut refs = vec![Value::Null; layout.ref_count()].into_boxed_slice();
        initialize(&mut bytes, &mut refs);
        if !refs.is_empty() {
            self.with_refs.push(idx);
        }
        self.slots.push(StructSlot { frame_id, type_name, bytes, refs, layout, descriptor });
        self.allocs += 1;
        idx
    }

    /// Validated shared access to a blob.
    pub(crate) fn with<R>(&self, idx: u32, frame_id: u32, f: impl FnOnce(&StructSlot) -> R) -> Result<R> {
        let slot = self.slots.get(idx as usize)
            .ok_or_else(|| stale_err(idx, frame_id))?;
        if slot.frame_id != frame_id {
            return Err(stale_err(idx, frame_id));
        }
        Ok(f(slot))
    }

    /// Validated mutable access to a blob.
    pub(crate) fn with_mut<R>(&mut self, idx: u32, frame_id: u32, f: impl FnOnce(&mut StructSlot) -> R) -> Result<R> {
        let slot = self.slots.get_mut(idx as usize)
            .ok_or_else(|| stale_err(idx, frame_id))?;
        if slot.frame_id != frame_id {
            return Err(stale_err(idx, frame_id));
        }
        Ok(f(slot))
    }

    /// Read a reference leaf (`string`/object/array field) at `byte_off` of blob
    /// `idx`, returning a clone of the held `Value` (`Arc::clone` / handle copy).
    pub(crate) fn get_ref(&self, idx: u32, frame_id: u32, byte_off: u32) -> Result<Value> {
        self.with(idx, frame_id, |s| {
            let ri = s.layout.ref_index(byte_off).ok_or_else(|| {
                anyhow::anyhow!("struct ref leaf at byte offset {byte_off} not in type layout")
            })?;
            Ok(s.refs[ri].clone())
        })?
    }

    /// Write a reference leaf at `byte_off` of blob `idx` (in place; the lvalue
    /// write). No write barrier: the arena is a GC root (see module docs).
    pub(crate) fn set_ref(&mut self, idx: u32, frame_id: u32, byte_off: u32, val: Value) -> Result<()> {
        self.with_mut(idx, frame_id, |s| {
            let ri = s.layout.ref_index(byte_off).ok_or_else(|| {
                anyhow::anyhow!("struct ref leaf at byte offset {byte_off} not in type layout")
            })?;
            s.refs[ri] = val;
            Ok(())
        })?
    }

    /// Copy blob `src` into blob `dst` (both pre-allocated, same type): byte-copy
    /// the primitive leaves + clone each reference leaf (`Value::clone` = per-kind
    /// `Arc::clone` / handle copy). This is the value-semantics copy point
    /// (assign/param/return). No write barrier (arena is a GC root).
    ///
    /// `size` is the **compiler-computed** blob size carried by the `StructCopy`
    /// instruction. It does not drive the copy — the two blobs' own layouts do
    /// (see [`Self::check_copy_invariant`] for why it is still worth passing).
    pub(crate) fn copy_slots(&mut self, dst_idx: u32, dst_frame_id: u32,
                  src_idx: u32, src_frame_id: u32, static_size: Option<usize>) -> Result<()> {
        // Two indices into the same Vec. `split_at_mut` hands out two disjoint
        // borrows, so the copy is in-place — **no allocation**.
        //
        // 🔴 Before struct-copy-no-alloc this snapshotted src with
        // `(s.bytes.to_vec(), s.refs.to_vec())` purely to dodge the borrow
        // checker ⇒ **two heap allocations on every value-struct copy**, and a
        // struct copy is the value-semantics copy point: every `S b = a`, every
        // by-value argument, every return. The allocations were unconditional —
        // paid even for a 4-byte single-field struct.
        //
        // Validate both slots up front (needs two immutable looks), then split.
        {
            let s = self.slots.get(src_idx as usize)
                .ok_or_else(|| stale_err(src_idx, src_frame_id))?;
            if s.frame_id != src_frame_id {
                return Err(stale_err(src_idx, src_frame_id));
            }
            let d = self.slots.get(dst_idx as usize)
                .ok_or_else(|| stale_err(dst_idx, dst_frame_id))?;
            if d.frame_id != dst_frame_id {
                return Err(stale_err(dst_idx, dst_frame_id));
            }
            if (s.is_reference_union() || d.is_reference_union())
                && (s.type_name != d.type_name || s.bytes.len() != d.bytes.len() || s.refs.len() != d.refs.len())
            {
                anyhow::bail!("incompatible union slots for `{}` and `{}`", s.type_name, d.type_name);
            }
            // The shape guard lives here, not after the split, so the self-copy
            // early-return below cannot skip it: `a = a` still has a compiler
            // `size` worth cross-checking against the layout, even though its two
            // shapes are trivially equal.
            if let Some(size) = static_size {
                Self::check_copy_invariant(s, d, size)?;
            } else if s.type_name != d.type_name
                || (!Arc::ptr_eq(&s.layout, &d.layout) && s.layout != d.layout)
            {
                anyhow::bail!("StructCopyDynamic: incompatible layouts for `{}` and `{}`", s.type_name, d.type_name);
            }
        }
        // Self-copy (`a = a`, or two names for one slot): already validated, and
        // `split_at_mut` cannot produce two borrows of one element — nothing to do.
        // The old code happened to handle this by copying a snapshot onto itself.
        if src_idx == dst_idx {
            return Ok(());
        }
        let (lo, hi) = if src_idx < dst_idx { (src_idx, dst_idx) } else { (dst_idx, src_idx) };
        let (left, right) = self.slots.split_at_mut(hi as usize);
        // `left` = [0, hi), `right` = [hi, ..) — disjoint, so one may be borrowed
        // immutably while the other is borrowed mutably.
        let (src, dst): (&StructSlot, &mut StructSlot) = if src_idx < dst_idx {
            (&left[lo as usize], &mut right[0])
        } else {
            (&right[0], &mut left[lo as usize])
        };
        // `min` keeps this memory-safe no matter what; `check_copy_invariant`
        // (run above, before the self-copy early-return) is what makes a violation
        // *visible* instead of a silent partial copy.
        let n = src.bytes.len().min(dst.bytes.len());
        dst.bytes[..n].copy_from_slice(&src.bytes[..n]);
        let rn = src.refs.len().min(dst.refs.len());
        dst.refs[..rn].clone_from_slice(&src.refs[..rn]);
        Ok(())
    }

    /// `StructCopy`'s invariant is "both blobs are the same type", and the copy
    /// below enforces it only by `min`-ing the two lengths — i.e. a violation
    /// produces a **silently truncated / partially copied struct** rather than an
    /// error. That is the shape this codebase has been paying for repeatedly
    /// (`fix-silent-prim-field-write`, `fix-silent-array-elem-zero`,
    /// `fix-reflect-struct-field-type-check`): the blame lies with whoever produced
    /// mismatched layouts, and the corruption surfaces far from them.
    ///
    /// Two independent witnesses are available here and were both being discarded:
    ///
    ///   1. **The two layouts** — `src.bytes.len()` vs `dst.bytes.len()` (and the
    ///      reference-slice lengths). Same type ⇒ equal, unconditionally.
    ///   2. **The compiler's `size`** — `StructCopy` carries the size the *compiler*
    ///      computed for this type. It used to arrive here as `_size` and be thrown
    ///      away outright. It is a free cross-check of "does the compiler's idea of
    ///      this struct's size match the layout the runtime resolved?", which is
    ///      exactly the skew the generic-instantiation-layout work kept hitting
    ///      (there it surfaced as `struct field write out of blob bounds` — a crash,
    ///      but only because a *write* happened to run off the end).
    ///
    /// Policy follows the established one for "not the user's fault" signals
    /// (`__box_prim`, `prim_value_mismatch`): **debug `bail!`, release 放行**. A user
    /// cannot write z42 that reaches a layout skew — only a compiler or loader bug
    /// can — so a release build must not start throwing at them. Debug builds
    /// (including every `cargo test --lib` run) turn it into a loud, located error.
    #[inline]
    fn check_copy_invariant(src: &StructSlot, dst: &StructSlot, size: usize) -> Result<()> {
        #[cfg(debug_assertions)]
        {
            if src.bytes.len() != dst.bytes.len() || src.refs.len() != dst.refs.len() {
                anyhow::bail!(
                    "StructCopy between blobs of different shape — `{}` is {} byte(s) / {} ref(s) \
                     but `{}` is {} byte(s) / {} ref(s). StructCopy's invariant is that both \
                     blobs are the same type; copying anyway would silently truncate. This is a \
                     compiler or type-layout bug, not user code (release builds copy min(..) \
                     rather than raising).",
                    src.type_name, src.bytes.len(), src.refs.len(),
                    dst.type_name, dst.bytes.len(), dst.refs.len(),
                );
            }
            if size != dst.bytes.len() {
                anyhow::bail!(
                    "StructCopy size skew — the compiler encoded {size} byte(s) for `{}`, but the \
                     runtime layout says {}. The two disagree about this struct's size, which is \
                     how instantiated-generic layout splits have shown up before. This is a \
                     compiler or type-layout bug, not user code (release builds ignore the \
                     encoded size entirely).",
                    dst.type_name, dst.bytes.len(),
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
            if slot.is_reference_union() {
                // Replacing a union leaves only the active branch's references non-null.
                for value in slot.refs.iter().filter(|value| !matches!(value, Value::Null)) {
                    visit(value);
                }
                continue;
            }
            for v in slot.refs.iter() {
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

#[cfg(all(test, z42_test_facade))]
#[path = "struct_arena_tests.rs"]
mod struct_arena_tests;
