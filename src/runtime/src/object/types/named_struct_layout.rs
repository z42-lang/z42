//! Recover named value-struct fields from type descriptors and validate the delivered layout.
//!
//! Reflection reads a value struct's fields **by name**, which needs each field's byte
//! offset + type tag. The runtime only carries a value struct's `StructTypeLayout`
//! (`size` + an *unnamed* reference-leaf bitmap), not a field-name → offset map. This
//! module recovers that map by **replicating the compiler's `StructLayout._compute`**
//! (`src/compiler/z42c.symbols/src/TypeModel/StructLayout.z42`) over the type's ordered
//! `TypeDesc.fields` (each `FieldSlot{name, type_tag}` — `type_tag` is the exact declared
//! type string the codegen fed to `Tag.FromName`).
//!
//! Design decision D1 (方案 B, User-approved): Rust replication rather than a zbc format
//! bump that ships a per-field offset table. Format-neutral + warm-verifiable. The
//! replication risk is contained by **three-layer validation** (`validate_against`) that
//! cross-checks the computed layout against the authoritative delivered `struct_layout`.
//!
//! Mirror sources (single source of truth stays in the compiler; keep in sync):
//! - `canon`         ← `PrimModel.Canon`    (`PrimModel.z42`; keyword 拼写即 canonical)
//! - `size_of`/`align_of`/`leaf_kind` ← `StructLayout._sizeOf/_alignOf/_kindOf` (`StructLayout.z42:332/343/322`)
//! - `tag_from_name` ← `Tag.FromName`       (`z42.package/.../ZbcFormat.z42:75`)

use crate::object::{self as ty, StructTypeLayout, TypeDesc};
use anyhow::{bail, Result};
use std::ops::Range;
use std::sync::Arc;

/// Resolves a type name to its `TypeDesc` (for nested-struct recursion + is-struct checks).
/// Production caller passes `&|n| ctx.loader().try_lookup_type(n)`; tests pass a map-backed closure.
pub(crate) type TypeResolver<'a> = dyn Fn(&str) -> Option<Arc<TypeDesc>> + 'a;

/// A resolved top-level field of a value struct: where its data lives + how to decode it.
#[derive(Debug, Clone)]
pub(crate) struct FieldLeaf {
    pub(crate) name: String,
    /// Byte offset of this field within the struct blob.
    pub(crate) byte_off: u32,
    /// Byte size of this field (primitive width, 8 for a reference leaf (PR-3 chunk 2c),
    /// or the nested struct's total size).
    pub(crate) size: u32,
    /// zbc `Tag` for a primitive leaf (drives `decode_prim`/`encode_prim`). Mirrors the tag
    /// the codegen baked via `Tag.FromName`. Informational for reference / struct fields.
    pub(crate) tag: u8,
    /// This field's declared type is itself a value struct → its value is a nested blob.
    pub(crate) is_struct: bool,
    /// This field is a reference leaf (string / object / array) — its value lives in the
    /// blob's `refs` side-table, indexed by `ref_offsets.position(byte_off)`.
    pub(crate) is_ref: bool,
    /// Declared field type string (for nested-struct boxing / diagnostics).
    pub(crate) type_name: String,
}

/// The full computed layout of a value struct: its top-level fields (for name lookup) +
/// the flattened reference-leaf offsets (for validation against the delivered layout).
#[derive(Debug, Clone)]
pub(crate) struct ComputedLayout {
    pub(crate) leaves: Vec<FieldLeaf>,
    /// All reference-leaf byte offsets (including those flattened out of nested structs),
    /// in the compiler's bitmap order.
    pub(crate) ref_offsets: Vec<u32>,
    pub(crate) size: u32,
    pub(crate) align: u32,
}

impl ComputedLayout {
    /// Find a top-level field by name.
    pub(crate) fn field(&self, name: &str) -> Option<&FieldLeaf> {
        self.leaves.iter().find(|l| l.name == name)
    }

    /// Index of a reference leaf at `byte_off` in the blob's `refs` side-table (bitmap
    /// order). Linear scan — reference leaves per struct are few.
    pub(crate) fn ref_index(&self, byte_off: u32) -> Option<usize> {
        self.ref_offsets.iter().position(|&o| o == byte_off)
    }

