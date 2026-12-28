use super::analysis::IrAnalysis;
use super::prepare_helpers::{is_int_reg, packed_call_operands, reg_is_i32};
use super::*;
use z42_rs::engine::ir::IrCallSite;

pub(super) struct CallTail {
    pub(super) site: u16,
    /// The accumulator for an add, otherwise the original call destination.
    pub(super) operand: u16,
    pub(super) flags: u8,
    pub(super) result: u16,
    /// Only Call + Convert + Add eliminates a second temporary.
    pub(super) intermediate: Option<u16>,
}

fn elidable(analysis: &IrAnalysis, reg: u32) -> bool {
    let i = reg as usize;
    i < analysis.defs.len() && !analysis.pinned[i] && analysis.defs[i] == 1 && analysis.uses[i] == 1
}

fn match_add(
    insn: &IrInsn,
    call_dst: u32,
    converted: Option<u32>,
    types: &[IrType],
    max_reg: u32,
) -> Option<(u16, u16)> {
    let IrInsn::Add { dst, a, b } = *insn else {
        return None;
    };
    let value = converted.unwrap_or(call_dst);
    let acc = match (a == value, b == value) {
        (true, false) => b,
        (false, true) => a,
        _ => return None,
    };
    // Only an unconverted call result may still have an unknown type.
    let untyped_call =
        converted.is_none() && matches!(types.get(value as usize), Some(IrType::Unknown));
    if acc == call_dst
        || dst >= max_reg
        || !is_int_reg(types, dst)
        || !is_int_reg(types, acc)
        || !(is_int_reg(types, value) || untyped_call)
        || reg_is_u64(types, a)
        || reg_is_u64(types, b)
    {
        return None;
    }
    Some((u16::try_from(acc).ok()?, u16::try_from(dst).ok()?))
}

pub(super) fn match_call_tail(
    dst: u32,
    site: u32,
    following: &[IrInsn],
    sites: &[IrCallSite],
    types: &[IrType],
    analysis: &IrAnalysis,
) -> Option<CallTail> {
    if !elidable(analysis, dst) {
        return None;
    }
    let max_reg = analysis.defs.len() as u32;
    let site = u16::try_from(site).ok()?;
    packed_call_operands(sites.get(usize::from(site))?, max_reg)?;
    let first = following.first()?;
    let (operand, result, tag, intermediate) = if let IrInsn::Convert {
        dst: tmp,
        src,
        to_tag,
    } = *first
    {
        if src != dst
            || tmp >= max_reg
            || !matches!(types.get(dst as usize), Some(IrType::Unknown))
            || !is_fast_convert_prim_tag(to_tag)
        {
            return None;
        }
        let add = following
            .get(1)
            .filter(|_| matches!(to_tag, type_tag::I32 | type_tag::I64) && elidable(analysis, tmp))
            .and_then(|op| match_add(op, dst, Some(tmp), types, max_reg));
        let Some((acc, result)) = add else {
            return Some(CallTail {
                site,
                operand: dst as u16,
                flags: to_tag,
                result: tmp as u16,
                intermediate: None,
            });
        };
        (acc, result, to_tag, Some(tmp as u16))
    } else {
        let (acc, result) = match_add(first, dst, None, types, max_reg)?;
        (acc, result, 0, None)
    };
    let wrap = if reg_is_i32(types, u32::from(result)) {
        CALL_FAST_WRAP_I32
    } else {
        0
    };
    Some(CallTail {
        site,
        operand,
        flags: CALL_FAST_HAS_ADD | wrap | tag,
        result,
        intermediate,
    })
}
