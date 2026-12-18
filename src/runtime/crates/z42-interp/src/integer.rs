//! Compact dispatch for integer loop blocks. Only complete blocks are lowered,
//! so every branch retains its original block index for OSR and safepoints.

use crate::fusion::SuperInsn;
use crate::runtime::frame::InterpFrame;
use z42_abi::ir::{IrBlock, IrInsn, IrTerm, IrType};
use z42_abi::scalar::{eval_cmp_i64, int_div, int_rem, pair_u64, uint_div, uint_rem, CmpOp};
use z42_abi::types::{value_tag, AbiValue};

#[derive(Clone, Copy)]
enum Kind {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    UDiv,
    URem,
}

#[derive(Clone, Copy)]
enum Op {
    Const {
        dst: u32,
        value: i64,
    },
    Binary {
        kind: Kind,
        dst: u32,
        a: u32,
        b: u32,
    },
    Compare {
        op: CmpOp,
        unsigned: bool,
        dst: u32,
        a: u32,
        b: u32,
        yes: u32,
        no: u32,
    },
    Jump(u32),
}

impl Op {
    fn lower(insn: &IrInsn, types: &[IrType]) -> Option<Self> {
        let (kind, dst, a, b) = match *insn {
            IrInsn::ConstI32 { dst, val } => {
                return Some(Self::Const {
                    dst,
                    value: val.into(),
                })
            }
            IrInsn::ConstI64 { dst, val } => return Some(Self::Const { dst, value: val }),
            IrInsn::Add { dst, a, b } => (Kind::Add, dst, a, b),
            IrInsn::Sub { dst, a, b } => (Kind::Sub, dst, a, b),
            IrInsn::Mul { dst, a, b } => (Kind::Mul, dst, a, b),
            IrInsn::Div { dst, a, b } => {
                let kind = if pair_u64(types, a, b) {
                    Kind::UDiv
                } else {
                    Kind::Div
                };
                (kind, dst, a, b)
            }
            IrInsn::Rem { dst, a, b } => {
                let kind = if pair_u64(types, a, b) {
                    Kind::URem
                } else {
                    Kind::Rem
                };
                (kind, dst, a, b)
            }
            _ => return None,
        };
        Some(Self::Binary { kind, dst, a, b })
    }
}

pub(crate) struct Program {
    starts: Box<[usize]>,
    code: Box<[Op]>,
}

impl Program {
    pub(crate) fn lower(
        blocks: &[IrBlock],
        insns: &[IrInsn],
        types: &[IrType],
        tails: &[Option<SuperInsn>],
    ) -> Option<Box<Self>> {
        // Avoid a second representation for straight-line functions.
        if !blocks
            .iter()
            .enumerate()
            .any(|(i, b)| matches!(b.terminator, IrTerm::Br { target } if target as usize <= i))
        {
            return None;
        }
        let mut starts = vec![usize::MAX; blocks.len()];
        let mut code = Vec::new();
        let mut has_back_edge = false;
        'blocks: for (i, block) in blocks.iter().enumerate() {
            let start = block.insns_start as usize;
            let body = insns.get(start..start.checked_add(block.insns_len as usize)?)?;
            let (prefix, end) = match (*tails.get(i)?, block.terminator) {
                (
                    Some(SuperInsn::CmpBr {
                        op,
                        unsigned,
                        dst,
                        a,
                        b,
                        t_blk,
                        f_blk,
                        ..
                    }),
                    _,
                ) => (
                    body.split_last()?.1,
                    Op::Compare {
                        op,
                        unsigned,
                        dst,
                        a,
                        b,
                        yes: t_blk as u32,
                        no: f_blk as u32,
                    },
                ),
                (_, IrTerm::Br { target }) if target != u32::MAX => (body, Op::Jump(target)),
                _ => continue,
            };
            let pc = code.len();
            for insn in prefix {
                let Some(op) = Op::lower(insn, types) else {
                    code.truncate(pc);
                    continue 'blocks;
                };
                code.push(op);
            }
            starts[i] = pc;
            has_back_edge |= matches!(end, Op::Jump(t) if t as usize <= i);
            code.push(end);
        }
        has_back_edge.then(|| {
            Box::new(Self {
                starts: starts.into_boxed_slice(),
                code: code.into_boxed_slice(),
            })
        })
    }

    /// On a guard miss, resume at the first unexecuted IR instruction.
    #[inline(always)]
    pub(crate) fn run_block(
        &self,
        block: usize,
        frame: &mut InterpFrame,
        resume: &mut usize,
    ) -> Option<usize> {
        let start = *self.starts.get(block)?;
        let ops = self.code.get(start..)?;
        for (i, &op) in ops.iter().enumerate() {
            let (dst, a, b) = match op {
                Op::Jump(target) => return Some(target as usize),
                Op::Const { dst, value } => {
                    frame.set(dst, AbiValue::from_i64(value));
                    continue;
                }
                Op::Binary { dst, a, b, .. } | Op::Compare { dst, a, b, .. } => (dst, a, b),
            };
            let regs = frame.regs();
            let (Some(x), Some(y)) = (regs.get(a as usize), regs.get(b as usize)) else {
                *resume = i;
                return None;
            };
            if x.tag != value_tag::I64 || y.tag != value_tag::I64 || dst as usize >= regs.len() {
                *resume = i;
                return None;
            }
            let (x, y) = (x.payload as i64, y.payload as i64);
            match op {
                Op::Compare {
                    op,
                    unsigned,
                    yes,
                    no,
                    ..
                } => {
                    let cond = eval_cmp_i64(op, x, y, unsigned);
                    frame.set(dst, AbiValue::from_bool(cond));
                    return Some((if cond { yes } else { no }) as usize);
                }
                Op::Binary { kind, .. } => {
                    let val = match kind {
                        Kind::Add => x.wrapping_add(y),
                        Kind::Sub => x.wrapping_sub(y),
                        Kind::Mul => x.wrapping_mul(y),
                        _ if y == 0 => {
                            *resume = i;
                            return None;
                        }
                        Kind::Div => int_div(x, y),
                        Kind::Rem => int_rem(x, y),
                        Kind::UDiv => uint_div(x, y),
                        Kind::URem => uint_rem(x, y),
                    };
                    frame.set(dst, AbiValue::from_i64(val));
                }
                Op::Jump(_) | Op::Const { .. } => unreachable!(),
            }
        }
        unreachable!("every lowered block ends in a branch")
    }
}

#[cfg(test)]
#[path = "integer_tests.rs"]
mod tests;