    /// **Three-layer validation** against the authoritative delivered `StructTypeLayout`.
    /// Any mismatch means the Rust replication drifted from the compiler's layout — bail
    /// with a catchable error rather than silently misreading bytes.
    ///
    /// 1. total size equal;
    /// 2. the sorted set of computed reference-leaf offsets equals the delivered
    ///    `ref_offsets` (catches size/alignment drift — a wrong field size cascades into
    ///    every following offset and the total size);
    /// 3. every leaf's ref/prim classification agrees with the delivered bitmap (a leaf we
    ///    call a reference must be in `ref_offsets`; a primitive must not be).
    pub(crate) fn validate_against(&self, delivered: &StructTypeLayout, type_name: &str) -> Result<()> {
        if self.size as usize != delivered.size {
            bail!(
                "struct field reflection: computed size {} != delivered layout size {} for `{type_name}` \
                 (Rust layout replication drifted — see object/types/named_struct_layout.rs)",
                self.size, delivered.size
            );
        }
        if self.ref_offsets.is_sorted() && delivered.ref_offsets.is_sorted() {
            if self.ref_offsets.as_slice() != &*delivered.ref_offsets {
                bail!(
                    "struct field reflection: computed reference-leaf offsets {:?} != delivered {:?} \
                     for `{type_name}` (layout replication drift)",
                    self.ref_offsets, delivered.ref_offsets
                );
            }
            for l in &self.leaves {
                if l.is_struct { continue; }
                let in_bitmap = delivered.ref_offsets.binary_search(&l.byte_off).is_ok();
                if l.is_ref != in_bitmap {
                    bail!(
                        "struct field reflection: field `{}` of `{type_name}` classified {} but delivered bitmap says {} \
                         (layout replication drift)",
                        l.name,
                        if l.is_ref { "reference" } else { "primitive" },
                        if in_bitmap { "reference" } else { "primitive" }
                    );
                }
            }
            return Ok(());
        }
        let mut mine: Vec<u32> = self.ref_offsets.clone();
        mine.sort_unstable();
        let mut theirs: Vec<u32> = delivered.ref_offsets.to_vec();
        theirs.sort_unstable();
        if mine != theirs {
            bail!(
                "struct field reflection: computed reference-leaf offsets {mine:?} != delivered {theirs:?} \
                 for `{type_name}` (layout replication drift)"
            );
        }
        // Per-leaf classification cross-check (top-level leaves only; nested ref leaves are
        // covered by the flattened set check above).
        for l in &self.leaves {
            if l.is_struct { continue; }
            let in_bitmap = theirs.binary_search(&l.byte_off).is_ok();
            if l.is_ref != in_bitmap {
                bail!(
                    "struct field reflection: field `{}` of `{type_name}` classified {} but delivered bitmap says {} \
                     (layout replication drift)",
                    l.name,
                    if l.is_ref { "reference" } else { "primitive" },
                    if in_bitmap { "reference" } else { "primitive" }
                );
            }
        }
        Ok(())
    }
}

/// Borrow the validated [`ComputedLayout`] cached on `td`, computing and three-layer-validating
/// it against `td.struct_layout_ref()` at most once. Transient resolution or validation errors are
/// never cached.
#[inline]
pub(crate) fn validated<'a>(
    td: &'a TypeDesc,
    resolve: &TypeResolver<'_>,
) -> Result<Option<&'a ComputedLayout>> {
    let Some(cold) = td.cold.as_ref() else {
        return Ok(None);
    };
    let Some(sl) = cold.struct_layout.as_deref() else {
        return Ok(None);
    };
    if let Some(cached) = cold.named_struct_layout.get() {
        return Ok(Some(cached));
    }
    Ok(Some(validated_slow(&cold.named_struct_layout, sl, resolve, &td.name)?))
}

#[cold]
#[inline(never)]
fn validated_slow<'a>(
    slot: &'a std::sync::OnceLock<ComputedLayout>,
    delivered: &StructTypeLayout,
    resolve: &TypeResolver<'_>,
    type_name: &str,
) -> Result<&'a ComputedLayout> {
    let comp = compute(resolve, type_name)?;
    comp.validate_against(delivered, type_name)?;
    Ok(slot.get_or_init(|| comp))
}

/// Replicate the compiler's `StructLayout._compute` for `type_name`, returning its
/// field-name → (offset, size, tag, kind) map + flattened reference-leaf offsets.
/// Recurses into nested struct fields (their reference leaves flatten into the parent,
/// offset-shifted). `depth` guards against a (compiler-rejected) self-referential cycle.
pub(crate) fn compute(resolve: &TypeResolver, type_name: &str) -> Result<ComputedLayout> {
    compute_inner(resolve, type_name, 0)
}

