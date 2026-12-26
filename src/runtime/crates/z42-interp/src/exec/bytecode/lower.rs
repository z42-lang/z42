use super::prepare::{encode_add_flags, encode_sub_flags, is_int_reg, pow2_shift, reg_is_i32};
use super::*;

/// Lower one body instruction, returning `(BcOp, absorbed_const_reg)`.
/// `absorbed_const_reg` is `Some(r)` iff `r` was embedded directly as an immediate
/// and is never read from `regs[r]` on either fast or cold paths.
pub(super) fn lower_body_insn(
    insn: &IrInsn,
    types: &[IrType],
    strs: &[z42_abi::types::AbiStr],
    known_consts: &[Option<i64>],
    block: u16,
    ii: u16,
    abs_insn: u32,
) -> (BcOp, Option<u32>) {
    use IrInsn::*;
    let is_f64_pair = |a: u32, b: u32| {
        matches!(types.get(a as usize), Some(IrType::F64 | IrType::F32))
            && matches!(types.get(b as usize), Some(IrType::F64 | IrType::F32))
    };
    let is_int_pair = |a: u32, b: u32| is_int_reg(types, a) && is_int_reg(types, b);

    let op = match *insn {
        ConstI32 { dst, val } => BcOp::ConstI64 {
            dst: dst as u16,
            val: i64::from(val),
        },
        ConstI64 { dst, val } => BcOp::ConstI64 {
            dst: dst as u16,
            val,
        },
        ConstF64 { dst, val } => BcOp::ConstF64 {
            dst: dst as u16,
            bits: val.to_bits(),
        },
        ConstBool { dst, val } => BcOp::ConstTag {
            tag: value_tag::BOOL,
            dst: dst as u16,
            payload: u64::from(val != 0),
        },
        ConstChar { dst, val } => {
            let ch = char::from_u32(val).unwrap_or('\0');
            BcOp::ConstTag {
                tag: value_tag::CHAR,
                dst: dst as u16,
                payload: ch as u32 as u64,
            }
        }
        ConstNull { dst } => BcOp::ConstTag {
            tag: value_tag::NULL,
            dst: dst as u16,
            payload: 0,
        },
        Copy { dst, src } => BcOp::Copy {
            dst: dst as u16,
            src: src as u16,
        },

        Add { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Add,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            if matches!(types.get(dst as usize), Some(IrType::Str))
                || matches!(types.get(a as usize), Some(IrType::Str))
                || matches!(types.get(b as usize), Some(IrType::Str))
            {
                return (
                    BcOp::ExecIr {
                        block,
                        ii,
                        abs_insn,
                    },
                    None,
                );
            }
            if a != b && is_int_pair(a, b) {
                if let Some(imm) = known_consts[b as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::AddImm {
                            add_flags: encode_add_flags(types, dst, a, b, false),
                            dst: dst as u16,
                            src: a as u16,
                            imm,
                        },
                        Some(b),
                    );
                }
                if let Some(imm) = known_consts[a as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::AddImm {
                            add_flags: encode_add_flags(types, dst, a, b, true),
                            dst: dst as u16,
                            src: b as u16,
                            imm,
                        },
                        Some(a),
                    );
                }
            }
            BcOp::AddI64 {
                wrap_i32: reg_is_i32(types, dst),
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Sub { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Sub,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            if a != b && is_int_pair(a, b) {
                if let Some(imm) = known_consts[b as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::SubImm {
                            sub_flags: encode_sub_flags(types, dst, a, b),
                            dst: dst as u16,
                            src: a as u16,
                            imm,
                        },
                        Some(b),
                    );
                }
            }
            BcOp::SubI64 {
                wrap_i32: reg_is_i32(types, dst),
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Mul { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Mul,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            BcOp::MulI64 {
                wrap_i32: reg_is_i32(types, dst),
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Div { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Div,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            let unsigned = pair_u64(types, a, b);
            if !unsigned && a != b && is_int_pair(a, b) {
                if let Some(shift) = known_consts[b as usize].and_then(pow2_shift) {
                    return (
                        BcOp::DivPow2I64 {
                            shift,
                            wrap_i32: reg_is_i32(types, dst),
                            dst: dst as u16,
                            src: a as u16,
                        },
                        Some(b),
                    );
                }
            }
            BcOp::BinI64 {
                kind: if unsigned {
                    BinKind::DivU
                } else {
                    BinKind::Div
                },
                wrap_i32: reg_is_i32(types, dst),
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Rem { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Rem,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            BcOp::BinI64 {
                kind: if pair_u64(types, a, b) {
                    BinKind::RemU
                } else {
                    BinKind::Rem
                },
                wrap_i32: reg_is_i32(types, dst),
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        BitAnd { dst, a, b } => {
            if a != b && is_int_pair(a, b) {
                if let Some(imm) = known_consts[b as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::BitAndImm {
                            wrap_i32: reg_is_i32(types, dst),
                            dst: dst as u16,
                            src: a as u16,
                            imm,
                        },
                        Some(b),
                    );
                }
                if let Some(imm) = known_consts[a as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::BitAndImm {
                            wrap_i32: reg_is_i32(types, dst),
                            dst: dst as u16,
                            src: b as u16,
                            imm,
                        },
                        Some(a),
                    );
                }
            }
            BcOp::BinI64 {
                kind: BinKind::BitAnd,
                wrap_i32: reg_is_i32(types, dst),
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        BitOr { dst, a, b } => BcOp::BinI64 {
            kind: BinKind::BitOr,
            wrap_i32: reg_is_i32(types, dst),
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        BitXor { dst, a, b } => BcOp::BinI64 {
            kind: BinKind::BitXor,
            wrap_i32: reg_is_i32(types, dst),
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        Shl { dst, a, b } => BcOp::BinI64 {
            kind: BinKind::Shl,
            wrap_i32: reg_is_i32(types, dst),
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        Shr { dst, a, b } => BcOp::BinI64 {
            kind: if reg_is_u64(types, a) {
                BinKind::ShrU
            } else {
                BinKind::Shr
            },
            wrap_i32: reg_is_i32(types, dst),
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        Neg { dst, src } => BcOp::Unary {
            kind: UnaryKind::Neg,
            wrap_i32: reg_is_i32(types, dst),
            dst: dst as u16,
            src: src as u16,
        },
        Not { dst, src } => BcOp::Unary {
            kind: UnaryKind::Not,
            wrap_i32: false,
            dst: dst as u16,
            src: src as u16,
        },
        BitNot { dst, src } => BcOp::Unary {
            kind: UnaryKind::BitNot,
            wrap_i32: reg_is_i32(types, dst),
            dst: dst as u16,
            src: src as u16,
        },

        Eq { dst, a, b }
        | Ne { dst, a, b }
        | Lt { dst, a, b }
        | Le { dst, a, b }
        | Gt { dst, a, b }
        | Ge { dst, a, b } => {
            let op = match *insn {
                Eq { .. } => CmpOp::Eq,
                Ne { .. } => CmpOp::Ne,
                Lt { .. } => CmpOp::Lt,
                Le { .. } => CmpOp::Le,
                Gt { .. } => CmpOp::Gt,
                Ge { .. } => CmpOp::Ge,
                _ => unreachable!(),
            };
            let unsigned = pair_u64(types, a, b);
            if is_int_pair(a, b) {
                BcOp::BinI64 {
                    kind: BinKind::from_cmp(op, unsigned),
                    wrap_i32: false,
                    dst: dst as u16,
                    a: a as u16,
                    b: b as u16,
                }
            } else {
                BcOp::CmpAny {
                    op_flags: encode_cmp_op(op) | if unsigned { CMP_UNSIGNED } else { 0 },
                    dst: dst as u16,
                    a: a as u16,
                    b: b as u16,
                }
            }
        }
        Convert { dst, src, to_tag }
            if matches!(
                to_tag,
                type_tag::I8
                    | type_tag::I16
                    | type_tag::I32
                    | type_tag::I64
                    | type_tag::U8
                    | type_tag::U16
                    | type_tag::U32
                    | type_tag::U64
                    | type_tag::F32
                    | type_tag::F64
            ) =>
        {
            BcOp::ConvertPrim {
                to_tag,
                dst: dst as u16,
                src: src as u16,
            }
        }

        ArrayGet {
            dst,
            arr,
            idx,
            erased,
        } => {
            if erased == 0 {
                match types.get(dst as usize).copied().unwrap_or(IrType::Unknown) {
                    IrType::I32 => BcOp::ArrayGetI32 {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    IrType::I64 | IrType::U64 => BcOp::ArrayGetI64 {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    IrType::F64 => BcOp::ArrayGetF64 {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    IrType::Ref | IrType::Str => BcOp::ArrayGetRef {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    _ => BcOp::ArrayGetGeneric {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                }
            } else {
                BcOp::ArrayGetGeneric {
                    dst: dst as u16,
                    arr: arr as u16,
                    idx: idx as u16,
                }
            }
        }
        ArraySet { arr, idx, val } => {
            if matches!(types.get(val as usize), Some(IrType::I32)) {
                BcOp::ArraySetI32 {
                    arr: arr as u16,
                    idx: idx as u16,
                    val: val as u16,
                }
            } else {
                BcOp::ArraySetGeneric {
                    arr: arr as u16,
                    idx: idx as u16,
                    val: val as u16,
                }
            }
        }
        ArrayLen { dst, arr } => BcOp::ArrayLen {
            dst: dst as u16,
            arr: arr as u16,
        },
        FieldGet {
            dst,
            obj,
            ic_ptr,
            name_idx,
        } => {
            let fname = unsafe { strs[name_idx as usize].as_str() };
            let is_len = u8::from(matches!(fname, "Length" | "Count"));
            BcOp::FieldGet {
                is_len_name: is_len,
                dst: dst as u16,
                obj: obj as u16,
                ic_ptr,
            }
        }
        FieldSet {
            obj, val, ic_ptr, ..
        } => BcOp::FieldSet {
            obj: obj as u16,
            val: val as u16,
            ic_ptr,
        },
        StaticGet { dst, .. } => BcOp::StaticGet {
            dst: dst as u16,
            abs_insn,
        },
        StaticSet { val, .. } => BcOp::StaticSet {
            val: val as u16,
            abs_insn,
        },
        ConstStr { dst, idx } => BcOp::ConstStr {
            dst: dst as u16,
            idx,
        },
        Call { dst, site } => {
            if let Ok(site_u16) = u16::try_from(site) {
                BcOp::Call {
                    dst: dst as u16,
                    site: site_u16,
                    block,
                    ii,
                }
            } else {
                BcOp::ExecIr {
                    block,
                    ii,
                    abs_insn,
                }
            }
        }
        VCall { dst, obj, site } => {
            if let Ok(site_u16) = u16::try_from(site) {
                BcOp::VCall {
                    dst: dst as u16,
                    obj: obj as u16,
                    site: site_u16,
                    block,
                    ii,
                }
            } else {
                BcOp::ExecIr {
                    block,
                    ii,
                    abs_insn,
                }
            }
        }
        ObjNew { dst, site } => {
            if let Ok(site_u16) = u16::try_from(site) {
                BcOp::ObjNew {
                    dst: dst as u16,
                    site: site_u16,
                    block,
                    ii,
                }
            } else {
                BcOp::ExecIr {
                    block,
                    ii,
                    abs_insn,
                }
            }
        }
        _ => BcOp::ExecIr {
            block,
            ii,
            abs_insn,
        },
    };
    (op, None)
}

pub(super) fn load_add(
    load: &IrInsn,
    add: &IrInsn,
    types: &[IrType],
    analysis: &super::analysis::IrAnalysis,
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

