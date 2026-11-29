//! Derive the tagged regions of inline structs from the delivered TYPE descriptors.
use crate::object::{EmbeddedUnion, STRUCT_LEAF_STRUCT};
use crate::zpkg::ir::ClassDesc;
use anyhow::{Result, ensure};
use rustc_hash::{FxHashMap, FxHashSet};

pub(super) type Regions = FxHashMap<String, Box<[EmbeddedUnion]>>;

pub(super) fn build(classes: &[ClassDesc]) -> Result<Regions> {
    let mut regions = Regions::default();
    if !classes.iter().any(|class| {
        class
            .union_layout
            .as_ref()
            .is_some_and(|plan| plan.root().reference_count != 0)
    }) {
        return Ok(regions);
    }
    let types = classes
        .iter()
        .map(|class| (class.name.as_str(), class))
        .collect();
    let mut pending = FxHashSet::default();
    let mut done = FxHashSet::default();
    for class in classes {
        collect(class, &types, &mut pending, &mut done, &mut regions, 0)?;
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
    let name = class.name.as_str();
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
    for (field, cell) in class.fields.iter().zip(&class.struct_field_table) {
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
                output.push(EmbeddedUnion {
                    offset: cell.offset,
                    first_ref: 0,
                    plan: plan.clone(),
                });
            }
        } else {
            collect(child, types, pending, done, regions, depth + 1)?;
            if let Some(nested) = regions.get(&child.name) {
                ensure!(
                    child
                        .struct_layout
                        .as_ref()
                        .is_some_and(|layout| layout.size == cell.size),
                    "embedded struct region size differs in `{name}`"
                );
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
        validate_extents(
            name,
            storage.size,
            class
                .struct_field_table
                .iter()
                .map(|cell| (cell.offset, cell.size)),
        )?;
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
                    && start % root.align as u32 == 0
                    && no_ref_overlap(&storage.ref_offsets, start, last),
                "invalid or overlapping embedded union region in `{name}`"
            );
            region.first_ref = next_slot;
            next_slot = region.refs().end;
            end = last;
        }
        regions.insert(name.to_owned(), output.into_boxed_slice());
    }
    pending.remove(name);
    done.insert(name);
    Ok(())
}

fn validate_extents(
    name: &str,
    size: u32,
    extents: impl Iterator<Item = (u32, u32)>,
) -> Result<()> {
    let mut end = 0;
    for (offset, width) in extents {
        ensure!(
            offset >= end && offset.checked_add(width).is_some_and(|last| last <= size),
            "overlapping or out-of-bounds embedded union member in `{name}`"
        );
        end = offset + width;
    }
    Ok(())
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
        validate_extents(
            name,
            storage.size,
            storage
                .field_offsets
                .iter()
                .copied()
                .zip(storage.field_sizes.iter().copied()),
        )?;
        for (index, field) in class.fields.iter().enumerate() {
            let Some(nested) = regions.get(&field.type_tag) else {
                continue;
            };
            let child = types[field.type_tag.as_str()]
                .struct_layout
                .as_ref()
                .unwrap();
            let offset = storage.field_offsets[index];
            ensure!(
                storage.field_kinds[index] == STRUCT_LEAF_STRUCT
                    && storage.field_sizes[index] == child.size,
                "embedded union object field `{name}.{}` does not match its type layout",
                field.name
            );
            for region in nested {
                let start = offset + region.offset;
                let root = region.plan.root();
                ensure!(
                    start % root.align as u32 == 0
                        && no_ref_overlap(&storage.ref_offsets, start, start + root.size),
                    "invalid embedded union region in `{name}.{}`",
                    field.name
                );
            }
        }
    }
    Ok(())
}
