//! Frame storage for unions carrying references.
use crate::exec::builtin_abi::ArgSource;
use crate::exec::call::struct_arena::{StructSlotMut, StructSlotRef};
use crate::exec::ops::object::struct_leaf::as_struct_ref;
use crate::object::Value;
use crate::vm::VmContext;
use anyhow::{bail, Result};

const WORD_BYTES: usize = std::mem::size_of::<i64>();

pub(crate) fn read_cell(ctx: &VmContext, value: &Value, index: i64) -> Result<i64> {
    let (slot, frame) = as_struct_ref(value, "union cell")?;
    ctx.exec().with_struct_slot(slot, frame, |slot| {
        check_slot(&slot)?;
        let index = usize::try_from(index)?;
        let word = slot.bytes.chunks_exact(WORD_BYTES).nth(index)
            .ok_or_else(|| anyhow::anyhow!("invalid union cell index {index}"))?;
        Ok(i64::from_le_bytes(word.try_into()?))
    })?
}

pub(crate) fn read_ref(ctx: &VmContext, value: &Value, index: i64) -> Result<Value> {
    let (slot, frame) = as_struct_ref(value, "union reference")?;
    ctx.exec().with_struct_slot(slot, frame, |slot| {
        check_slot(&slot)?;
        let index = usize::try_from(index)?;
        slot.refs.get(index).copied().ok_or_else(|| anyhow::anyhow!("invalid union reference index {index}"))
    })?
}

/// The first register is the destination. The remaining registers contain a complete
/// byte image followed by the case's references, including nulls for inactive nested cases.
pub(crate) fn store(ctx: &VmContext, args: &(impl ArgSource + ?Sized)) -> Result<()> {
    if args.argc() == 0 { bail!("missing union destination"); }
    let (slot, frame) = as_struct_ref(args.arg(0)?, "union destination")?;
    ctx.exec().with_struct_slot_mut(slot, frame, |slot| replace(slot, args))?
}

fn check_slot(slot: &StructSlotRef<'_>) -> Result<()> {
    if !slot.is_reference_union() || slot.bytes.is_empty() || slot.bytes.len() % WORD_BYTES != 0 {
        bail!("invalid reference union storage for `{}`", slot.type_name);
    }
    Ok(())
}

// A packed union uses an integer in registers, but its nominal box must
// carry exactly the layout bytes (including non-power-of-two sizes).
fn check_packed(slot: &StructSlotRef<'_>) -> Result<()> {
    if !slot.type_name.starts_with("$union.") || !slot.refs.is_empty()
        || !(1..=WORD_BYTES).contains(&slot.bytes.len()) {
        bail!("invalid packed union storage for `{}`", slot.type_name);
    }
    Ok(())
}

fn valid_reference_payload(value: &Value) -> bool {
    // Values of type object also use these self-describing scalar representations.
    matches!(value, Value::Bool(_) | Value::Char(_) | Value::F64(_)
        | Value::Null | Value::Str(_) | Value::Object(_) | Value::Array(_)
        | Value::BoxedStruct(_) | Value::InterfaceRef(_) | Value::FuncRef(_) | Value::Closure(_))
}

fn replace(slot: &mut StructSlotMut<'_>, args: &(impl ArgSource + ?Sized)) -> Result<()> {
    check_slot(&slot.as_ref())?;
    let ref_start = 1 + slot.bytes.len() / WORD_BYTES;
    if !(ref_start..=ref_start + slot.refs.len()).contains(&args.argc()) {
        bail!("invalid union payload length for `{}`", slot.type_name);
    }
    for index in 1..ref_start {
        if !matches!(args.arg(index)?, Value::I64(_)) {
            bail!("non-integer union cell for `{}`", slot.type_name);
        }
    }
    for index in ref_start..args.argc() {
        if !valid_reference_payload(args.arg(index)?) {
            bail!("invalid union reference payload for `{}`", slot.type_name);
        }
    }

    // Arguments are rooted in registers. After validation, update bytes and
    // references inside the owner-thread arena before the next safepoint.
    for (index, cell) in slot.bytes.chunks_exact_mut(WORD_BYTES).enumerate() {
        if let Value::I64(bits) = args.arg(index + 1)? {
            cell.copy_from_slice(&bits.to_le_bytes());
        }
    }
    let active = args.argc() - ref_start;
    for (index, value) in slot.refs[..active].iter_mut().enumerate() {
        *value = *args.arg(ref_start + index)?;
    }
    slot.refs[active..].fill(Value::Null);
    Ok(())
}

fn fault(err: anyhow::Error) -> crate::exec::builtin_abi::BuiltinError {
    crate::exec::builtin_abi::BuiltinError::Internal(err.to_string())
}

