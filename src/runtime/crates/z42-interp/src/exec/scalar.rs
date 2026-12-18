//! Predecode the scalar prefix of each basic block. The original IR
//! remains authoritative for exceptions, debugger stops and dynamic operands.
use super::InterpFrame;
use crate::fusion::SuperInsn;
use z42_abi::ir::{IrBlock, IrInsn, IrTerm, IrType};
use z42_abi::scalar::{
    eval_cmp_i64, int_div, int_rem, pair_u64, reg_is_u64, shift_left, shift_right, uint_div, uint_rem, CmpOp,
};
use z42_abi::types::{value_tag, AbiValue};

// Narrow only indices, never integer payloads. An oversized input uses
// generic IR at that instruction, or for the function if a fused branch
// cannot be encoded. Jump targets use the IR sentinel for fallthrough.
#[derive(Clone, Copy)]
enum Op {
    Jump(u32),
    Branch {
        cond: u32,
        yes: u32,
        no: u32,
    },
    CompareBranch {
        dst: u16,
        a: u16,
        b: u16,
        op: CmpOp,
        unsigned: bool,
        yes: u16,
        no: u16,
    },
    Generic,
    Copy {
        dst: u32,
        src: u32,
    },
    Const {
        dst: u32,
        val: i64,
    },
    Binary {
        dst: u32,
        a: u16,
        b: u16,
        kind: Binary,
        jump: u32,
    },
}

const _: () = assert!(core::mem::size_of::<Op>() <= 16);

// All integers share I64 payloads. Only operations whose result depends on
// signedness need distinct implementations. Never narrow from an IR hint.
#[derive(Clone, Copy)]
enum Binary {
    Add,
    Sub,
    Mul,
    Div,
    DivU,
    Rem,
    RemU,
    And,
    Or,
    Xor,
    Shl,
    Shr,
    ShrU,
    Compare(CmpOp, bool),
}

impl Op {
    fn lower(insn: &IrInsn, types: &[IrType]) -> Self {
        use IrInsn::*;
        let (dst, a, b, kind) = match *insn {
            ConstI32 { dst, val } => return Self::Const { dst, val: val.into() },
            ConstI64 { dst, val } => return Self::Const { dst, val },
            Copy { dst, src } => return Self::Copy { dst, src },
            Add { dst, a, b } => (dst, a, b, Binary::Add),
            Sub { dst, a, b } => (dst, a, b, Binary::Sub),
            Mul { dst, a, b } => (dst, a, b, Binary::Mul),
            Div { dst, a, b } => (
                dst,
                a,
                b,
                if pair_u64(types, a, b) {
                    Binary::DivU
                } else {
                    Binary::Div
                },
            ),
            Rem { dst, a, b } => (
                dst,
                a,
                b,
                if pair_u64(types, a, b) {
                    Binary::RemU
                } else {
                    Binary::Rem
                },
            ),
            BitAnd { dst, a, b } => (dst, a, b, Binary::And),
            BitOr { dst, a, b } => (dst, a, b, Binary::Or),
            BitXor { dst, a, b } => (dst, a, b, Binary::Xor),
            Shl { dst, a, b } => (dst, a, b, Binary::Shl),
            Shr { dst, a, b } => (
                dst,
                a,
                b,
                if reg_is_u64(types, a) {
                    Binary::ShrU
                } else {
                    Binary::Shr
                },
            ),
            _ => {
                let Some((op, dst, a, b)) = crate::fusion::as_cmp(insn) else {
                    return Self::Generic;
                };
                (dst, a, b, Binary::Compare(op, pair_u64(types, a, b)))
            }
        };
        let (Ok(a), Ok(b)) = (u16::try_from(a), u16::try_from(b)) else {
            return Self::Generic;
        };
        Self::Binary {
            dst,
            a,
            b,
            kind,
            jump: u32::MAX,
        }
    }
}

pub(crate) struct Program {
    starts: Box<[u32]>,
    code: Box<[Op]>,
}

