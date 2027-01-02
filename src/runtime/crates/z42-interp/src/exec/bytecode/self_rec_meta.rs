//! Precomputed eligibility, minimal register-nulling mask, and per-call-site metadata
//! for `self_rec` zero-recursion interpreter execution.

use z42_abi::types::value_tag;
use z42_rs::engine::ir::{IrCallSite, IrFunction, IrInsn, IrStrIntrinsic, IrType, IR_METHOD_FLAG_SRET};

use super::op::{
    BcOp, CallFastSlot, CALL_FAST_HAS_ARRAY_ARG, CALL_FAST_WRAP_I32,
};

pub(super) const MAX_SELF_DEPTH: usize = 64;
pub(super) const MAX_SELF_FRAME_REGS: usize = 32;

pub(super) const SF_HAS_ADD: u8 = 0x80;
pub(super) const SF_RETURNS: u8 = 0x40;
pub(super) const SF_WRAP_I32: u8 = 0x20;
pub(super) const SF_CONV_MASK: u8 = 0x1F;

/// Static per-call-site metadata predecoded once at [`super::Program::prepare_with`] time
/// for `self_rec`-eligible functions, eliminating per-call `IrFunction` / `CallFastSlot` scans.
#[derive(Clone, Copy)]
pub(crate) struct SelfSiteStatic {
    pub(crate) call_dst: u16,
    pub(crate) tail_dst: u16,
    pub(crate) args: [u16; 4],
    /// Exact parameter count (`<= 4` and `== ir.param_count`), or `u8::MAX` if ineligible
    /// for inline unrolled argument copy.
    pub(crate) arg_count: u8,
    /// Prepacked `(to_tag & SF_CONV_MASK) | SF_WRAP_I32 | SF_HAS_ADD`.
    pub(crate) sf_flags_base: u8,
}

impl SelfSiteStatic {
    pub(crate) const INELIGIBLE: Self = Self {
        call_dst: 0,
        tail_dst: 0,
        args: [0; 4],
        arg_count: u8::MAX,
        sf_flags_base: 0,
    };

    #[inline(always)]
    pub(super) const fn has_add(&self) -> bool {
        (self.sf_flags_base & SF_HAS_ADD) != 0
    }
}

#[inline(always)]
fn reg_bit(r: u16) -> u32 {
    if r < 32 { 1u32 << r } else { 0 }
}

#[inline(always)]
fn is_prim_reg_type(types: &[IrType], r: u16) -> bool {
    types.get(usize::from(r)).copied().is_some_and(|t| {
        t.is_integer() || matches!(t, IrType::F32 | IrType::F64 | IrType::Bool | IrType::Char)
    })
}