/// Check the local extent before adding an enclosing offset. A child field
/// can fit in the outer payload while actually pointing into a sibling.
fn check_field_bounds(owner: &str, layout: &StructTypeLayout, field: &ty::StructFieldLayout) -> Result<()> {
    if field.offset.checked_add(field.size).is_none_or(|end| end as usize > layout.size) {
        bail!("struct layout: field offset {} size {} exceeds {} bytes in `{owner}`",
            field.offset, field.size, layout.size);
    }
    Ok(())
}

fn compute_inner(resolve: &TypeResolver, type_name: &str, depth: u32) -> Result<ComputedLayout> {
    if depth > 64 {
        bail!("struct field reflection: nesting too deep / cyclic value struct `{type_name}`");
    }
    let td = resolve(type_name)
        .ok_or_else(|| anyhow::anyhow!("struct field reflection: unknown type `{type_name}`"))?;
    // The physical union image has one alignment for all of its cases.
    if let Some(plan) = td.struct_layout_ref().and_then(|layout| layout.union_layout.as_ref()) {
        let root = plan.root();
        return Ok(ComputedLayout {
            leaves: Vec::new(),
            ref_offsets: Vec::new(),
            size: root.size,
            align: root.align as u32,
        });
    }
    // Prefer the compiler-delivered per-field byte table (supports CUnion, Explicit, Auto, Pack, Size).
    if let Some(sl) = td.struct_layout_ref().filter(|sl| {
        sl.fields.len() == td.fields.len() && (!td.fields.is_empty() || sl.size > 0)
    }) {
        let mut leaves = Vec::with_capacity(td.fields.len());
        let mut max_align: u32 = 1;
        for (f, entry) in td.fields.iter().zip(sl.fields.iter()) {
            check_field_bounds(type_name, sl, entry)?;
            let ftype = &*f.type_tag;
            if entry.kind == ty::STRUCT_LEAF_STRUCT {
                let fq = resolve_named(resolve, type_name, ftype)
                    .map(|(_, fq)| fq)
                    .unwrap_or_else(|| ftype.to_string());
                let nested = compute_inner(resolve, &fq, depth + 1)?;
                if nested.size != entry.size {
                    bail!("struct field reflection: mismatched nested layout for `{fq}` in `{type_name}`");
                }
                max_align = max_align.max(nested.align.max(1));
                leaves.push(FieldLeaf {
                    name: f.name.to_string(),
                    byte_off: entry.offset,
                    size: entry.size,
                    tag: ty::TAG_UNKNOWN,
                    is_struct: true,
                    is_ref: false,
                    type_name: fq,
                });
            } else {
                let is_ref = matches!(
                    entry.kind,
                    ty::STRUCT_LEAF_ARCSTRING
                        | ty::STRUCT_LEAF_GCREF
                        | ty::STRUCT_LEAF_GCREF_ARRAY
                        | ty::STRUCT_LEAF_GCREF_CLOSURE
                );
                let align = if is_ref { 8 } else { entry.size.max(1) };
                max_align = max_align.max(align);
                let tag = if is_ref {
                    tag_from_name(ftype)
                } else {
                    super::layout::resolve_prim_tag(ftype, entry.size)
                };
                leaves.push(FieldLeaf {
                    name: f.name.to_string(),
                    byte_off: entry.offset,
                    size: entry.size,
                    tag,
                    is_struct: false,
                    is_ref,
                    type_name: ftype.to_string(),
                });
            }
        }
        return Ok(ComputedLayout {
            leaves,
            ref_offsets: sl.ref_offsets.to_vec(),
            size: sl.size as u32,
            align: max_align,
        });
    }

    let mut offset: u32 = 0;
    let mut max_align: u32 = 1;
    let mut leaves: Vec<FieldLeaf> = Vec::with_capacity(td.fields.len());
    let mut ref_offsets: Vec<u32> = Vec::new();

    for f in &td.fields {
        let ftype = &*f.type_tag;
        // A nested struct field's declared type is often a **short** name (`Point`, not
        // `Demo.Point`); resolve it relative to the declaring type's namespace so the
        // recursion + nested boxing use the fully-qualified name.
        let resolved = resolve_named(resolve, type_name, ftype);
        let size: u32;
        let align: u32;
        if let Some((_, fq)) = resolved.filter(|(t, _)| t.is_struct()) {
            let nested = compute_inner(resolve, &fq, depth + 1)?;
            let a = if nested.align == 0 { 1 } else { nested.align };
            offset = align_up(offset, a);
            leaves.push(FieldLeaf {
                name: f.name.to_string(),
                byte_off: offset,
                size: nested.size,
                tag: ty::TAG_UNKNOWN,
                is_struct: true,
                is_ref: false,
                type_name: fq,
            });
            for r in &nested.ref_offsets {
                ref_offsets.push(offset + r);
            }
            size = nested.size;
            align = a;
        } else {
            let c = canon(ftype);
            let is_ref = leaf_is_ref(c);
            size = size_of(c, is_ref);
            align = if is_ref { 8 } else { size };
            offset = align_up(offset, align);
            let tag = tag_from_name(ftype);
            leaves.push(FieldLeaf {
                name: f.name.to_string(),
                byte_off: offset,
                size,
                tag,
                is_struct: false,
                is_ref,
                type_name: ftype.to_string(),
            });
            if is_ref {
                ref_offsets.push(offset);
            }
        }
        offset += size;
        if align > max_align {
            max_align = align;
        }
    }

    Ok(ComputedLayout {
        leaves,
        ref_offsets,
        size: align_up(offset, max_align),
        align: max_align,
    })
}

