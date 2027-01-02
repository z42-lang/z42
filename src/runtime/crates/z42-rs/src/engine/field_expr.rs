//! Verified single-block pure field/arg-expression virtual method body specialization
//! (`VCallFieldExpr`) shared across `z42-interp` and `z42-jit`.

use crate::engine::ir::{IrFunction, IrInsn, IrTerm, IrType};
use z42_abi::types::AbiValue;

/// Sentinel stored in empty `JitVCallFieldExprSlot::meta` (`tid = u32::MAX`, `op = 0`).
pub const FIELD_EXPR_PIC_EMPTY: u64 = u32::MAX as u64;
/// Transient claiming sentinel (`tid = u32::MAX`, bit 32 = 1); never matches any valid `TypeId`.
pub const FIELD_EXPR_PIC_CLAIMING: u64 = (u32::MAX as u64) | (1u64 << 32);
/// Number of inline field-expression PIC slots per eligible `VCall` site (2 × 16 B = 32 B).
pub const FIELD_EXPR_PIC_SLOTS: usize = 2;

/// Packed integer field-width codes stored in bits `36..40` of `JitVCallFieldExprSlot::meta`.
pub const FIELD_EXPR_KIND_I32: u64 = 0;
pub const FIELD_EXPR_KIND_U32: u64 = 1;
pub const FIELD_EXPR_KIND_I64: u64 = 2;

/// Bit shift constants in `JitVCallFieldExprSlot::meta`.
pub const FIELD_EXPR_OP_SHIFT: u32 = 32;
pub const FIELD_EXPR_KIND0_SHIFT: u32 = 36;
pub const FIELD_EXPR_KIND1_SHIFT: u32 = 38;
pub const FIELD_EXPR_I32_RESULT_BIT: u64 = 1u64 << 40;
/// When set in `meta`, the slot encodes `arg0 <op> this.f0` (or `this.f0 - arg0`);
/// when clear, it encodes `this.f0 <op> this.f1`.
pub const FIELD_EXPR_UNARY_BIT: u64 = 1u64 << 41;
/// When set in `meta`, the slot encodes `arg0 <f64_op> f64_const` (`offsets` = `f64::to_bits`).
pub const FIELD_EXPR_F64_BIT: u64 = 1u64 << 42;
/// When set in `meta`, the slot encodes `arg0.f0 <op> i16_const`
/// (`offsets` = `arg_tid:32 | off0:16 | imm16:16`).
pub const FIELD_EXPR_ARG_FIELD_BIT: u64 = 1u64 << 43;
/// When set in `meta`, the slot encodes `arg0.Length <op> i64_const` (`offsets` = `imm:64`).
pub const FIELD_EXPR_STR_LEN_BIT: u64 = 1u64 << 44;

/// Pure binary operation for inline field/arg-expression `VCall` specialization.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldExprOp {
    Add = 1,
    Sub = 2,
    /// Reversed subtraction: `this.f0 - arg0` / `const - arg0` / `const - x`.
    ReverseSub = 3,
    Mul = 4,
    BitAnd = 5,
    BitOr = 6,
    BitXor = 7,
}

/// Verified single-block pure field/arg-expression virtual method body:
/// - `NullaryFieldBinOp`: `return this.f0 <op> this.f1;` (e.g. `Stack<T>.Count()`)
/// - `UnaryFieldBinOp`: `return arg0 <op> this.f0;` or `this.f0 - arg0` (e.g. `Counter.Advance(n)`)
/// - `UnaryF64Leaf`: `return arg0 <f64_op> f64_const;` (e.g. `Transform.Adjust(x)`)
/// - `UnaryArgFieldConstOp`: `return arg0.f0 <op> i16_const;` (e.g. `Transform.Read(item)`)
/// - `UnaryStrLenConstOp`: `return arg0.Length <op> i64_const;` (e.g. `Transform.Size(s)`)
///
/// Contains no arbitrary calls, no allocations, no exceptions, and no writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VCallFieldExpr {
    NullaryFieldBinOp {
        op: FieldExprOp,
        ic0: *const core::ffi::c_void,
        ic1: *const core::ffi::c_void,
        i32_result: bool,
    },
    UnaryFieldBinOp {
        op: FieldExprOp,
        ic0: *const core::ffi::c_void,
        i32_result: bool,
    },
    UnaryF64Leaf {
        op: FieldExprOp,
        imm_bits: u64,
    },
    UnaryArgFieldConstOp {
        op: FieldExprOp,
        ic0: *const core::ffi::c_void,
        imm: i16,
        i32_result: bool,
    },
    UnaryStrLenConstOp {
        op: FieldExprOp,
        imm: i64,
        i32_result: bool,
    },
}