/// Precompute `(self_rec_ok, self_rec_null_mask, self_rec_sites)` for `code`.
pub(super) fn compute_self_rec_meta(
    ir: &IrFunction,
    code: &[BcOp],
    call_fasts: &[CallFastSlot],
) -> (bool, u32, Box<[SelfSiteStatic]>) {
    if ir.exceptions_len != 0
        || (ir.method_flags & IR_METHOD_FLAG_SRET) != 0
        || ir.max_reg == 0
        || (ir.max_reg as usize) > MAX_SELF_FRAME_REGS
        || ir.param_count > ir.max_reg
        || code.is_empty()
    {
        return (false, 0, Box::default());
    }
    if call_fasts.iter().any(CallFastSlot::has_array_arg) {
        return (false, 0, Box::default());
    }
    let call_sites = unsafe { ir.call_sites() };
    for cs in call_sites {
        if cs.str_intrinsic != IrStrIntrinsic::None
            || cs.has_forwarded_mta != 0
            || cs.mta.len != 0
            || !cs.direct_reader.entry.is_null()
        {
            return (false, 0, Box::default());
        }
    }

    let blocks = unsafe { ir.blocks() };
    let insns = unsafe { ir.insns() };
    let mut has_call = false;
    let mut seen_site = vec![false; call_sites.len()];
    let mut sites = vec![SelfSiteStatic::INELIGIBLE; call_sites.len()];

    for op in code {
        match *op {
            BcOp::Call { dst, site, block, ii } | BcOp::CallRet { dst, site, block, ii } => {
                has_call = true;
                let s = usize::from(site);
                if s >= call_sites.len() {
                    return (false, 0, Box::default());
                }
                let cf_opt = call_fasts.get(s);
                let has_add = cf_opt.is_some_and(CallFastSlot::has_add);
                let to_tag = cf_opt.map_or(0, CallFastSlot::convert_to_tag);
                let wrap_bit = cf_opt.map_or(0, |cf| cf.tail_flags & CALL_FAST_WRAP_I32);
                let tail_dst = cf_opt.map_or(dst, |cf| {
                    if (cf.tail_flags & !CALL_FAST_HAS_ARRAY_ARG) != 0 {
                        cf.tail_dst
                    } else {
                        dst
                    }
                });
                let call_dst = if has_add {
                    let Some(blk) = blocks.get(usize::from(block)) else {
                        return (false, 0, Box::default());
                    };
                    let idx = (blk.insns_start as usize).saturating_add(usize::from(ii));
                    let Some(IrInsn::Call { dst: od, .. }) = insns.get(idx) else {
                        return (false, 0, Box::default());
                    };
                    if *od >= ir.max_reg {
                        return (false, 0, Box::default());
                    }
                    *od as u16
                } else {
                    dst
                };
                let sf_flags_base =
                    (to_tag & SF_CONV_MASK) | wrap_bit | if has_add { SF_HAS_ADD } else { 0 };

                if seen_site[s] {
                    let prev = sites[s];
                    if prev.call_dst != call_dst
                        || prev.tail_dst != tail_dst
                        || prev.sf_flags_base != sf_flags_base
                    {
                        sites[s] = SelfSiteStatic::INELIGIBLE;
                    }
                } else {
                    seen_site[s] = true;
                    let args_slice = unsafe { call_sites[s].args.as_slice() };
                    let mut args = [0u16; 4];
                    let arg_count = if args_slice.len() <= 4
                        && args_slice.len() == ir.param_count as usize
                        && args_slice.iter().all(|&r| r < ir.max_reg)
                    {
                        for (i, &r) in args_slice.iter().enumerate() {
                            args[i] = r as u16;
                        }
                        args_slice.len() as u8
                    } else {
                        u8::MAX
                    };
                    sites[s] = SelfSiteStatic {
                        call_dst,
                        tail_dst,
                        args,
                        arg_count,
                        sf_flags_base,
                    };
                }
            }
            BcOp::RetVoid
            | BcOp::RetVal { .. }
            | BcOp::Jump { .. }
            | BcOp::Backedge { .. }
            | BcOp::Branch { .. }
            | BcOp::CmpJumpI64 { .. }
            | BcOp::CmpImmJumpI64 { .. }
            | BcOp::CmpSetJumpI64 { .. }
            | BcOp::ConstI64 { .. }
            | BcOp::ConstF64 { .. }
            | BcOp::ConstTag { .. }
            | BcOp::Copy { .. }
            | BcOp::AddI64 { .. }
            | BcOp::SubI64 { .. }
            | BcOp::MulI64 { .. }
            | BcOp::AddImm { .. }
            | BcOp::SubImm { .. }
            | BcOp::DivPow2I64 { .. }
            | BcOp::BitAndImm { .. }
            | BcOp::BinI64 { .. }
            | BcOp::Unary { .. }
            | BcOp::ConvertPrim { .. }
            | BcOp::ArrayGetI32 { .. }
            | BcOp::ArrayGetI64 { .. }
            | BcOp::ArrayGetF64 { .. }
            | BcOp::ArrayGetRef { .. }
            | BcOp::ArrayGetGeneric { .. }
            | BcOp::ArrayLen { .. }
            | BcOp::FieldGet { .. } => {}
            _ => return (false, 0, Box::default()),
        }
    }
    if !has_call {
        return (false, 0, Box::default());
    }

    let null_mask = compute_null_mask(ir, code, call_sites, call_fasts, &sites);
    (true, null_mask, sites.into_boxed_slice())
}