#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;
    use crate::exec::builtin_abi as abi;

    #[builtin(name = "__union_pack_slot")]
    pub(crate) fn pack_slot(ctx: &VmContext, target: &Value, word: i64) -> Result<(), abi::BuiltinError> {
        let (slot, frame) = as_struct_ref(target, "packed union").map_err(fault)?;
        ctx.exec().with_struct_slot_mut(slot, frame, |slot| {
            check_packed(&slot.as_ref())?;
            let size = slot.bytes.len();
            slot.bytes.copy_from_slice(&word.to_le_bytes()[..size]);
            Ok(())
        }).map_err(fault)?.map_err(fault)
    }

    #[builtin(name = "__union_unpack_slot")]
    pub(crate) fn unpack_slot(ctx: &VmContext, source: &Value) -> Result<i64, abi::BuiltinError> {
        let (slot, frame) = as_struct_ref(source, "packed union").map_err(fault)?;
        ctx.exec().with_struct_slot(slot, frame, |slot| {
            check_packed(&slot)?;
            let mut bytes = [0; WORD_BYTES];
            bytes[..slot.bytes.len()].copy_from_slice(slot.bytes);
            Ok(i64::from_le_bytes(bytes))
        }).map_err(fault)?.map_err(fault)
    }

    #[builtin(name = "__union_cell")]
    pub(crate) fn cell(ctx: &VmContext, value: &Value, index: i64) -> Result<i64, abi::BuiltinError> {
        read_cell(ctx, value, index).map_err(fault)
    }

    #[builtin(name = "__union_ref")]
    pub(crate) fn reference(ctx: &VmContext, value: &Value, index: i64) -> Result<Value, abi::BuiltinError> {
        read_ref(ctx, value, index).map_err(fault)
    }

    #[builtin(name = "__union_array_read")]
    pub(crate) fn array_read(ctx: &VmContext, target: &Value, array: &Value, index: i64) -> Result<(), abi::BuiltinError> {
        crate::exec::ops::read_union_into(ctx, target, array, index)?;
        Ok(())
    }

    #[builtin(name = "__union_static_read", reenters)]
    pub(crate) fn static_read(ctx: &VmContext, field: &str, target: &Value) -> Result<(), abi::BuiltinError> {
        crate::exec::ops::read_union(ctx, field, target)?;
        Ok(())
    }

    #[builtin(name = "__union_static_write", reenters)]
    pub(crate) fn static_write(ctx: &VmContext, field: &str, value: &Value) -> Result<(), abi::BuiltinError> {
        crate::exec::ops::write_union(ctx, field, value)?;
        Ok(())
    }

    #[builtin(name = "__union_field_tag")]
    pub(crate) fn field_tag(ctx: &VmContext, owner: &Value, name: &str, width: i64) -> Result<i64, abi::BuiltinError> {
        Ok(crate::exec::ops::object::union_field::tag(ctx, owner, name, width)?)
    }

    #[builtin(name = "__union_field_read")]
    pub(crate) fn field_read(ctx: &VmContext, owner: &Value, name: &str, target: &Value) -> Result<Value, abi::BuiltinError> {
        Ok(crate::exec::ops::object::union_field::read(ctx, owner, name, target)?)
    }

    #[builtin(name = "__union_struct_read_word")]
    pub(crate) fn struct_read_word(ctx: &VmContext, owner: &Value, path: &str) -> Result<i64, abi::BuiltinError> {
        Ok(crate::exec::ops::object::union_struct::read_word(ctx, owner, path)?)
    }

    #[builtin(name = "__union_struct_read")]
    pub(crate) fn struct_read(ctx: &VmContext, owner: &Value, path: &str, target: &Value) -> Result<(), abi::BuiltinError> {
        Ok(crate::exec::ops::object::union_struct::read(ctx, owner, path, target)?)
    }

    #[builtin(name = "__union_struct_write")]
    pub(crate) fn struct_write(ctx: &VmContext, owner: &Value, path: &str, value: &Value) -> Result<(), abi::BuiltinError> {
        Ok(crate::exec::ops::object::union_struct::write(ctx, owner, path, value)?)
    }
}

pub(crate) const STORE: &[crate::exec::builtin_abi::BuiltinDesc] = &[crate::exec::builtin_abi::BuiltinDesc {
    name: "__union_store",
    // The destination is followed by cells and references. Its layout
    // supplies the argument counts, including the optional reference tail.
    params: &[crate::exec::builtin_abi::ParamKind::Any],
    ret: crate::exec::builtin_abi::RetKind::Void,
    flags: crate::exec::builtin_abi::BuiltinFlags { blocking: false, pure: false, reenters: false },
    call_regs: |ctx, this, regs, indices| store_builtin(ctx, &crate::exec::builtin_abi::RegArgs::new(this, regs, indices)),
    call_slice: |ctx, args| store_builtin(ctx, args),
}];

fn store_builtin(ctx: &VmContext, args: &(impl ArgSource + ?Sized)) -> crate::exec::builtin_abi::CallResult {
    store(ctx, args).map(|()| None).map_err(|err| Box::new(fault(err)))
}

#[cfg(test)]
#[path = "union_frame_tests.rs"]
mod tests;
