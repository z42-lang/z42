//! Triangle and diamond CFG if-conversion pattern matchers (`SelectOpI64`).

use super::*;
use super::analysis::IrAnalysis;
use super::dom::strictly_dominates;
use super::prepare_helpers::{as_int_const, is_int_reg};

pub(super) enum TriangleAction {
    SetImm { dst: u32, imm: i32 },
    SetReg { dst: u32, src: u32 },
    AddReg { dst: u32, rhs: u32 },
}


pub(super) fn match_triangle_arm(
    arm_body: &[IrInsn],
    types: &[IrType],
    analysis: &IrAnalysis,
    head_consts: &[Option<i64>],
) -> Option<TriangleAction> {
    let signed_int = |r: u32| is_int_reg(types, r) && !reg_is_u64(types, r);
    match *arm_body {
        [ref ins] => {
            if let Some((dst, val)) = as_int_const(ins) {
                if signed_int(dst) {
                    if let Ok(imm) = i32::try_from(val) {
                        return Some(TriangleAction::SetImm { dst, imm });
                    }
                }
            }
            match *ins {
                IrInsn::Copy { dst, src } if signed_int(dst) && signed_int(src) => {
                    if let Some(imm) = head_consts
                        .get(src as usize)
                        .copied()
                        .flatten()
                        .and_then(|v| i32::try_from(v).ok())
                    {
                        Some(TriangleAction::SetImm { dst, imm })
                    } else {
                        Some(TriangleAction::SetReg { dst, src })
                    }
                }
                IrInsn::Add { dst, a, b } if signed_int(dst) && signed_int(a) && signed_int(b) => {
                    if a == dst {
                        Some(TriangleAction::AddReg { dst, rhs: b })
                    } else if b == dst {
                        Some(TriangleAction::AddReg { dst, rhs: a })
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        [ref first, IrInsn::Copy { dst, src }] if signed_int(dst) => {
            let tmp_dead = !analysis.pinned[src as usize]
                && analysis.defs[src as usize] == 1
                && analysis.uses[src as usize] == 1;
            if !tmp_dead {
                return None;
            }
            if let Some((c_dst, val)) = as_int_const(first) {
                if c_dst == src {
                    if let Ok(imm) = i32::try_from(val) {
                        return Some(TriangleAction::SetImm { dst, imm });
                    }
                }
            }
            if let IrInsn::Add { dst: a_dst, a, b } = *first {
                if a_dst == src && signed_int(a) && signed_int(b) {
                    if a == dst {
                        return Some(TriangleAction::AddReg { dst, rhs: b });
                    } else if b == dst {
                        return Some(TriangleAction::AddReg { dst, rhs: a });
                    }
                }
            }
            None
        }
        _ => None,
    }
}

pub(super) enum DiamondArm {
    CopyReg {
        dst: u32,
        src: u32,
    },
    /// Compute `scratch = src + imm` via `BcOp::AddImm`, then conditionally select into `dst`.
    /// `scratch` is an arm-local dead temp/const register (or `None` to borrow the dead `Cmp` dst).
    AddImm {
        dst: u32,
        src: u32,
        imm: i32,
        scratch: Option<u32>,
        add_ii: u16,
    },
    /// Materialize `scratch = imm` via `BcOp::ConstI64`, then conditionally select into `dst`.
    SetImm {
        dst: u32,
        imm: i64,
        scratch: Option<u32>,
    },
}

impl DiamondArm {
    pub(super) fn dst(&self) -> u32 {
        match *self {
            Self::CopyReg { dst, .. } | Self::AddImm { dst, .. } | Self::SetImm { dst, .. } => dst,
        }
    }

    pub(super) fn src_reg(&self) -> Option<u32> {
        match *self {
            Self::CopyReg { src, .. } | Self::AddImm { src, .. } => Some(src),
            Self::SetImm { .. } => None,
        }
    }
}

/// True when `ins` unconditionally produces an `I64` runtime value (or traps
/// before reaching any subsequent instruction) for a signed integer register.
fn is_guaranteed_i64_def(ins: &IrInsn, types: &[IrType]) -> bool {
    match *ins {
        IrInsn::ConstI32 { dst, .. }
        | IrInsn::ConstI64 { dst, .. }
        | IrInsn::Add { dst, .. }
        | IrInsn::Sub { dst, .. }
        | IrInsn::Mul { dst, .. }
        | IrInsn::Div { dst, .. }
        | IrInsn::Rem { dst, .. }
        | IrInsn::BitAnd { dst, .. }
        | IrInsn::BitOr { dst, .. }
        | IrInsn::BitXor { dst, .. }
        | IrInsn::Shl { dst, .. }
        | IrInsn::Shr { dst, .. }
        | IrInsn::Neg { dst, .. }
        | IrInsn::BitNot { dst, .. }
        | IrInsn::ArrayLen { dst, .. } => is_int_reg(types, dst) && !reg_is_u64(types, dst),
        _ => false,
    }
}

/// True when `reg` is guaranteed to hold an initialized `value_tag::I64` at the
/// tail of `b_idx` so speculative `BcOp::AddImm` cannot introduce a spurious
/// type/null error on an untaken diamond arm.
pub(super) fn is_definitely_i64_at(
    reg: u32,
    b_idx: usize,
    body_prefix: &[IrInsn],
    ir: &IrFunction,
    blocks: &[IrBlock],
    insns: &[IrInsn],
    types: &[IrType],
    idom: &[usize],
) -> bool {
    if !is_int_reg(types, reg) || reg_is_u64(types, reg) {
        return false;
    }
    // Fast case: last write to `reg` in the branch block itself produces I64.
    for ins in body_prefix.iter().rev() {
        if ins.written_reg() == Some(reg) {
            return is_guaranteed_i64_def(ins, types);
        }
    }
    // Otherwise require `reg` not to be a caller-supplied param, have at least
    // one definition strictly dominating `b_idx`, and every definition produce I64.
    if reg < ir.param_count || idom.is_empty() {
        return false;
    }
    let mut has_dom_def = false;
    for (bi, blk) in blocks.iter().enumerate() {
        let s = blk.insns_start as usize;
        let e = s + blk.insns_len as usize;
        for ins in &insns[s..e] {
            if ins.written_reg() == Some(reg) {
                if !is_guaranteed_i64_def(ins, types) {
                    return false;
                }
                if strictly_dominates(idom, bi, b_idx) {
                    has_dom_def = true;
                }
            }
        }
    }
    has_dom_def
}

/// Match a pure single-predecessor diamond arm writing one signed integer register
/// (`Copy`, `ConstI32/I64`, or `src +/- imm32` with optional arm-local const/temp).
pub(super) fn match_diamond_arm(
    arm_body: &[IrInsn],
    types: &[IrType],
    analysis: &IrAnalysis,
    head_consts: &[Option<i64>],
) -> Option<DiamondArm> {
    let signed_int = |r: u32| is_int_reg(types, r) && !reg_is_u64(types, r);
    let is_local_dead = |r: u32| {
        !analysis.pinned[r as usize]
            && analysis.defs[r as usize] == 1
            && analysis.uses[r as usize] == 1
    };
    let match_add_sub = |ins: &IrInsn,
                         ii: u16,
                         local_const: Option<(u32, i64)>,
                         explicit_scratch: Option<u32>,
                         final_dst: Option<u32>|
     -> Option<DiamondArm> {
        let lookup_const = |r: u32| -> Option<i64> {
            if let Some((cr, cv)) = local_const {
                if cr == r {
                    return Some(cv);
                }
            }
            head_consts.get(r as usize).copied().flatten()
        };
        match *ins {
            IrInsn::Add { dst, a, b } if signed_int(dst) && signed_int(a) && signed_int(b) => {
                let target_dst = final_dst.unwrap_or(dst);
                if let Some(imm) = lookup_const(b).and_then(|v| i32::try_from(v).ok()) {
                    let scratch = explicit_scratch.or(local_const.filter(|&(cr, _)| cr == b).map(|(cr, _)| cr));
                    return Some(DiamondArm::AddImm {
                        dst: target_dst,
                        src: a,
                        imm,
                        scratch,
                        add_ii: ii,
                    });
                }
                if let Some(imm) = lookup_const(a).and_then(|v| i32::try_from(v).ok()) {
                    let scratch = explicit_scratch.or(local_const.filter(|&(cr, _)| cr == a).map(|(cr, _)| cr));
                    return Some(DiamondArm::AddImm {
                        dst: target_dst,
                        src: b,
                        imm,
                        scratch,
                        add_ii: ii,
                    });
                }
                None
            }
            IrInsn::Sub { dst, a, b } if signed_int(dst) && signed_int(a) && signed_int(b) => {
                let target_dst = final_dst.unwrap_or(dst);
                let imm = lookup_const(b)
                    .and_then(|v| v.checked_neg())
                    .and_then(|v| i32::try_from(v).ok())?;
                let scratch = explicit_scratch.or(local_const.filter(|&(cr, _)| cr == b).map(|(cr, _)| cr));
                Some(DiamondArm::AddImm {
                    dst: target_dst,
                    src: a,
                    imm,
                    scratch,
                    add_ii: ii,
                })
            }
            _ => None,
        }
    };

    match *arm_body {
        [ref ins] => {
            if let Some((dst, val)) = as_int_const(ins) {
                if signed_int(dst) {
                    return Some(DiamondArm::SetImm {
                        dst,
                        imm: val,
                        scratch: None,
                    });
                }
            }
            if let IrInsn::Copy { dst, src } = *ins {
                if signed_int(dst) && signed_int(src) {
                    return Some(DiamondArm::CopyReg { dst, src });
                }
            }
            match_add_sub(ins, 0, None, None, None)
        }
        [ref first, IrInsn::Copy { dst, src }] if signed_int(dst) => {
            if !is_local_dead(src) {
                return None;
            }
            if let Some((c_dst, val)) = as_int_const(first) {
                if c_dst == src {
                    return Some(DiamondArm::SetImm {
                        dst,
                        imm: val,
                        scratch: Some(src),
                    });
                }
            }
            if let Some(op_dst) = first.written_reg() {
                if op_dst == src {
                    return match_add_sub(first, 0, None, Some(src), Some(dst));
                }
            }
            None
        }
        [ref c_ins, ref op_ins] => {
            let (c_reg, c_val) = as_int_const(c_ins)?;
            if !is_local_dead(c_reg) {
                return None;
            }
            match_add_sub(op_ins, 1, Some((c_reg, c_val)), None, None)
        }
        [ref c_ins, ref op_ins, IrInsn::Copy { dst, src }] if signed_int(dst) => {
            let (c_reg, c_val) = as_int_const(c_ins)?;
            if !is_local_dead(c_reg) || !is_local_dead(src) || c_reg == src {
                return None;
            }
            if op_ins.written_reg() == Some(src) {
                return match_add_sub(op_ins, 1, Some((c_reg, c_val)), Some(src), Some(dst));
            }
            None
        }
        _ => None,
    }
}