/// add-object-inline-struct-reflection (P4b-B): replicate the compiler's **class**
/// inline layout (`StructLayout._computeInlineLayout`,
/// `src/compiler/z42c.symbols/src/TypeModel/StructLayout.z42`) for a non-struct class.
///
/// Unlike a value struct (`compute`), a heap class only byte-packs its **value-struct**
/// fields into the object's `struct_bytes`/`struct_refs`; every non-struct field keeps a
/// real slot (a struct field also keeps a dead placeholder slot — see P3b stage 3). So
/// this walks the class's ordered `TypeDesc.fields`, skips non-struct fields, and places
/// each struct field at its object-relative byte offset (natural alignment), flattening
/// its reference leaves into the object-relative `ref_offsets` (indices into the object's
/// `struct_refs` side-table). Fields not present here are ordinary slots.
///
/// The result is validated by the caller against the authoritative delivered composed
/// `inline_layout` (`TypeDesc::inline_layout`) via `validate_against` — same three-layer
/// drift check as the value-struct path.
#[cfg(test)]
pub(crate) fn compute_class_inline(resolve: &TypeResolver, class_name: &str) -> Result<ComputedLayout> {
    let td = resolve(class_name).ok_or_else(|| {
        anyhow::anyhow!("class inline layout: unknown class `{class_name}`")
    })?;

    let mut offset: u32 = 0;
    let mut max_align: u32 = 1;
    let mut leaves: Vec<FieldLeaf> = Vec::new();
    let mut ref_offsets: Vec<u32> = Vec::new();

    for f in &td.fields {
        let ftype = &*f.type_tag;
        // Only value-struct fields are inlined; primitives / references stay in slots.
        let (sub_td, fq) = match resolve_named(resolve, class_name, ftype) {
            Some(pair) if pair.0.is_struct() => pair,
            _ => continue,
        };
        let _ = sub_td;
        let nested = compute_inner(resolve, &fq, 1)?;
        let align = if nested.align == 0 { 1 } else { nested.align };
        offset = align_up(offset, align);
        leaves.push(FieldLeaf {
            name: f.name.to_string(),
            byte_off: offset,
            size: nested.size,
            tag: ty::TAG_UNKNOWN,
            is_struct: true,
            is_ref: false,
            type_name: fq,
        });
        for r in &nested.ref_offsets {
            ref_offsets.push(offset + r);
        }
        offset += nested.size;
        if align > max_align {
            max_align = align;
        }
    }

    Ok(ComputedLayout {
        leaves,
        ref_offsets,
        size: align_up(offset, max_align),
        align: max_align,
    })
}