// SAFETY: `ic0`/`ic1` point to Core's immutable `FieldIc` entries pinned for the module lifetime.
unsafe impl Send for VCallFieldExpr {}
unsafe impl Sync for VCallFieldExpr {}

impl VCallFieldExpr {
    /// Extract a pure field/arg-expression body from an instance method marked
    /// `IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE`.
    pub fn from_vcall_ir(ir: &IrFunction) -> Option<Self> {
        use crate::engine::ir::{IrStrIntrinsic, IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE};
        if (ir.method_flags & IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE) == 0 || ir.exceptions_len != 0 {
            return None;
        }
        // SAFETY: `IrFunction` spans are immutable Core-owned slices valid for the module lifetime.
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let reg_types = unsafe { ir.reg_types() };
        let vcall_sites = unsafe { ir.vcall_sites() };
        let [block] = blocks else { return None };
        let IrTerm::RetVal { reg: ret } = block.terminator else {
            return None;
        };
        let body = insns
            .get(block.insns_start as usize..)?
            .get(..block.insns_len as usize)?;

        let decode_binop = |insn: &IrInsn| -> Option<(u32, u32, u32, FieldExprOp)> {
            match *insn {
                IrInsn::Add { dst, a, b } => Some((dst, a, b, FieldExprOp::Add)),
                IrInsn::Sub { dst, a, b } => Some((dst, a, b, FieldExprOp::Sub)),
                IrInsn::Mul { dst, a, b } => Some((dst, a, b, FieldExprOp::Mul)),
                IrInsn::BitAnd { dst, a, b } => Some((dst, a, b, FieldExprOp::BitAnd)),
                IrInsn::BitOr { dst, a, b } => Some((dst, a, b, FieldExprOp::BitOr)),
                IrInsn::BitXor { dst, a, b } => Some((dst, a, b, FieldExprOp::BitXor)),
                _ => None,
            }
        };

        let int_or_unknown = |r: u32| -> bool {
            reg_types
                .get(r as usize)
                .is_some_and(|t| t.is_integer() || *t == IrType::Unknown)
        };

        let order_op = |op: FieldExprOp, a: u32, b: u32, lhs: u32, rhs: u32| -> Option<FieldExprOp> {
            if a == lhs && b == rhs {
                Some(op)
            } else if a == rhs && b == lhs {
                if op == FieldExprOp::Sub {
                    Some(FieldExprOp::ReverseSub)
                } else {
                    Some(op)
                }
            } else {
                None
            }
        };

        match (ir.param_count, body) {
            (1, [f0, f1, bin]) => {
                let (
                    IrInsn::FieldGet { dst: r0, obj: 0, ic_ptr: ic0, .. },
                    IrInsn::FieldGet { dst: r1, obj: 0, ic_ptr: ic1, .. },
                ) = (f0, f1)
                else {
                    return None;
                };
                if ic0.is_null() || ic1.is_null() {
                    return None;
                }
                let (dst, a, b, op) = decode_binop(bin)?;
                if dst != ret
                    || !int_or_unknown(*r0)
                    || !int_or_unknown(*r1)
                    || !reg_types.get(dst as usize)?.is_integer()
                {
                    return None;
                }
                let (ic0, ic1) = if a == *r0 && b == *r1 {
                    (*ic0, *ic1)
                } else if a == *r1 && b == *r0 {
                    (*ic1, *ic0)
                } else {
                    return None;
                };
                Some(Self::NullaryFieldBinOp {
                    op,
                    ic0,
                    ic1,
                    i32_result: reg_types[dst as usize] == IrType::I32,
                })
            }
            (2, [first, bin]) => {
                if let IrInsn::ConstF64 { dst: c, val } = *first {
                    let (dst, a, b, op) = decode_binop(bin)?;
                    if dst != ret
                        || !matches!(op, FieldExprOp::Add | FieldExprOp::Sub | FieldExprOp::Mul)
                        || reg_types.get(1).copied() != Some(IrType::F64)
                        || reg_types.get(dst as usize).copied() != Some(IrType::F64)
                    {
                        return None;
                    }
                    let ordered = order_op(op, a, b, 1, c)?;
                    return Some(Self::UnaryF64Leaf {
                        op: ordered,
                        imm_bits: val.to_bits(),
                    });
                }
                let IrInsn::FieldGet { dst: r0, obj: 0, ic_ptr: ic0, .. } = first else {
                    return None;
                };
                if ic0.is_null() {
                    return None;
                }
                let (dst, a, b, op) = decode_binop(bin)?;
                if dst != ret
                    || !reg_types.get(1)?.is_integer()
                    || !int_or_unknown(*r0)
                    || !reg_types.get(dst as usize)?.is_integer()
                {
                    return None;
                }
                let ordered = order_op(op, a, b, 1, *r0)?;
                Some(Self::UnaryFieldBinOp {
                    op: ordered,
                    ic0: *ic0,
                    i32_result: reg_types[dst as usize] == IrType::I32,
                })
            }
            (2, [first, second, bin]) => {
                let (c, imm) = match *second {
                    IrInsn::ConstI32 { dst, val } => (dst, i64::from(val)),
                    IrInsn::ConstI64 { dst, val } => (dst, val),
                    _ => return None,
                };
                let (dst, a, b, op) = decode_binop(bin)?;
                if dst != ret || !reg_types.get(dst as usize)?.is_integer() {
                    return None;
                }
                let i32_result = reg_types[dst as usize] == IrType::I32;
                let arg_ty = reg_types.get(1).copied()?;
                match *first {
                    IrInsn::FieldGet { dst: r0, obj: 1, ic_ptr: ic0, .. }
                        if !ic0.is_null()
                            && matches!(arg_ty, IrType::Ref | IrType::Unknown)
                            && int_or_unknown(r0) =>
                    {
                        let imm16 = i16::try_from(imm).ok()?;
                        let ordered = order_op(op, a, b, r0, c)?;
                        Some(Self::UnaryArgFieldConstOp {
                            op: ordered,
                            ic0,
                            imm: imm16,
                            i32_result,
                        })
                    }
                    IrInsn::VCall { dst: r0, obj: 1, site }
                        if matches!(arg_ty, IrType::Str | IrType::Unknown)
                            && int_or_unknown(r0) =>
                    {
                        let vs = vcall_sites.get(site as usize)?;
                        if vs.str_intrinsic != IrStrIntrinsic::Length
                            || vs.args.len != 0
                            || vs.mta.len != 0
                        {
                            return None;
                        }
                        let ordered = order_op(op, a, b, r0, c)?;
                        Some(Self::UnaryStrLenConstOp {
                            op: ordered,
                            imm,
                            i32_result,
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Map a `VmLayout` field tag byte into a 2-bit `FIELD_EXPR_KIND_*` code.
    #[inline]
    pub const fn encode_field_kind(
        layout: &crate::engine::layout::VmLayout,
        tag: u8,
    ) -> Option<u64> {
        if tag == layout.field_tag_i32 {
            Some(FIELD_EXPR_KIND_I32)
        } else if tag == layout.field_tag_u32 {
            Some(FIELD_EXPR_KIND_U32)
        } else if tag == layout.field_tag_i64 || tag == layout.field_tag_u64 {
            Some(FIELD_EXPR_KIND_I64)
        } else {
            None
        }
    }

    /// Pack `(meta, offsets)` for a concrete `type_id` once field IC entries are warm.
    ///
    /// # Safety
    /// `ic0`/`ic1` must point to live Core `FieldIc` entries for the callee.
    #[cfg(any(
        target_pointer_width = "64",
        all(target_pointer_width = "32", target_endian = "little")
    ))]
    pub unsafe fn resolve_slot(
        self,
        layout: &crate::engine::layout::VmLayout,
        tid: u32,
        arg0: Option<AbiValue>,
    ) -> Option<(u64, u64)> {
        if tid == u32::MAX {
            return None;
        }
        match self {
            Self::NullaryFieldBinOp { op, ic0, ic1, i32_result } => {
                let (t0, off0) = unsafe { crate::engine::append::match_field_ic_tid(layout, tid, ic0)? };
                let (t1, off1) = unsafe { crate::engine::append::match_field_ic_tid(layout, tid, ic1)? };
                let k0 = Self::encode_field_kind(layout, t0)?;
                let k1 = Self::encode_field_kind(layout, t1)?;
                let off0 = u16::try_from(off0).ok()?;
                let off1 = u16::try_from(off1).ok()?;
                let meta = (tid as u64)
                    | ((op as u64) << FIELD_EXPR_OP_SHIFT)
                    | (k0 << FIELD_EXPR_KIND0_SHIFT)
                    | (k1 << FIELD_EXPR_KIND1_SHIFT)
                    | if i32_result { FIELD_EXPR_I32_RESULT_BIT } else { 0 };
                let offsets = (off0 as u64) | ((off1 as u64) << 16);
                Some((meta, offsets))
            }
            Self::UnaryFieldBinOp { op, ic0, i32_result } => {
                let (t0, off0) = unsafe { crate::engine::append::match_field_ic_tid(layout, tid, ic0)? };
                let k0 = Self::encode_field_kind(layout, t0)?;
                let off0 = u16::try_from(off0).ok()?;
                let meta = (tid as u64)
                    | ((op as u64) << FIELD_EXPR_OP_SHIFT)
                    | (k0 << FIELD_EXPR_KIND0_SHIFT)
                    | if i32_result { FIELD_EXPR_I32_RESULT_BIT } else { 0 }
                    | FIELD_EXPR_UNARY_BIT;
                let offsets = off0 as u64;
                Some((meta, offsets))
            }
            Self::UnaryF64Leaf { op, imm_bits } => {
                let meta = (tid as u64)
                    | ((op as u64) << FIELD_EXPR_OP_SHIFT)
                    | FIELD_EXPR_F64_BIT;
                Some((meta, imm_bits))
            }
            Self::UnaryArgFieldConstOp { op, ic0, imm, i32_result } => {
                let arg0 = arg0?;
                let arg_tid = unsafe { crate::engine::layout::object_type_id(layout, arg0)? };
                if arg_tid == u32::MAX {
                    return None;
                }
                let (t0, off0) =
                    unsafe { crate::engine::append::match_field_ic_tid(layout, arg_tid, ic0)? };
                let k0 = Self::encode_field_kind(layout, t0)?;
                let off0 = u16::try_from(off0).ok()?;
                let meta = (tid as u64)
                    | ((op as u64) << FIELD_EXPR_OP_SHIFT)
                    | (k0 << FIELD_EXPR_KIND0_SHIFT)
                    | if i32_result { FIELD_EXPR_I32_RESULT_BIT } else { 0 }
                    | FIELD_EXPR_ARG_FIELD_BIT;
                let offsets = (arg_tid as u64)
                    | ((off0 as u64) << 32)
                    | (((imm as u16) as u64) << 48);
                Some((meta, offsets))
            }
            Self::UnaryStrLenConstOp { op, imm, i32_result } => {
                let meta = (tid as u64)
                    | ((op as u64) << FIELD_EXPR_OP_SHIFT)
                    | if i32_result { FIELD_EXPR_I32_RESULT_BIT } else { 0 }
                    | FIELD_EXPR_STR_LEN_BIT;
                Some((meta, imm as u64))
            }
        }
    }
}