fn compute_null_mask(
    ir: &IrFunction,
    code: &[BcOp],
    call_sites: &[IrCallSite],
    call_fasts: &[CallFastSlot],
    sites: &[SelfSiteStatic],
) -> u32 {
    let reg_types = unsafe { ir.reg_types() };
    let param_mask: u32 = if ir.param_count >= 32 {
        u32::MAX
    } else {
        (1u32 << ir.param_count) - 1
    };
    let all_mask: u32 = if ir.max_reg >= 32 {
        u32::MAX
    } else {
        (1u32 << ir.max_reg) - 1
    };

    let mut def_in = vec![u32::MAX; code.len()];
    def_in[0] = param_mask;

    let mut changed = true;
    while changed {
        changed = false;
        for (pc, op) in code.iter().enumerate() {
            let cur = def_in[pc];
            if cur == u32::MAX && pc != 0 {
                continue;
            }
            let (_, writes, _, succs) =
                op_rw_succs(op, pc, reg_types, call_sites, call_fasts, sites);
            let after = cur | writes;
            for succ in succs.into_iter().flatten() {
                if let Some(slot) = def_in.get_mut(succ) {
                    let merged = *slot & after;
                    if merged != *slot {
                        *slot = merged;
                        changed = true;
                    }
                }
            }
        }
    }

    let mut read_before_def: u32 = 0;
    let mut maybe_ref: u32 = 0;
    for p in 0..(ir.param_count.min(32) as u16) {
        if !is_prim_reg_type(reg_types, p) {
            maybe_ref |= reg_bit(p);
        }
    }
    let mut copies: Vec<(u16, u16)> = Vec::new();

    for (pc, op) in code.iter().enumerate() {
        let cur = def_in[pc];
        if cur == u32::MAX && pc != 0 {
            continue;
        }
        let (reads, _, mr_writes, _) =
            op_rw_succs(op, pc, reg_types, call_sites, call_fasts, sites);
        read_before_def |= reads & !cur;
        maybe_ref |= mr_writes;
        if let BcOp::Copy { dst, src } = *op {
            copies.push((dst, src));
        }
    }

    if !copies.is_empty() {
        let mut prop = true;
        while prop {
            prop = false;
            for &(dst, src) in &copies {
                if (maybe_ref & reg_bit(src)) != 0 && (maybe_ref & reg_bit(dst)) == 0 {
                    maybe_ref |= reg_bit(dst);
                    prop = true;
                }
            }
        }
    }

    (read_before_def | maybe_ref) & all_mask & !param_mask
}

