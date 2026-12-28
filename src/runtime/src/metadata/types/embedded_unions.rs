//! Derive the tagged regions of inline structs from the delivered TYPE descriptors.
use crate::object::{EmbeddedUnion, FieldSlot, STRUCT_LEAF_STRUCT};
use crate::zpkg::ir::ClassDesc;
use anyhow::{Result, ensure};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;

pub(super) type Regions = FxHashMap<String, Box<[EmbeddedUnion]>>;

// A consumer may embed a foreign struct without declaring its nominal type.
// These private TYPE records only describe the bytes nested in local fields.
pub(super) const IMPORTED_LAYOUT: &str = "$embedded.";

/// Preserve the base's tagged regions and append only this class's own fields.
pub(super) fn attach_union_refs<'a>(
    composed: &mut crate::object::ObjectLayout, fields: &[FieldSlot], own_count: usize,
    lookup: impl Fn(&str) -> (Option<&'a Arc<crate::zpkg::ir::UnionLayoutDesc>>, &'a [EmbeddedUnion]),
) {
    let first = fields.len().saturating_sub(own_count);
    let mut own = Vec::new();
    for (i, field) in fields.iter().enumerate().skip(first) {
        if composed.field_kinds.get(i) != Some(&STRUCT_LEAF_STRUCT) { continue; }
        let offset = composed.field_offsets[i];
        let (direct, embedded) = lookup(&field.type_tag);
        if let Some(plan) = direct.filter(|plan| plan.root().reference_count != 0) {
            own.push((offset, plan.clone()));
        }
        own.extend(embedded.iter().map(|region| (offset + region.offset, region.plan.clone())));
    }
    if !own.is_empty() {
        composed.union_refs = composed.union_refs.iter().cloned().chain(own).collect();
    }
}

fn layout_key(class: &ClassDesc) -> &str {
    class.name.strip_prefix(IMPORTED_LAYOUT).unwrap_or(&class.name)
}

pub(super) fn build(classes: &[ClassDesc]) -> Result<Regions> {
    let mut regions = Regions::default();
    if !classes.iter().any(|class| {
        class.name.starts_with(IMPORTED_LAYOUT)
            || class
                .union_layout
                .as_ref()
                .is_some_and(|plan| plan.root().reference_count != 0)
    }) {
        return Ok(regions);
    }
    let mut types = FxHashMap::default();
    for class in classes {
        let key = layout_key(class);
        if key != class.name {
            ensure!(
                !key.is_empty() && class.struct_layout.is_some() && class.union_layout.is_none(),
                "invalid imported struct layout `{}`",
                class.name
            );
        }
        if let Some(previous) = types.insert(key, class) {
            ensure!(
                previous.name == key && class.name == key,
                "conflicting local and imported layouts for `{key}`"
            );
        }
    }
    let mut pending = FxHashSet::default();
    let mut done = FxHashSet::default();
    for class in classes {
        collect(class, &types, &mut pending, &mut done, &mut regions, 0)?;
    }
    for class in classes {
        if let Some(name) = class.name.strip_prefix(IMPORTED_LAYOUT) {
            ensure!(
                regions.contains_key(name),
                "missing tagged regions for imported layout `{name}`"
            );
        }
    }
    if !regions.is_empty() {
        validate_objects(classes, &types, &regions)?;
    }
    Ok(regions)
}