/// Get the float leaf ranges once per concrete blob layout. Resolve outside of arena borrows:
/// loading a nested type can publish runtime events and drain pending type loads.
pub(crate) fn float_field_ranges<'a>(
    layout: &'a StructTypeLayout, resolve: &TypeResolver<'_>, name: &str,
) -> Result<&'a [Range<usize>]> {
    if let Some(ranges) = layout.float_field_ranges.get() {
        return Ok(ranges);
    }
    if layout.has_overlapping_fields() {
        return Ok(layout.float_field_ranges.get_or_init(|| Box::new([])));
    }
    let mut ranges = Vec::new();
    collect_float_fields(resolve, name, layout, 0, 0, &mut ranges)?;
    ranges.sort_unstable_by_key(|range| range.start);
    if ranges.windows(2).any(|pair| pair[0].end > pair[1].start) {
        return Ok(layout.float_field_ranges.get_or_init(|| Box::new([])));
    }
    Ok(layout.float_field_ranges.get_or_init(|| ranges.into_boxed_slice()))
}

fn collect_float_fields(
    resolve: &TypeResolver<'_>, name: &str, layout: &StructTypeLayout,
    base: usize, depth: usize, ranges: &mut Vec<Range<usize>>,
) -> Result<()> {
    if depth > 64 {
        bail!("struct hash: nesting too deep / cyclic value struct `{name}`");
    }
    if layout.size == 0 || layout.has_overlapping_fields() {
        return Ok(());
    }
    let td = resolve(name).ok_or_else(|| anyhow::anyhow!("struct hash: unknown type `{name}`"))?;
    if layout.fields.is_empty() && !td.fields.is_empty() {
        let computed = compute(resolve, name)?;
        computed.validate_against(layout, name)?;
        for field in &computed.leaves {
            add_float_field(
                resolve, name, &field.type_name, field.is_struct,
                base + field.byte_off as usize, field.size as usize, depth, ranges,
            )?;
        }
        return Ok(());
    }
    if layout.fields.len() != td.fields.len() {
        bail!("struct hash: field table does not match type `{name}`");
    }
    for (field, slot) in layout.fields.iter().zip(&td.fields) {
        check_field_bounds(name, layout, field)?;
        add_float_field(
            resolve, name, &slot.type_tag, field.kind == ty::STRUCT_LEAF_STRUCT,
            base + field.offset as usize, field.size as usize, depth, ranges,
        )?;
    }
    Ok(())
}

fn add_float_field(
    resolve: &TypeResolver<'_>, owner: &str, name: &str, nested: bool, offset: usize,
    size: usize, depth: usize, ranges: &mut Vec<Range<usize>>,
) -> Result<()> {
    if size == 0 {
        return Ok(());
    }
    if nested {
        let (td, fq) = resolve_named(resolve, owner, name)
            .ok_or_else(|| anyhow::anyhow!("struct hash: unknown field type `{name}` in `{owner}`"))?;
        let layout = td.struct_layout_ref()
            .ok_or_else(|| anyhow::anyhow!("struct hash: missing layout for `{fq}`"))?;
        if layout.size != size {
            bail!("struct hash: mismatched nested layout for `{fq}` in `{owner}`");
        }
        collect_float_fields(resolve, &fq, layout, offset, depth + 1, ranges)?;
    } else if matches!((name, size), ("float" | "Std.Single", 4) | ("double" | "Std.Double", 8)) {
        ranges.push(offset..offset + size);
    }
    Ok(())
}

/// If `field_name` on `owner_td` is a value-struct field, return its resolved `(TypeDesc, fq_name)`;
/// otherwise `None` (primitive / reference field → ordinary slot). Avoids re-resolving `owner_td`
/// by name and uses `field_index` instead of scanning `fields`.
pub(crate) fn struct_field_target(
    resolve: &TypeResolver, owner_td: &TypeDesc, field_name: &str,
) -> Option<(Arc<TypeDesc>, String)> {
    let f = match owner_td.field_index.get(field_name) {
        Some(&slot) => owner_td.fields.get(slot)?,
        None => owner_td.fields.iter().find(|f| &*f.name == field_name)?,
    };
    resolve_named(resolve, &owner_td.name, &f.type_tag)
        .filter(|(t, _)| t.is_struct())
}

/// If `field_name` on class `owner_fq` is a value-struct field, return its fully-qualified
/// struct type name; otherwise `None` (primitive / reference field → ordinary slot). Used by
/// reflection tests to decide between the object-inline byte path and the plain-slot path.
#[cfg(test)]
pub(crate) fn struct_field_fq(
    resolve: &TypeResolver, owner_fq: &str, field_name: &str,
) -> Option<String> {
    let td = resolve(owner_fq)?;
    struct_field_target(resolve, &td, field_name).map(|(_, fq)| fq)
}

