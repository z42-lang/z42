//! ArrayObject 视图 / GC 遍历 / 批量拷贝 / 深拷贝 / JIT 快路数据（构造在 `storage.rs`，元素读写在
//! `elements.rs`）。

#![allow(unused_imports)]
use crate::object::*;
use std::sync::Arc;
use crate::gc::Heap;
use crate::object::value::union_blob;

// ── 批量拷贝 ──
impl ArrayObject {
    /// Clear a checked range. MIXED and FROZEN use the caller's ordinary stores.
    pub(crate) fn try_clear_elems(&self, index: usize, length: usize) -> anyhow::Result<bool> {
        let mode = self.mode();
        if mode.is_prim() {
            let cells = self.cells();
            let width = self.width();
            anyhow::ensure!(cells.clear_prims(index, length, width), "invalid primitive clear range");
            return Ok(true);
        }
        match mode {
            ArrayMode::Ref => {
                anyhow::ensure!(ref_word::clear_range(&self.cells(), index, length), "invalid reference clear range");
            }
            ArrayMode::Struct => {
                self.clear_struct_range(index, length)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Clear struct elements in a range whose indices the caller has checked.
    pub(crate) fn clear_struct_range(&self, index: usize, length: usize) -> anyhow::Result<()> {
        let (cells, layout) = self.struct_cells()
            .ok_or_else(|| anyhow::anyhow!("missing struct array layout"))?;
        if layout.union_layout.is_some() {
            self.clear_inline_unions(index, length, layout)
        } else if layout.embedded_unions.is_empty() {
            struct_blob::clear_range(&cells, index, length, layout.size, &layout.ref_offsets)
        } else {
            struct_blob::clear_embedded_range(&cells, index, length, layout)
        }
    }

    /// Search packed integer cells at their actual atomic width. A needle
    /// outside the stored domain cannot match; truncating it would alias a
    /// different value (e.g. 255 and -1 in byte storage).
    pub(crate) fn search_integer_elems(
        &self, needle: i64, mut range: std::ops::Range<usize>, backwards: bool,
    ) -> Option<usize> {
        debug_assert!(range.end <= self.len());
        let cells = self.cells();
        let mut search = |width: usize, bits: u64| {
            let matches = |&i: &usize| cells.load_bits(i * width, width) == Some(bits);
            if backwards { range.rfind(matches) } else { range.find(matches) }
        };
        match self.mode() {
            ArrayMode::Bytes => search(1, u8::try_from(needle).ok()? as u64),
            ArrayMode::I32 => search(4, i32::try_from(needle).ok()? as u32 as u64),
            ArrayMode::I64 => search(8, needle as u64),
            _ => None,
        }
    }

    /// Search a checked range with string/null equality. The caller checks the
    /// declared element type; a non-string value declines to custom equality.
    pub(crate) fn search_string_elems(&self, value: &Value, range: std::ops::Range<usize>,
        backwards: bool) -> Result<Option<usize>, ()> {
        let mode = self.mode();
        if !matches!(mode, ArrayMode::Ref | ArrayMode::Mixed)
            || range.start > range.end || range.end > self.len() { return Err(()); }
        // Select storage once. Reference arrays still use acquire loads and
        // mixed arrays still validate every element in search order.
        if mode == ArrayMode::Ref {
            let cells = self.cells();
            search_strings(value, range, backwards, |index| ref_word::load(&cells, index * REF_STRIDE))
        } else {
            search_strings(value, range, backwards, |index| self.get_boxed(index))
        }
    }

    /// Materialise all elements as a `Vec<Value>` (reflection, conversions).
    pub fn to_boxed_vec(&self) -> Vec<Value> {
        (0..self.len()).map(|i| self.get_boxed(i)).collect()
    }

    /// Iterate all elements as owned `Value`s.
    #[inline]
    pub(crate) fn iter_boxed(&self) -> impl Iterator<Item = Value> + '_ {
        (0..self.len()).map(move |i| self.get_boxed(i))
    }

    /// Bulk element move `src[si..si+n]` → `self[di..di+n]` (`src` is another array). Same
    /// packed mode → element by element at the element width (`Cells::copy_prims`); REF → REF →
    /// word by word (SATB on each overwritten word); two `struct[]` of the same element layout →
    /// blob by blob; any other pair → element-wise through `get_boxed` / `set_boxed`, so
    /// conversions stay exactly what the single-element path defines. A `struct[]` paired with a
    /// different mode needs boxing / unboxing and type checks — the heap-aware bulk path's job
    /// (debug-asserted here). Caller bounds-checks both ranges and fires the write barrier over
    /// the written range.
    pub(crate) fn copy_elems_from(&self, src: &ArrayObject, si: usize, di: usize, n: usize) {
        let (sm, dm) = (src.mode(), self.mode());
        // Same packed mode: element-wise relaxed atomics of exactly the element width (no plain
        // `memcpy` — another thread may be writing either array).
        if sm == dm && dm.is_prim() {
            self.cells().copy_prims(di, &src.cells(), si, n, self.width());
            return;
        }
        match (sm, dm) {
            (ArrayMode::Ref, ArrayMode::Ref) => {
                let (s, d) = (src.cells(), self.cells());
                for k in 0..n {
                    ref_word::store_word_recorded(&d, (di + k) * REF_STRIDE, s.load_ref_word((si + k) * REF_STRIDE));
                }
            }
            (ArrayMode::Struct, ArrayMode::Struct) => {
                let same = match (src.struct_layout_ref(), self.struct_layout_ref()) {
                    (Some(a), Some(b)) => a.size == b.size && a.ref_offsets == b.ref_offsets
                        && a.union_layout == b.union_layout && a.embedded_unions == b.embedded_unions,
                    _ => false,
                };
                debug_assert!(same, "copy_elems_from: two struct[] with different element layouts");
                if same {
                    if let Some(layout) = self.inline_union_layout() {
                        self.copy_inline_unions(src, si, di, n, layout.size);
                        return;
                    }
                    if let Some(layout) = self.struct_layout_ref().filter(|layout| !layout.embedded_unions.is_empty()) {
                        self.copy_embedded_elements(src, si, di, n, layout);
                        return;
                    }
                    for k in 0..n {
                        if let Some((b, r)) = src.struct_elem(si + k) {
                            let _ = self.write_struct_elem(di + k, &b, &r, &mut |_| {});
                        }
                    }
                }
            }
            (ArrayMode::Struct, _) | (_, ArrayMode::Struct) => debug_assert!(false,
                "copy_elems_from: struct[] paired with a different mode needs the heap-aware bulk \
                 path (boxing / unboxing / type checks)"),
            _ => for k in 0..n {
                self.set_boxed(di + k, src.get_boxed(si + k));
            },
        }
    }

    /// Same-array bulk move with `memmove` semantics: copies backward when the destination
    /// range starts above the source range. `di == si` is a no-op.
    pub(crate) fn copy_elems_within(&self, si: usize, di: usize, n: usize) {
        if di == si || n == 0 {
            return;
        }
        let m = self.mode();
        // Packed primitives: element-wise relaxed atomics in `memmove` direction.
        if m.is_prim() {
            let c = self.cells();
            c.copy_prims(di, &c, si, n, self.width());
            return;
        }
        let dir = |mv: &dyn Fn(usize)| if di > si { (0..n).rev().for_each(mv) } else { (0..n).for_each(mv) };
        match m {
            ArrayMode::Ref => {
                let c = self.cells();
                dir(&|k| ref_word::store_word_recorded(&c, (di + k) * REF_STRIDE, c.load_ref_word((si + k) * REF_STRIDE)));
            }
            ArrayMode::Struct => {
                if let Some(layout) = self.inline_union_layout() {
                    self.copy_inline_unions(self, si, di, n, layout.size);
                    return;
                }
                if let Some(layout) = self.struct_layout_ref().filter(|layout| !layout.embedded_unions.is_empty()) {
                    self.copy_embedded_elements(self, si, di, n, layout);
                    return;
                }
                dir(&|k| {
                    if let Some((b, r)) = self.struct_elem(si + k) {
                        let _ = self.write_struct_elem(di + k, &b, &r, &mut |_| {});
                    }
                })
            }
            // MIXED / FROZEN walk element-wise in the direction that does not clobber elements
            // yet to be read (`set_boxed` SATB-records each overwrite).
            _ => dir(&|k| { let v = self.get_boxed(si + k); self.set_boxed(di + k, v); }),
        }
    }

    fn copy_embedded_elements(&self, src: &ArrayObject, si: usize, di: usize, n: usize, layout: &crate::object::StructTypeLayout) {
        let (source, target) = (src.cells(), self.cells());
        let mut image = smallvec::SmallVec::<[u8; 64]>::new();
        image.resize(layout.size, 0);
        for step in 0..n {
            let i = if di > si { n - 1 - step } else { step };
            struct_blob::read_image(&source, (si + i) * layout.size, layout, &mut image).expect("checked struct copy source");
            struct_blob::write_image(&target, (di + i) * layout.size, layout, &image).expect("checked struct copy destination");
        }
    }
}

// ── GC：引用遍历 ──
impl ArrayObject {
    /// Visit every reference edge this array holds (decoded for tracing — a boxed value yields
    /// its box): REF words, MIXED tag words holding a reference, FROZEN `Value`s, and each
    /// `struct[]` element's reference leaves. The one traversal GC marking, the remembered set
    /// and the retention graph share.
    pub fn visit_refs(&self, visit: &mut dyn FnMut(&Value)) {
        match self.mode() {
            ArrayMode::Ref => {
                let c = self.cells();
                for i in 0..self.len() { ref_word::visit(&c, i * REF_STRIDE, visit); }
            }
            ArrayMode::Mixed => {
                let c = self.cells();
                for i in 0..self.len() { tparam_cell::visit(&c, i * CELL_STRIDE, visit); }
            }
            ArrayMode::Frozen => for v in self.frozen_values() { visit(v); },
            ArrayMode::Struct => {
                let Some((c, l)) = self.struct_cells() else { return };
                if l.ref_count() == 0 { return; }
                if let Some(plan) = l.union_layout.as_deref() {
                    for i in 0..self.len() {
                        union_blob::visit_refs(&c, i * l.size, plan, &mut |_, value| visit(value))
                            .expect("stored union layout");
                    }
                    return;
                }
                for i in 0..self.len() {
                    let base = i * l.size;
                    struct_blob::visit(&c, base, &l.ref_offsets, visit);
                    struct_blob::visit_embedded(&c, base, l, visit);
                }
            }
            _ => {}
        }
    }

    /// The reference slots elements `[i, i+n)` own — each slot's current content decoded for
    /// tracing (a box shows as the box) — plus how many slots each element has: REF / MIXED /
    /// FROZEN → 1 each; `struct[]` → the element's reference leaves (`ref_count`, possibly 0);
    /// packed primitives → none. Caller bounds-checks.
    pub fn elem_ref_slots(&self, i: usize, n: usize) -> (Vec<Value>, usize) {
        use std::sync::atomic::Ordering;
        let trace = |w: u64| if w & ref_word::KIND_MASK != 0 {
            // SAFETY: a reference word of a live array names a live referent.
            unsafe { ref_word::decode_for_trace(w) }
        } else { Value::Null };
        let c = self.cells();
        match self.mode() {
            ArrayMode::Ref => ((i..i + n).map(|k| trace(c.load_ref_word(k * REF_STRIDE))).collect(), 1),
            ArrayMode::Mixed => ((i..i + n).map(|k| trace(c.load_word(k * CELL_STRIDE, Ordering::Acquire))).collect(), 1),
            ArrayMode::Frozen => ((i..i + n).map(|k| self.get_boxed(k)).collect(), 1),
            ArrayMode::Struct => {
                let Some(l) = self.struct_layout_ref() else { return (Vec::new(), 0) };
                if let Some(plan) = l.union_layout.as_deref().filter(|_| l.ref_count() != 0) {
                    let mut out = vec![Value::Null; n * l.ref_count()];
                    for (element, slots) in out.chunks_exact_mut(l.ref_count()).enumerate() {
                        union_blob::visit_slots(&c, (i + element) * l.size, plan, slots).expect("stored union layout");
                    }
                    return (out, l.ref_count());
                }
                let mut out = Vec::with_capacity(n * l.ref_count());
                for k in i..i + n {
                    let start = out.len();
                    for &ro in l.ref_offsets.iter() {
                        out.push(trace(c.load_ref_word(k * l.size + ro as usize)));
                    }
                    out.resize(start + l.ref_count(), Value::Null);
                    let refs = &mut out[start..];
                    for region in &l.embedded_unions {
                        union_blob::visit_slots(&c, k * l.size + region.offset as usize, &region.plan, &mut refs[region.refs()])
                            .expect("validated embedded union layout");
                    }
                }
                (out, l.ref_count())
            }
            _ => (Vec::new(), 1),
        }
    }

    /// Visit the references held in elements `[i, i+n)` — `(element index, reference decoded for
    /// tracing)`, skipping `null` and primitives — without materialising the slots (what a bulk
    /// store's write barrier walks; a `List<int>` growth copy visits nothing and allocates nothing).
    pub(crate) fn visit_elem_refs(&self, i: usize, n: usize, mut f: impl FnMut(usize, &Value)) {
        use std::sync::atomic::Ordering;
        let word = |f: &mut dyn FnMut(usize, &Value), k: usize, w: u64| if w & ref_word::KIND_MASK != 0 && ref_word::handle_bits(w) != 0 {
            // SAFETY: any heap referent in a live array is live. FuncRef encodes only a FnId.
            let value = unsafe { ref_word::decode_for_trace(w) };
            if value.is_heap_ref() { f(k, &value); }
        };
        let c = self.cells();
        match self.mode() {
            ArrayMode::Ref => for k in i..i + n { word(&mut f, k, c.load_ref_word(k * REF_STRIDE)); },
            ArrayMode::Mixed => for k in i..i + n { word(&mut f, k, c.load_word(k * CELL_STRIDE, Ordering::Acquire)); },
            ArrayMode::Struct => {
                let Some(l) = self.struct_layout_ref() else { return };
                if let Some(plan) = l.union_layout.as_deref().filter(|_| l.ref_count() != 0) {
                    for k in i..i + n {
                        union_blob::visit_refs(&c, k * l.size, plan, &mut |_, value| {
                            if value.is_heap_ref() { f(k, value); }
                        }).expect("stored union layout");
                    }
                    return;
                }
                for k in i..i + n {
                    for &ro in l.ref_offsets.iter() { word(&mut f, k, c.load_ref_word(k * l.size + ro as usize)); }
                    struct_blob::visit_embedded(&c, k * l.size, l, &mut |value| {
                        if value.is_heap_ref() { f(k, value); }
                    });
                }
            }
            ArrayMode::Frozen => for k in i..i + n {
                let v = self.get_boxed(k);
                if v.is_heap_ref() { f(k, &v); }
            },
            _ => {}
        }
    }

    /// Card-table geometry for large old-generation arrays (`> 2 KiB` of mutable
    /// reference-bearing elements). Returns `Some((elems_per_card, card_count))`
    /// where each card covers up to 512 B of elements with zero cross-card element
    /// straddling (`Ref`: 64 elems/card, `Mixed`: 32 elems/card, `Struct`:
    /// `(512 / stride).max(1)` elems/card). Returns `None` for small, primitive,
    /// or frozen arrays.
    #[inline]
    pub(crate) fn card_geometry(&self) -> Option<(usize, usize)> {
        const CARD_THRESHOLD_BYTES: usize = 2048;
        const CARD_BYTES: usize = 512;
        let len = self.len();
        if len == 0 {
            return None;
        }
        let stride = match self.mode() {
            ArrayMode::Ref => REF_STRIDE,
            ArrayMode::Mixed => CELL_STRIDE,
            ArrayMode::Struct => {
                let layout = self.struct_layout_ref()?;
                if layout.ref_count() == 0 || layout.size == 0 {
                    return None;
                }
                layout.size
            }
            _ => return None,
        };
        if len.saturating_mul(stride) <= CARD_THRESHOLD_BYTES {
            return None;
        }
        let elems_per_card = (CARD_BYTES / stride).max(1);
        let card_count = len.div_ceil(elems_per_card);
        Some((elems_per_card, card_count))
    }
}

// ── 深拷贝 / 字节区间 / JIT 快路数据 ──
impl ArrayObject {
    /// An independent heap copy (`__array_clone`): a fresh block with the same descriptor and
    /// bytes — reference words copied verbatim share their referents, exactly a shallow element
    /// copy. The source is read with atomic chunked loads (another thread may be writing it); the
    /// copy is unreachable until it is published, so no barrier is owed.
    pub(crate) fn deep_copy(&self, heap: &Heap) -> Value {
        let src = self.cells();
        let zero_from = if self.mode().is_prim() { src.len() } else { 0 };
        heap.alloc_array_with_zero_from(self.desc(), self.len(), self.struct_layout(), zero_from, &mut |a| {
            let n = src.len();
            if n == 0 { return; }
            // SAFETY: the copy's element area is fresh (nobody can see it yet) and exactly as
            // long as the source's — same descriptor, same length, same layout.
            let dst = unsafe { std::slice::from_raw_parts_mut(a.elems_ptr(), n) };
            if let Some(layout) = self.inline_union_layout() {
                for (i, element) in dst.chunks_exact_mut(layout.size).enumerate() {
                    union_blob::read(&src, i * layout.size, element).expect("checked union clone source");
                }
            } else if let Some(layout) = self.struct_layout_ref().filter(|layout| !layout.embedded_unions.is_empty()) {
                for (i, element) in dst.chunks_exact_mut(layout.size).enumerate() {
                    struct_blob::read_image(&src, i * layout.size, layout, element).expect("checked struct clone source");
                }
            } else {
                src.copy_out(0, dst);
            }
        })
    }

    /// Snapshot an in-bounds REF range without decoding and re-encoding its reference words.
    pub(crate) fn snapshot_ref_range(&self, heap: &Heap, start: usize, len: usize) -> Value {
        debug_assert_eq!(self.mode(), ArrayMode::Ref);
        let src = self.cells();
        heap.alloc_array_with(self.desc(), len, None, &mut |copy| {
            // SAFETY: the new REF block is unpublished and sized for len reference words.
            let dst = unsafe { std::slice::from_raw_parts_mut(copy.elems_ptr(), len * REF_STRIDE) };
            src.copy_out(start * REF_STRIDE, dst);
        })
    }

    /// Copy `dst.len()` elements of a packed `byte[]` from element `off` into caller-provided `dst`
    /// using atomic chunked loads ([`Cells::copy_out`]) without heap allocation.
    #[inline]
    pub(crate) fn copy_byte_range(&self, off: usize, dst: &mut [u8]) -> bool {
        self.mode() == ArrayMode::Bytes && self.cells().copy_out(off, dst)
    }

    /// Snapshot `n` elements of a packed `byte[]` from element `off` on — an atomic chunked copy
    /// ([`Cells::copy_out`]), never a plain slice over memory another thread may be writing.
    /// `None` when this is not a `byte[]` or the range is out of bounds (FFI / I/O send paths).
    pub(crate) fn byte_range(&self, off: usize, n: usize) -> Option<Vec<u8>> {
        let mut out = vec![0u8; n];
        self.copy_byte_range(off, &mut out).then_some(out)
    }

    /// The whole of a packed `byte[]` ([`Self::byte_range`]); `None` for any other mode.
    #[inline]
    pub fn byte_snapshot(&self) -> Option<Vec<u8>> {
        self.byte_range(0, self.len())
    }

    /// Copy `src` into a packed `byte[]` from element `off` on (relaxed atomic chunked stores,
    /// [`Cells::copy_in`]). `false` (nothing written) when this is not a `byte[]` or the range is
    /// out of bounds (I/O receive paths).
    pub(crate) fn write_byte_range(&self, off: usize, src: &[u8]) -> bool {
        self.mode() == ArrayMode::Bytes && self.cells().copy_in(off, src)
    }

    /// JIT packed-numeric fast path: `(element base, length, slot width)` of an `int` / `long` /
    /// `double` / `char` array (width 4 / 8), or `(null, 0, 0)` for every other mode — the inline
    /// code then routes to the helper. Shape from the header's kind word (no descriptor load), one branch: the JIT asks this per
    /// access when the array is not loop-invariant. The block is fixed-size and non-moving, so the
    /// JIT may cache the pointer across the function.
    #[inline(always)]
    pub(crate) fn jit_packed(&self) -> (*const u8, i64, i64) {
        let m = self.mode();
        match m {
            ArrayMode::Bytes
            | ArrayMode::I32
            | ArrayMode::Chars
            | ArrayMode::I64
            | ArrayMode::F64 => {
                // Not STRUCT: the elements start at the payload (no layout word).
                let p = std::cell::UnsafeCell::raw_get(self.payload.as_ptr()) as *const u8;
                (p, (self.payload.len() >> m.shift()) as i64, 1 << m.shift())
            }
            _ => (std::ptr::null(), 0, 0),
        }
    }

    /// JIT reference-read fast path: `(element base, length, stride | zero << 8)` of a REF (stride
    /// 8 — one reference word per element, zero kind 0) or MIXED (16 — the tag word first; `zero` =
    /// the primitive kind a never-written cell reads as) array; `(null, 0, 0)` for every other
    /// mode. The inline code acquire-loads the (tag) word at `ptr + i * stride` and decodes it: a
    /// reference word through `ref_word::KIND_TO_VALUE_TAG`, a MIXED primitive marker through
    /// `tparam_cell::PRIM_KIND_TO_VALUE_TAG` plus the payload word; a box (kind 7) falls back to
    /// the helper. Like [`Self::jit_packed`], from the header alone.
    #[inline(always)]
    pub(crate) fn jit_refs(&self) -> (*const u8, i64, i64) {
        let m = self.mode();
        match m {
            ArrayMode::Ref | ArrayMode::Mixed => {
                let p = std::cell::UnsafeCell::raw_get(self.payload.as_ptr()) as *const u8;
                (p, (self.payload.len() >> m.shift()) as i64, (1i64 << m.shift()) | (self.zero() as i64) << 8)
            }
            _ => (std::ptr::null(), 0, 0),
        }
    }
}

fn search_strings(value: &Value, range: std::ops::Range<usize>, backwards: bool,
    get: impl Fn(usize) -> Value) -> Result<Option<usize>, ()> {
    match value {
        Value::Str(needle) => {
            let needle = needle.as_str();
            search_string_range(range, backwards, |index| match get(index) {
                Value::Str(text) => (text.as_str() == needle).then_some(Ok(index)),
                Value::Null => None,
                _ => Some(Err(())),
            })
        }
        Value::Null => search_string_range(range, backwards, |index| match get(index) {
            Value::Null => Some(Ok(index)),
            Value::Str(_) => None,
            _ => Some(Err(())),
        }),
        _ => Err(()),
    }
}

fn search_string_range(mut range: std::ops::Range<usize>, backwards: bool,
    find: impl FnMut(usize) -> Option<Result<usize, ()>>) -> Result<Option<usize>, ()> {
    if backwards { range.rev().find_map(find) } else { range.find_map(find) }.transpose()
}

/// JIT 打包快路：`int[]` / `long[]` / `double[]` 的 `(数据基址, 长度, 槽宽 4|8)`。
/// 其它一切（非打包 backing / 栈数组 / 非数组 / null）→ 宽度 0 = 「无快路」，内联码回落到
/// `array_get` / `array_set`，由它们给出与 interp 相同的异常。不抛。
///
/// 指针在帧内有效：数组定长不重分配、GC 不移动。
#[inline]
pub fn packed_array_data(arr: &Value) -> (*const u8, i64, i64) {
    match arr {
        Value::Array(rc) => rc.borrow().jit_packed(),
        _ => (std::ptr::null(), 0, 0),
    }
}

/// JIT 引用读快路：REF / MIXED 数组的 `(元素基址, 长度, 步长 | zero << 8)`（步长 8|16，`zero` 是 MIXED 数组
/// 未写过的单元读作的基元种类）；其它一切 → 0 = 「无快路」，内联码回落到 `array_get`。不抛。
/// 指针在帧内有效（同 [`packed_array_data`]）。
#[inline]
pub fn reference_array_data(arr: &Value) -> (*const u8, i64, i64) {
    match arr {
        Value::Array(rc) => rc.borrow().jit_refs(),
        _ => (std::ptr::null(), 0, 0),
    }
}