fn collect<'a>(
    class: &'a ClassDesc,
    types: &FxHashMap<&str, &'a ClassDesc>,
    pending: &mut FxHashSet<&'a str>,
    done: &mut FxHashSet<&'a str>,
    regions: &mut Regions,
    depth: usize,
) -> Result<()> {
    let name = layout_key(class);
    let Some(storage) = &class.struct_layout else {
        return Ok(());
    };
    if done.contains(name) || class.union_layout.is_some() {
        return Ok(());
    }
    ensure!(
        depth < 256 && pending.insert(name),
        "cyclic or excessively nested struct layout for `{name}`"
    );
    let mut output = Vec::new();
    let mut tagged_field_indices = Vec::new();
    for (idx, (field, cell)) in class.fields.iter().zip(&class.struct_field_table).enumerate() {
        if cell.kind != STRUCT_LEAF_STRUCT {
            continue;
        }
        let Some(child) = types.get(field.type_tag.as_str()).copied() else {
            continue;
        };
        if let Some(plan) = &child.union_layout {
            if plan.root().reference_count != 0 {
                ensure!(
                    cell.size == plan.root().size,
                    "union field region size differs in `{name}`"
                );
                tagged_field_indices.push(idx);
                output.push(EmbeddedUnion {
                    offset: cell.offset,
                    first_ref: 0,
                    plan: plan.clone(),
                });
            }
        } else {
            collect(child, types, pending, done, regions, depth + 1)?;
            if let Some(nested) = regions.get(layout_key(child)) {
                ensure!(
                    child
                        .struct_layout
                        .as_ref()
                        .is_some_and(|layout| layout.size == cell.size),
                    "embedded struct region size differs in `{name}`"
                );
                tagged_field_indices.push(idx);
                for region in nested {
                    let offset = cell.offset.checked_add(region.offset).ok_or_else(|| {
                        anyhow::anyhow!("embedded union offset overflow in `{name}`")
                    })?;
                    output.push(EmbeddedUnion {
                        offset,
                        first_ref: 0,
                        plan: region.plan.clone(),
                    });
                }
            }
        }
    }
    if !output.is_empty() {
        ensure!(
            class.fields.len() == class.struct_field_table.len(),
            "incomplete embedded union struct fields for `{name}`"
        );
        let extents: Vec<(u32, u32)> = class
            .struct_field_table
            .iter()
            .map(|cell| (cell.offset, cell.size))
            .collect();
        validate_extents(name, storage.size, &extents, &tagged_field_indices)?;
        output.sort_unstable_by_key(|region| region.offset);
        let mut end = 0;
        let mut next_slot = storage.ref_offsets.len();
        for region in &mut output {
            let root = region.plan.root();
            let start = region.offset;
            let last = start
                .checked_add(root.size)
                .ok_or_else(|| anyhow::anyhow!("embedded union offset overflow"))?;
            ensure!(
                start >= end
                    && last <= storage.size
                    && start % root.align as u32 == 0,
                "invalid or overlapping embedded union region in `{name}`"
            );
            region.first_ref = next_slot;
            next_slot = region.refs().end;
            end = last;
        }
        ensure!(
            fixed_refs_disjoint(&storage.ref_offsets, &output, 0),
            "invalid or overlapping embedded union region in `{name}`"
        );
        regions.insert(name.to_owned(), output.into_boxed_slice());
    }
    pending.remove(name);
    done.insert(name);
    Ok(())
}

fn validate_extents(
    name: &str,
    size: u32,
    extents: &[(u32, u32)],
    tagged_indices: &[usize],
) -> Result<()> {
    // One tagged field only needs one bounds and overlap scan in any order.
    if let &[i] = tagged_indices {
        let (start, width) = extents[i];
        let end = u64::from(start) + u64::from(width);
        for (j, &(offset, len)) in extents.iter().enumerate() {
            let last = u64::from(offset) + u64::from(len);
            ensure!(
                last <= u64::from(size)
                    && (j == i || len == 0 || u64::from(offset) >= end || last <= u64::from(start)),
                "overlapping or out-of-bounds embedded union member in `{name}`"
            );
        }
        return Ok(());
    }
    // A span outside the envelope of all previous fields cannot intersect any of them.
    let (mut low, mut high) = (size, 0);
    let mut disjoint = true;
    for &(offset, width) in extents {
        let end = u64::from(offset) + u64::from(width);
        ensure!(
            end <= u64::from(size),
            "overlapping or out-of-bounds embedded union member in `{name}`"
        );
        let end = end as u32;
        disjoint &= offset >= high || end <= low;
        low = low.min(offset);
        high = high.max(end);
    }
    if disjoint {
        return Ok(());
    }
    // Only intersections involving a tagged member are forbidden.
    for &i in tagged_indices {
        let (off, width) = extents[i];
        let end = off + width;
        for (j, &(o_off, o_width)) in extents.iter().enumerate() {
            if j == i || o_width == 0 {
                continue;
            }
            ensure!(
                o_off >= end || o_off + o_width <= off,
                "overlapping or out-of-bounds embedded union member in `{name}`"
            );
        }
    }
    Ok(())
}

