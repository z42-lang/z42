use crate::object::value::union_blob::is_storage_name;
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

        let mut end = 0;
        for (i, field) in class.fields.iter().enumerate() {
            let (offset, size, kind) = if is_struct {
                let field = &class.struct_field_table[i];
                (field.offset, field.size, field.kind)
            } else {
                let object = class.object_layout.as_ref().unwrap();
                (object.field_offsets[i], object.field_sizes[i], object.field_kinds[i])
            };
            ensure!(offset >= end && offset.checked_add(size).is_some_and(|end| end <= owner_size),
                "overlapping or out-of-bounds field `{}.{}`", class.name, field.name);
            end = offset + size;
            if !is_storage_name(&field.type_tag) { continue; }
            let layout = unions.get(field.type_tag.as_str()).ok_or_else(|| {
                anyhow::anyhow!("missing inline union layout `{}`", field.type_tag)
            })?;
            let root = layout.root();
            ensure!(kind == STRUCT_LEAF_STRUCT && size == root.size && offset % root.align as u32 == 0,
                "inline union field `{}.{}` does not match its type layout", class.name, field.name);
            ensure!(!is_struct || root.reference_count == 0,
                "inline union field `{}.{}` requires reference-free storage", class.name, field.name);
            ensure!(refs.iter().all(|&reference| reference >= end
                || reference.checked_add(8).is_some_and(|end| end <= offset)),
                "static reference overlaps inline union field `{}.{}`", class.name, field.name);
        }
    }
    Ok(())
}
