//! Translate frame union values into heap images before publication.
use crate::exec::ops::object::struct_leaf::as_struct_ref;
use crate::object::value::union_blob;
use crate::object::Value;
use crate::vm::VmContext;
use crate::zpkg::ir::UnionLayoutDesc;
use anyhow::{ensure, Result};
use smallvec::SmallVec;
pub(crate) use union_blob::PinnedValues;

pub(crate) fn with_encoded(
    ctx: &VmContext, value: &Value, expected: &str, size: usize, plan: Option<&UnionLayoutDesc>,
    write: impl FnOnce(&[u8]) -> Result<()>,
) -> Result<()> {
    let reference_count = plan.map_or(0, |plan| plan.root().reference_count as usize);
    if let Value::I64(bits) = value {
        ensure!(size <= 8 && reference_count == 0, "invalid packed union value");
        return write(&bits.to_le_bytes()[..size]);
    }
    let (slot, frame) = as_struct_ref(value, "inline union source")?;
    let check = |source: &crate::exec::call::struct_arena::StructSlot| {
        ensure!(source.type_name.as_ref() == expected && source.bytes.len() == size
            && source.refs.len() == reference_count, "inline union storage type mismatch");
        Ok(())
    };
    let Some(plan) = plan.filter(|_| reference_count != 0) else {
        return ctx.exec().with_struct_slot(slot, frame, |source| {
            check(source)?;
            write(&source.bytes)
        })?;
    };

    let mut bytes = SmallVec::<[u8; 64]>::new();
    let mut refs = SmallVec::<[Value; 4]>::new();
    ctx.exec().with_struct_slot(slot, frame, |source| {
        check(source)?;
        bytes.extend_from_slice(&source.bytes);
        refs.extend_from_slice(&source.refs);
        Ok::<(), anyhow::Error>(())
    })??;
    union_blob::with_encoded_payload(Some(ctx.heap()), plan, &mut bytes, &refs, write)
}