fn op_rw_succs(
    op: &BcOp,
    pc: usize,
    reg_types: &[IrType],
    call_sites: &[IrCallSite],
    call_fasts: &[CallFastSlot],
    sites: &[SelfSiteStatic],
) -> (u32, u32, u32, [Option<usize>; 2]) {
    let prim_mr = |dst: u16| if is_prim_reg_type(reg_types, dst) { 0 } else { reg_bit(dst) };
    let next = [Some(pc + 1), None];
    match *op {
        BcOp::RetVoid => (0, 0, 0, [None, None]),
        BcOp::RetVal { reg } => (reg_bit(reg), 0, 0, [None, None]),
        BcOp::Jump { target_pc } | BcOp::Backedge { target_pc } => {
            (0, 0, 0, [Some(target_pc as usize), None])
        }
        BcOp::Branch { cond, yes_pc, no_pc, .. } => {
            (reg_bit(cond), 0, 0, [Some(yes_pc as usize), Some(no_pc as usize)])
        }
        BcOp::CmpJumpI64 { a, b, yes_pc, no_pc, .. } => {
            (reg_bit(a) | reg_bit(b), 0, 0, [Some(yes_pc as usize), Some(no_pc as usize)])
        }
        BcOp::CmpImmJumpI64 { src, yes_pc, no_pc, .. } => {
            (reg_bit(src), 0, 0, [Some(yes_pc as usize), Some(no_pc as usize)])
        }
        BcOp::CmpSetJumpI64 { dst, a, b, yes_pc, no_pc, .. } => (
            reg_bit(a) | reg_bit(b),
            reg_bit(dst),
            0,
            [Some(usize::from(yes_pc)), Some(usize::from(no_pc))],
        ),
        BcOp::ConstI64 { dst, .. } | BcOp::ConstF64 { dst, .. } => {
            (0, reg_bit(dst), 0, next)
        }
        BcOp::ConstTag { tag, dst, .. } => {
            let mr = if matches!(
                tag,
                value_tag::NULL | value_tag::BOOL | value_tag::I64 | value_tag::F64 | value_tag::CHAR
            ) {
                0
            } else {
                reg_bit(dst)
            };
            (0, reg_bit(dst), mr, next)
        }
        BcOp::Copy { dst, src } => (reg_bit(src), reg_bit(dst), 0, next),
        BcOp::AddI64 { dst, a, b, .. }
        | BcOp::SubI64 { dst, a, b, .. }
        | BcOp::MulI64 { dst, a, b, .. }
        | BcOp::BinI64 { dst, a, b, .. } => {
            (reg_bit(a) | reg_bit(b), reg_bit(dst), prim_mr(dst), next)
        }
        BcOp::AddImm { dst, src, .. }
        | BcOp::SubImm { dst, src, .. }
        | BcOp::DivPow2I64 { dst, src, .. }
        | BcOp::BitAndImm { dst, src, .. }
        | BcOp::Unary { dst, src, .. }
        | BcOp::ConvertPrim { dst, src, .. } => {
            (reg_bit(src), reg_bit(dst), prim_mr(dst), next)
        }
        BcOp::ArrayGetI32 { dst, arr, idx }
        | BcOp::ArrayGetI64 { dst, arr, idx }
        | BcOp::ArrayGetF64 { dst, arr, idx } => {
            (reg_bit(arr) | reg_bit(idx), reg_bit(dst), prim_mr(dst), next)
        }
        BcOp::ArrayGetRef { dst, arr, idx } | BcOp::ArrayGetGeneric { dst, arr, idx } => {
            (reg_bit(arr) | reg_bit(idx), reg_bit(dst), reg_bit(dst), next)
        }
        BcOp::ArrayLen { dst, arr } => (reg_bit(arr), reg_bit(dst), 0, next),
        BcOp::FieldGet { dst, obj, .. } => (reg_bit(obj), reg_bit(dst), reg_bit(dst), next),
        BcOp::Call { dst, site, .. } | BcOp::CallRet { dst, site, .. } => {
            let returns = matches!(*op, BcOp::CallRet { .. });
            let s = usize::from(site);
            let mut reads = 0u32;
            if let Some(cs) = call_sites.get(s) {
                for &r in unsafe { cs.args.as_slice() } {
                    if r < 32 {
                        reads |= 1u32 << r;
                    }
                }
            }
            let cf_opt = call_fasts.get(s);
            if cf_opt.is_some_and(CallFastSlot::has_add) {
                reads |= reg_bit(dst);
            }
            let final_dst = cf_opt.map_or(dst, |cf| {
                if (cf.tail_flags & !CALL_FAST_HAS_ARRAY_ARG) != 0 {
                    cf.tail_dst
                } else {
                    dst
                }
            });
            let orig_dst = sites.get(s).map_or(dst, |m| m.call_dst);
            let mr = reg_bit(dst) | reg_bit(final_dst) | reg_bit(orig_dst);
            let succs = if returns { [None, None] } else { next };
            (reads, reg_bit(final_dst), mr, succs)
        }
        _ => (u32::MAX, 0, u32::MAX, [None, None]),
    }
}
