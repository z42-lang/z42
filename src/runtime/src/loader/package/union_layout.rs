use crate::object::value::is_storage_name;
use crate::object::STRUCT_LEAF_STRUCT;
use crate::zpkg::ir::{ClassDesc, CLASS_FLAG_STRUCT};
use anyhow::{ensure, Result};
use rustc_hash::FxHashMap;

pub(super) fn validate_fields(classes: &[ClassDesc]) -> Result<()> {
    let mut unions = None;
    for class in classes {
        if !class.fields.iter().any(|field| is_storage_name(&field.type_tag)) {
            continue;
        }
        let unions = unions.get_or_insert_with(|| {
            classes.iter().filter_map(|entry| {
                Some((entry.name.as_str(), entry.union_layout.as_deref()?))
            }).collect::<FxHashMap<_, _>>()
        });
        let is_struct = class.class_flags & CLASS_FLAG_STRUCT != 0;
        let (owner_size, refs) = if is_struct {
            let layout = class.struct_layout.as_ref().ok_or_else(|| {
                anyhow::anyhow!("inline union fields of `{}` require a struct layout", class.name)
            })?;
            ensure!(class.fields.len() == class.struct_field_table.len(),
                "incomplete inline union field layout for `{}`", class.name);
            (layout.size, &layout.ref_offsets)
        } else {
            let object = class.object_layout.as_ref().ok_or_else(|| {
                anyhow::anyhow!("inline union fields of `{}` require an object layout", class.name)
            })?;
            ensure!(class.fields.len() == object.field_offsets.len()
                && class.fields.len() == object.field_sizes.len()
                && class.fields.len() == object.field_kinds.len(),
                "incomplete inline union field layout for `{}`", class.name);
            (object.size, &object.ref_offsets)
        };

        let extents: Vec<(u32, u32, u8)> = if is_struct {
            class.struct_field_table.iter().map(|f| (f.offset, f.size, f.kind)).collect()
        } else {
            let object = class.object_layout.as_ref().ok_or_else(|| {
                anyhow::anyhow!("inline union fields of `{}` require an object layout", class.name)
            })?;
            (0..class.fields.len())
                .map(|i| (object.field_offsets[i], object.field_sizes[i], object.field_kinds[i]))
                .collect()
        };

        for (i, field) in class.fields.iter().enumerate() {
            let (offset, size, _) = extents[i];
            ensure!(
                offset.checked_add(size).is_some_and(|end| end <= owner_size),
                "overlapping or out-of-bounds field `{}.{}`",
                class.name,
                field.name
            );
        }

        for (i, field) in class.fields.iter().enumerate() {
            if !is_storage_name(&field.type_tag) {
                continue;
            }
            let (offset, size, kind) = extents[i];
            let field_end = offset + size;
            let layout = unions.get(field.type_tag.as_str()).ok_or_else(|| {
                anyhow::anyhow!("missing inline union layout `{}`", field.type_tag)
            })?;
            let root = layout.root();
            ensure!(
                kind == STRUCT_LEAF_STRUCT && size == root.size && offset % root.align as u32 == 0,
                "inline union field `{}.{}` does not match its type layout",
                class.name,
                field.name
            );
            ensure!(
                refs.iter().all(|&reference| reference >= field_end
                    || reference.checked_add(8).is_some_and(|end| end <= offset)),
                "static reference overlaps inline union field `{}.{}`",
                class.name,
                field.name
            );
            if root.reference_count != 0 {
                ensure!(
                    extents.iter().enumerate().all(|(j, &(o_off, o_size, _))| {
                        j == i || o_size == 0 || o_off >= field_end || o_off.saturating_add(o_size) <= offset
                    }),
                    "overlapping or out-of-bounds field `{}.{}`",
                    class.name,
                    field.name
                );
            }
        }
    }
    Ok(())
}