impl Program {
    pub(crate) fn prepare(
        blocks: &[IrBlock],
        insns: &[IrInsn],
        types: &[IrType],
        tails: &[Option<SuperInsn>],
    ) -> Option<Box<Self>> {
        let mut starts = Vec::with_capacity(blocks.len());
        let mut code = Vec::new();
        let mut remaining = insns.len();
        'blocks: for (b, tail) in blocks.iter().zip(tails) {
            starts.push(u32::try_from(code.len()).ok()?);
            let start = b.insns_start as usize;
            let len = b.insns_len as usize;
            remaining = remaining.checked_sub(len)?;
            let body = insns.get(start..start.checked_add(len)?)?;
            // Each prefix ends in a transfer or Generic. The ordinary interpreter
            // owns the remainder, including any fused tail after a dynamic op.
            let prefix = if matches!(tail, Some(SuperInsn::CmpBr { .. })) {
                body.split_last()?.1
            } else {
                body
            };
            for insn in prefix {
                let op = Op::lower(insn, types);
                code.push(op);
                if matches!(op, Op::Generic) {
                    continue 'blocks;
                }
            }
            if let Some(SuperInsn::CmpBr {
                dst,
                a,
                b,
                op,
                unsigned,
                t_blk,
                f_blk,
                ..
            }) = *tail
            {
                code.push(Op::CompareBranch {
                    dst: dst.try_into().ok()?,
                    a: a.try_into().ok()?,
                    b: b.try_into().ok()?,
                    op,
                    unsigned,
                    yes: t_blk.try_into().ok()?,
                    no: f_blk.try_into().ok()?,
                });
                continue;
            }
            // A binary op with an unconditional successor can return that
            // successor directly. Never attach a jump to the preceding block.
            if let IrTerm::Br { target } = b.terminator {
                if target != u32::MAX && !body.is_empty() {
                    if let Some(Op::Binary { jump, .. }) = code.last_mut() {
                        *jump = target;
                        continue;
                    }
                }
            }
            code.push(match b.terminator {
                IrTerm::Br { target } if target != u32::MAX => Op::Jump(target),
                IrTerm::BrCond {
                    cond,
                    true_target,
                    false_target,
                } if true_target != u32::MAX && false_target != u32::MAX => Op::Branch {
                    cond,
                    yes: true_target,
                    no: false_target,
                },
                _ => Op::Generic,
            });
        }
        if starts.len() == code.len() && code.iter().all(|op| matches!(op, Op::Generic)) {
            return None;
        }
        Some(Box::new(Self {
            starts: starts.into_boxed_slice(),
            code: code.into_boxed_slice(),
        }))
    }

    /// Return a branch destination or leave ii at the first unexecuted IR.
    /// In particular, division by zero must throw through the normal handler
    /// without replaying earlier writes to aliased registers.
    #[inline(always)]
    pub(super) fn advance(&self, block: usize, frame: &mut InterpFrame, ii: &mut usize) -> Option<usize> {
        let start = *self.starts.get(block)? as usize;
        for (offset, op) in self.code[start..].iter().enumerate() {
            let regs = frame.regs();
            let (dst, value) = match *op {
                Op::Jump(target) => return Some(target as usize),
                Op::Branch { cond, yes, no } => {
                    let Some(c) = regs.get(cond as usize).and_then(|v| v.as_bool()) else {
                        *ii = offset;
                        return None;
                    };
                    return Some((if c { yes } else { no }) as usize);
                }
                Op::CompareBranch {
                    dst,
                    a,
                    b,
                    op,
                    unsigned,
                    yes,
                    no,
                } => {
                    let (Some(x), Some(y)) = (regs.get(a as usize), regs.get(b as usize)) else {
                        *ii = offset;
                        return None;
                    };
                    if x.tag != value_tag::I64 || y.tag != value_tag::I64 {
                        *ii = offset;
                        return None;
                    }
                    let c = eval_cmp_i64(op, x.payload as i64, y.payload as i64, unsigned);
                    frame.set(u32::from(dst), AbiValue::from_bool(c));
                    return Some((if c { yes } else { no }) as usize);
                }
                Op::Generic => {
                    *ii = offset;
                    return None;
                }
                Op::Copy { dst, src } => {
                    let Some(&v) = regs.get(src as usize) else {
                        *ii = offset;
                        return None;
                    };
                    (dst, v)
                }
                Op::Const { dst, val } => (dst, AbiValue::from_i64(val)),
                Op::Binary { dst, a, b, kind, jump } => {
                    let (Some(x), Some(y)) = (regs.get(a as usize), regs.get(b as usize)) else {
                        *ii = offset;
                        return None;
                    };
                    if x.tag != value_tag::I64 || y.tag != value_tag::I64 {
                        *ii = offset;
                        return None;
                    }
                    let (x, y) = (x.payload as i64, y.payload as i64);
                    let z = match kind {
                        Binary::Add => x.wrapping_add(y),
                        Binary::Sub => x.wrapping_sub(y),
                        Binary::Mul => x.wrapping_mul(y),
                        Binary::And => x & y,
                        Binary::Or => x | y,
                        Binary::Xor => x ^ y,
                        Binary::Shl => shift_left(x, y),
                        Binary::Shr => shift_right(x, y, false),
                        Binary::ShrU => shift_right(x, y, true),
                        Binary::Compare(op, u) => {
                            frame.set(dst, AbiValue::from_bool(eval_cmp_i64(op, x, y, u)));
                            if jump != u32::MAX {
                                return Some(jump as usize);
                            }
                            continue;
                        }
                        _ if y == 0 => {
                            *ii = offset;
                            return None;
                        }
                        Binary::Div => int_div(x, y),
                        Binary::DivU => uint_div(x, y),
                        Binary::Rem => int_rem(x, y),
                        Binary::RemU => uint_rem(x, y),
                    };
                    frame.set(dst, AbiValue::from_i64(z));
                    if jump != u32::MAX {
                        return Some(jump as usize);
                    }
                    continue;
                }
            };
            frame.set(dst, value);
        }
        unreachable!()
    }
}

#[cfg(test)]
#[path = "scalar_tests.rs"]
mod tests;
