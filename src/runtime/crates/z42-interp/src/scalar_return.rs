//! Direct calls that can finish using only the caller's integer arguments.
//! Never execute a partial callee: a miss enters the original function at entry.

use crate::fusion::{FusionKnobs, SuperInsn};
use z42_rs::engine::ir::{IrBlock, IrFunction, IrInsn, IrTerm, IrType};
use z42_rs::engine::scalar::{eval_cmp_i64, CmpOp, ScalarIntLeaf};
use z42_abi::types::{value_tag, AbiValue};

#[derive(Clone, Copy)]
enum ResultValue {
    Argument,
    Constant(i64),
}

#[derive(Clone, Copy)]
enum Binary {
    Add,
    Sub,
    Mul,
}

pub(crate) struct ScalarReturn(Shape);

enum Shape {
    UnaryConst(ScalarIntLeaf),
    VCallLeaf(ScalarIntLeaf),
    Binary {
        op: Binary,
        i32_result: bool,
        a: u32,
        b: u32,
    },
    Guard {
        op: CmpOp,
        unsigned: bool,
        literal: i64,
        literal_first: bool,
        yes: Option<ResultValue>,
        no: Option<ResultValue>,
    },
}

fn constant(insn: &IrInsn) -> Option<(u32, i64)> {
    match *insn {
        IrInsn::ConstI32 { dst, val } => Some((dst, val.into())),
        IrInsn::ConstI64 { dst, val } => Some((dst, val)),
        _ => None,
    }
}

impl ScalarReturn {
    pub(crate) fn prepare(
        ir: &IrFunction,
        cfg: FusionKnobs,
        tails: &[Option<SuperInsn>],
    ) -> Option<Self> {
        if cfg.no_fusion || !cfg.typing_enabled || ir.exceptions_len != 0 {
            return None;
        }
        if ir.method_flags != 0 {
            return ScalarIntLeaf::from_vcall_ir(ir).map(|leaf| Self(Shape::VCallLeaf(leaf)));
        }
        if let Some(leaf) = ScalarIntLeaf::from_unary_static_ir(ir) {
            return Some(Self(Shape::UnaryConst(leaf)));
        }
        // SAFETY: same immutable Core spans as block-tail preparation.
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let body = |b: &IrBlock| {
            insns
                .get(b.insns_start as usize..)?
                .get(..b.insns_len as usize)
        };
        let entry = blocks.first()?;
        match (ir.param_count, body(entry)?, entry.terminator) {
            (2, [insn], IrTerm::RetVal { reg }) => {
                let (op, dst, a, b) = match *insn {
                    IrInsn::Add { dst, a, b } => (Binary::Add, dst, a, b),
                    IrInsn::Sub { dst, a, b } => (Binary::Sub, dst, a, b),
                    IrInsn::Mul { dst, a, b } => (Binary::Mul, dst, a, b),
                    _ => return None,
                };
                let i32_result = unsafe { ir.reg_types() }.get(dst as usize) == Some(&IrType::I32);
                (dst == reg && a < 2 && b < 2).then_some(Self(Shape::Binary { op, a, b, i32_result }))
            }
            (1, [load, _], IrTerm::BrCond { .. }) => {
                let SuperInsn::CmpBr {
                    op,
                    a,
                    b,
                    dst,
                    t_blk,
                    f_blk,
                    unsigned,
                    ..
                } = (*tails.first()?)?
                else {
                    return None;
                };
                let (temp, literal) = constant(load)?;
                // Neither write may replace the argument returned by an empty arm.
                if temp == 0 || dst == 0 || !((a == 0 && b == temp) || (b == 0 && a == temp)) {
                    return None;
                }
                let arm = |index: usize| {
                    let block = blocks.get(index)?;
                    let IrTerm::RetVal { reg } = block.terminator else {
                        return None;
                    };
                    match body(block)? {
                        [] if reg == 0 => Some(ResultValue::Argument),
                        [insn] => {
                            let (out, value) = constant(insn)?;
                            (out == reg).then_some(ResultValue::Constant(value))
                        }
                        _ => None,
                    }
                };
                let (yes, no) = (arm(t_blk), arm(f_blk));
                (yes.is_some() || no.is_some()).then_some(Self(Shape::Guard {
                    op,
                    unsigned,
                    literal,
                    literal_first: a == temp,
                    yes,
                    no,
                }))
            }
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn evaluate(&self, regs: &[AbiValue], args: &[u32]) -> Option<AbiValue> {
        let read = |r: u32| {
            let v = regs.get(r as usize)?;
            (v.tag == value_tag::I64).then_some(v.payload as i64)
        };
        let result = match (&self.0, args) {
            (Shape::UnaryConst(leaf), [arg]) => leaf.eval(read(*arg)?),
            (Shape::Binary { op, a, b, i32_result }, [left, right]) => {
                // Check both arguments even if one is unused: a ref needs copy-in/out.
                let values = [read(*left)?, read(*right)?];
                let (x, y) = (values[*a as usize], values[*b as usize]);
                let n = match op {
                    Binary::Add => x.wrapping_add(y),
                    Binary::Sub => x.wrapping_sub(y),
                    Binary::Mul => x.wrapping_mul(y),
                };
                z42_rs::engine::scalar::wrap_int(*i32_result, n)
            }
            (
                Shape::Guard {
                    op,
                    unsigned,
                    literal,
                    literal_first,
                    yes,
                    no,
                },
                [arg],
            ) => {
                let x = read(*arg)?;
                let (a, b) = if *literal_first {
                    (*literal, x)
                } else {
                    (x, *literal)
                };
                let selected = if eval_cmp_i64(*op, a, b, *unsigned) {
                    yes
                } else {
                    no
                };
                match (*selected)? {
                    ResultValue::Argument => x,
                    ResultValue::Constant(value) => value,
                }
            }
            _ => return None,
        };
        Some(AbiValue::from_i64(result))
    }

    #[inline(always)]
    pub(crate) fn vcall_leaf(&self) -> Option<ScalarIntLeaf> {
        match self.0 {
            Shape::VCallLeaf(leaf) => Some(leaf),
            _ => None,
        }
    }

    #[inline(always)]
    pub(crate) fn evaluate_vcall_i64(&self, arg: i64) -> Option<i64> {
        match self.0 {
            Shape::VCallLeaf(leaf) if !leaf.is_nullary() => Some(leaf.eval(arg)),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "scalar_return_tests.rs"]
mod tests;