/// Resolve a field's declared type name to `(TypeDesc, fully-qualified name)`. Tries the
/// name as-is (already FQ, or the loader handles it), then the declaring type's namespace +
/// the short name (`Demo.Line`'s field `Point` → `Demo.Point`). Returns `None` for
/// primitives / unresolved names (→ treated as non-struct by the caller).
fn resolve_named(
    resolve: &TypeResolver, current_type_fq: &str, name: &str,
) -> Option<(Arc<TypeDesc>, String)> {
    let c = canon(name);
    if is_prim(c) || matches!(c, "str" | "string" | "object") {
        return None;
    }
    if let Some(td) = resolve(name) {
        return Some((td, name.to_string()));
    }
    if let Some(idx) = crate::zpkg::index::type_names::last_top_dot(current_type_fq) {
        let fq = format!("{}.{}", &current_type_fq[..idx], name);
        if let Some(td) = resolve(&fq) {
            return Some((td, fq));
        }
    }
    None
}

// ── Mirror of the compiler's canon / sizing / tag functions ──────────────────

/// Mirror of `Z42Type.Canon` — strip a trailing `?` and normalize numeric aliases to
/// canonical spellings. drop-short-primitive-aliases: the compiler's canonical name **is** the
/// C# keyword (`byte` / `sbyte` / …), so this is now just the `?` strip. Used for
/// size/alignment/kind (never for the decode tag, which mirrors `Tag.FromName` — see module docs).
fn canon(n: &str) -> &str {
    n.strip_suffix('?').unwrap_or(n)
}

fn is_prim(c: &str) -> bool {
    matches!(
        c,
        "sbyte"
            | "byte"
            | "short"
            | "ushort"
            | "int"
            | "uint"
            | "long"
            | "ulong"
            | "nint"
            | "nuint"
            | "float"
            | "double"
            | "bool"
            | "char"
    )
}

/// Mirror of `StructLayout._kindOf` for a non-struct field: `string` and every non-primitive
/// (array / class / interface / func / unknown) is an 8-byte reference leaf (PR-3 chunk 2c);
/// primitives are byte-packed.
fn leaf_is_ref(canon: &str) -> bool {
    !is_prim(canon)
}

/// Mirror of `StructLayout._sizeOf`: reference = 8 (PR-3 chunk 2c: `_sizeOf` 16→8B, global 8B
/// reference width); `char` = 4 (Unicode scalar); else by width. MUST stay byte-for-byte in
/// step with the compiler's `_sizeOf` — reflection field offsets derive from it.
fn size_of(canon: &str, is_ref: bool) -> u32 {
    if is_ref {
        return 8;
    }
    match canon {
        "sbyte" | "byte" | "bool" => 1,
        "short" | "ushort" => 2,
        "int" | "uint" | "float" | "char" => 4,
        "long" | "ulong" | "nint" | "nuint" | "double" => 8,
        _ => 8, // unknown primitive fallback (mirrors the compiler)
    }
}

/// Mirror of `Tag.FromName` (`ZbcFormat.z42:75`) — the exact function the codegen used to
/// bake each leaf's tag. Fed the *declared* type string (not canon), so the decode signedness
/// / width matches what was encoded. `string`/array/class → `Object` (a reference tag; the
/// precise reference tag is immaterial — reference leaves route through the `refs` side-table).
fn tag_from_name(t: &str) -> u8 {
    match t {
        "void" => ty::TAG_UNKNOWN,
        "bool" => ty::TAG_BOOL,
        "sbyte" => ty::TAG_I8,
        "short" => ty::TAG_I16,
        "int" => ty::TAG_I32,
        "long" | "nint" => ty::TAG_I64,
        "byte" => ty::TAG_U8,
        "ushort" => ty::TAG_U16,
        "uint" => ty::TAG_U32,
        "ulong" | "nuint" => ty::TAG_U64,
        "float" => ty::TAG_F32,
        "double" => ty::TAG_F64,
        "char" => ty::TAG_CHAR,
        "str" => ty::TAG_STR,
        _ => ty::TAG_OBJECT,
    }
}

/// Round `off` up to a multiple of `align` (mirror of `StructLayout._alignUp`).
fn align_up(off: u32, align: u32) -> u32 {
    if align <= 1 {
        return off;
    }
    let rem = off % align;
    if rem == 0 {
        off
    } else {
        off + (align - rem)
    }
}

#[cfg(test)]
#[path = "named_struct_layout_tests.rs"]
mod named_struct_layout_tests;