// Regions have checked, non-overlapping extents in offset order. Only the
// last region starting before a slot's end can reach into it if any do.
fn fixed_refs_disjoint(refs: &[u32], regions: &[EmbeddedUnion], base: u32) -> bool {
    let start = |region: &EmbeddedUnion| base + region.offset;
    let ordered = refs.is_sorted();
    let mut next = 0;
    for &offset in refs {
        let end = u64::from(offset) + 8;
        if ordered {
            while next < regions.len() && u64::from(start(&regions[next])) < end {
                next += 1;
            }
        } else {
            next = regions.partition_point(|region| u64::from(start(region)) < end);
        }
        if next != 0 {
            let region = &regions[next - 1];
            if start(region) + region.plan.root().size > offset {
                return false;
            }
        }
    }
    true
}

fn no_ref_overlap(refs: &[u32], start: u32, last: u32) -> bool {
    refs.iter()
        .all(|&offset| offset >= last || offset.checked_add(8).is_some_and(|end| end <= start))
}

fn validate_objects(
    classes: &[ClassDesc],
    types: &FxHashMap<&str, &ClassDesc>,
    regions: &Regions,
) -> Result<()> {
    for class in classes {
        if class.struct_layout.is_some()
            || !class
                .fields
                .iter()
                .any(|f| regions.contains_key(&f.type_tag))
        {
            continue;
        }
        let name = &class.name;
        let storage = class
            .object_layout
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("missing embedded union object layout for `{name}`"))?;
        ensure!(
            class.fields.len() == storage.field_offsets.len()
                && class.fields.len() == storage.field_sizes.len()
                && class.fields.len() == storage.field_kinds.len(),
            "incomplete embedded union object fields for `{name}`"
        );
        let extents: Vec<(u32, u32)> = storage
            .field_offsets
            .iter()
            .copied()
            .zip(storage.field_sizes.iter().copied())
            .collect();
        let tagged_indices: Vec<usize> = class
            .fields
            .iter()
            .enumerate()
            .filter_map(|(i, f)| regions.contains_key(&f.type_tag).then_some(i))
            .collect();
        validate_extents(name, storage.size, &extents, &tagged_indices)?;
        for index in tagged_indices {
            let field = &class.fields[index];
            let nested = &regions[&field.type_tag];
            let Some(child) = types
                .get(field.type_tag.as_str())
                .and_then(|c| c.struct_layout.as_ref())
            else {
                anyhow::bail!("missing struct layout for `{}`", field.type_tag);
            };
            let offset = storage.field_offsets[index];
            ensure!(
                storage.field_kinds[index] == STRUCT_LEAF_STRUCT
                    && storage.field_sizes[index] == child.size,
                "embedded union object field `{name}.{}` does not match its type layout",
                field.name
            );
            // The checked field extent contains every nested region. Object
            // fields may be reordered, so start a fresh scan for each one.
            let valid = if let [region] = nested.as_ref() {
                let start = offset + region.offset;
                let root = region.plan.root();
                start % root.align as u32 == 0
                    && no_ref_overlap(&storage.ref_offsets, start, start + root.size)
            } else {
                nested.iter().all(|r| (offset + r.offset) % r.plan.root().align as u32 == 0)
                    && fixed_refs_disjoint(&storage.ref_offsets, nested, offset)
            };
            ensure!(
                valid,
                "invalid embedded union region in `{name}.{}`",
                field.name
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "embedded_union_tests.rs"]
mod tests;
