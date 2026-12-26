use super::*;

use super::analysis::IrAnalysis;

#[inline]
pub(super) fn as_int_const(insn: &IrInsn) -> Option<(u32, i64)> {
    match *insn {
        IrInsn::ConstI32 { dst, val } => Some((dst, i64::from(val))),
        IrInsn::ConstI64 { dst, val } => Some((dst, val)),
        _ => None,
    }
}

#[inline]
pub(super) fn may_suspend_or_call(insn: &IrInsn) -> bool {
    matches!(
        insn,
        IrInsn::Call { .. }
            | IrInsn::VCall { .. }
            | IrInsn::CallIndirect { .. }
            | IrInsn::Builtin { .. }
            | IrInsn::ObjNew { .. }
            | IrInsn::CallNative { .. }
            | IrInsn::CallNativeVtable { .. }
    )
}

#[inline]
pub(super) fn pow2_shift(val: i64) -> Option<u8> {
    if val >= 2 && (val & (val - 1)) == 0 {
        let shift = val.trailing_zeros() as u8;
        (shift >= 1 && shift < 63).then_some(shift)
    } else {
        None
    }
}

#[inline(always)]
pub(super) fn is_int_reg(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied().is_some_and(IrType::is_integer)
}

#[inline(always)]
pub(super) fn reg_is_i32(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied() == Some(IrType::I32)
}

#[inline(always)]
pub(super) fn encode_add_flags(types: &[IrType], dst: u32, a: u32, b: u32, imm_is_lhs: bool) -> u8 {
    u8::from(reg_is_u64(types, a))
        | (u8::from(reg_is_u64(types, b)) << 1)
        | if imm_is_lhs { ADD_FLAG_IMM_LHS } else { 0 }
        | if reg_is_i32(types, dst) { ADD_FLAG_WRAP_I32 } else { 0 }
}

#[inline(always)]
pub(super) fn encode_sub_flags(types: &[IrType], dst: u32, a: u32, b: u32) -> u8 {
    (if pair_u64(types, a, b) { SUB_FLAG_ANY_U64 } else { 0 })
        | if reg_is_i32(types, dst) { SUB_FLAG_WRAP_I32 } else { 0 }
}

pub(super) fn load_add(
    load: &IrInsn,
    add: &IrInsn,
    types: &[IrType],
    analysis: &IrAnalysis,
) -> Option<(BcOp, usize, usize)> {
    let IrInsn::Add { dst, a, b } = *add else {
        return None;
    };
    let t = match *load {
        IrInsn::ArrayGet { dst, erased: 0, .. } | IrInsn::FieldGet { dst, .. } => dst,
        _ => return None,
    };
    if a == b
        || (a != t && b != t)
        || analysis.pinned[t as usize]
        || analysis.defs[t as usize] != 1
        || analysis.uses[t as usize] != 1
        || !is_int_reg(types, dst)
        || !is_int_reg(types, a)
        || !is_int_reg(types, b)
        || reg_is_u64(types, a)
        || reg_is_u64(types, b)
    {
        return None;
    }
    let acc = if a == t { b as u16 } else { a as u16 };
    let wrap_i32 = reg_is_i32(types, dst);
    let dst = dst as u16;
    let op = match (*load, types.get(t as usize)?) {
        (IrInsn::ArrayGet { arr, idx, .. }, IrType::I32) => BcOp::ArrayGetI32AddI64 {
            wrap_i32,
            dst,
            acc,
            arr: arr as u16,
            idx: idx as u16,
        },
        (IrInsn::ArrayGet { arr, idx, .. }, IrType::I64) => BcOp::ArrayGetI64Add {
            wrap_i32,
            dst,
            acc,
            arr: arr as u16,
            idx: idx as u16,
        },
        (IrInsn::FieldGet { obj, ic_ptr, .. }, IrType::I32 | IrType::I64) if !ic_ptr.is_null() => {
            BcOp::FieldGetAdd {
                wrap_i32,
                dst,
                acc,
                obj: obj as u16,
                ic_ptr,
            }
        }
        _ => return None,
    };
    Some((op, t as usize, usize::from(dst)))
}
