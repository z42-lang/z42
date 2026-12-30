use super::prepare_helpers::{encode_add_flags, encode_sub_flags, is_int_reg, pow2_shift, reg_is_i32};
use super::*;

/// Lower one body instruction, returning `(BcOp, absorbed_const_reg)`.
/// `absorbed_const_reg` is `Some(r)` iff `r` was embedded directly as an immediate
/// and is never read from `regs[r]` on either fast or cold paths.
pub(super) fn lower_body_insn(
    ir: &IrFunction,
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
            if let Some(op) = try_lower_num_call(ir, dst, site) {
                op
            } else if let Ok(site_u16) = u16::try_from(site) {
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
        Builtin { dst, site } => {
            if let Some(op) = try_lower_num_builtin(ir, dst, site) {
                op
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

fn try_lower_num_builtin(ir: &IrFunction, dst: u32, site: u32) -> Option<BcOp> {
    let dst = u16::try_from(dst).ok()?;
    let z42_rs::engine::ir::IrAuxSite::Builtin { name, args, .. } =
        *unsafe { ir.aux_sites() }.get(site as usize)?
    else {
        return None;
    };
    let s = unsafe { name.as_str() };
    let a = unsafe { args.as_slice() };
    let u = |k: UnaryKind| {
        (a.len() == 1)
            .then(|| u16::try_from(a[0]).ok())
            .flatten()
            .map(|src| BcOp::Unary { kind: k, wrap_i32: false, dst, src })
    };
    let b = |k: BinKind| {
        if a.len() != 2 {
            return None;
        }
        Some(BcOp::BinI64 {
            kind: k,
            wrap_i32: false,
            dst,
            a: u16::try_from(a[0]).ok()?,
            b: u16::try_from(a[1]).ok()?,
        })
    };
    match s {
        "__bitops_lzcnt32" => u(UnaryKind::Lzcnt32),
        "__bitops_lzcnt64" => u(UnaryKind::Lzcnt64),
        "__bitops_tzcnt32" => u(UnaryKind::Tzcnt32),
        "__bitops_tzcnt64" => u(UnaryKind::Tzcnt64),
        "__bitops_popcnt32" => u(UnaryKind::Popcnt32),
        "__bitops_popcnt64" => u(UnaryKind::Popcnt64),
        "__bitops_bswap16s" => u(UnaryKind::Bswap16s),
        "__bitops_bswap16u" => u(UnaryKind::Bswap16u),
        "__bitops_bswap32s" => u(UnaryKind::Bswap32s),
        "__bitops_bswap32u" => u(UnaryKind::Bswap32u),
        "__bitops_bswap64" => u(UnaryKind::Bswap64),
        "__bitops_rotl32" => b(BinKind::Rotl32),
        "__bitops_rotl64" => b(BinKind::Rotl64),
        "__bitops_rotr32" => b(BinKind::Rotr32),
        "__bitops_rotr64" => b(BinKind::Rotr64),
        "__math_umulh" => b(BinKind::Umulh),
        "__math_smulh" => b(BinKind::Smulh),
        "__binprim_read_u16_le" if a.len() == 2 => Some(BcOp::BinPrimRead {
            kind: 0, dst, arr: u16::try_from(a[0]).ok()?, off: u16::try_from(a[1]).ok()?,
        }),
        "__binprim_read_u32_le" if a.len() == 2 => Some(BcOp::BinPrimRead {
            kind: 4, dst, arr: u16::try_from(a[0]).ok()?, off: u16::try_from(a[1]).ok()?,
        }),
        "__binprim_read_u64_le" if a.len() == 2 => Some(BcOp::BinPrimRead {
            kind: 8, dst, arr: u16::try_from(a[0]).ok()?, off: u16::try_from(a[1]).ok()?,
        }),
        "__binprim_write_u16_le" if a.len() == 3 => Some(BcOp::BinPrimWrite {
            kind: 0, arr: u16::try_from(a[0]).ok()?, off: u16::try_from(a[1]).ok()?, val: u16::try_from(a[2]).ok()?,
        }),
        "__binprim_write_u32_le" if a.len() == 3 => Some(BcOp::BinPrimWrite {
            kind: 2, arr: u16::try_from(a[0]).ok()?, off: u16::try_from(a[1]).ok()?, val: u16::try_from(a[2]).ok()?,
        }),
        "__binprim_write_u64_le" if a.len() == 3 => Some(BcOp::BinPrimWrite {
            kind: 4, arr: u16::try_from(a[0]).ok()?, off: u16::try_from(a[1]).ok()?, val: u16::try_from(a[2]).ok()?,
        }),
        _ => None,
    }
}

fn try_lower_num_call(ir: &IrFunction, dst: u32, site: u32) -> Option<BcOp> {
    let dst = u16::try_from(dst).ok()?;
    let cs = unsafe { ir.call_sites() }.get(site as usize)?;
    if cs.mta.len != 0 {
        return None;
    }
    let fn_name = unsafe { cs.func.as_str() };
    if fn_name == unsafe { ir.name.as_str() } {
        return None;
    }
    let a = unsafe { cs.args.as_slice() };
    let u = |k: UnaryKind| {
        (a.len() == 1)
            .then(|| u16::try_from(a[0]).ok())
            .flatten()
            .map(|src| BcOp::Unary { kind: k, wrap_i32: false, dst, src })
    };
    let b = |k: BinKind| {
        if a.len() != 2 {
            return None;
        }
        Some(BcOp::BinI64 {
            kind: k,
            wrap_i32: false,
            dst,
            a: u16::try_from(a[0]).ok()?,
            b: u16::try_from(a[1]).ok()?,
        })
    };
    let rd = |kind: u8| {
        if a.len() != 2 {
            return None;
        }
        Some(BcOp::BinPrimRead {
            kind,
            dst,
            arr: u16::try_from(a[0]).ok()?,
            off: u16::try_from(a[1]).ok()?,
        })
    };
    let wr = |kind: u8| {
        if a.len() != 3 {
            return None;
        }
        Some(BcOp::BinPrimWrite {
            kind,
            arr: u16::try_from(a[0]).ok()?,
            off: u16::try_from(a[1]).ok()?,
            val: u16::try_from(a[2]).ok()?,
        })
    };
    match fn_name {
        "Std.Numerics.BitOperations.LeadingZeroCount"
        | "Std.Numerics.BitOperations.LeadingZeroCount$1$uint" => u(UnaryKind::Lzcnt32),
        "Std.Numerics.BitOperations.LeadingZeroCount$1$ulong" => u(UnaryKind::Lzcnt64),
        "Std.Numerics.BitOperations.TrailingZeroCount"
        | "Std.Numerics.BitOperations.TrailingZeroCount$1$uint"
        | "Std.Numerics.BitOperations.TrailingZeroCount$1$int" => u(UnaryKind::Tzcnt32),
        "Std.Numerics.BitOperations.TrailingZeroCount$1$ulong"
        | "Std.Numerics.BitOperations.TrailingZeroCount$1$long" => u(UnaryKind::Tzcnt64),
        "Std.Numerics.BitOperations.PopCount"
        | "Std.Numerics.BitOperations.PopCount$1$uint" => u(UnaryKind::Popcnt32),
        "Std.Numerics.BitOperations.PopCount$1$ulong" => u(UnaryKind::Popcnt64),
        "Std.Numerics.BitOperations.ReverseEndianness"
        | "Std.Numerics.BitOperations.ReverseEndianness$1$sbyte" => u(UnaryKind::Bswap8s),
        "Std.Numerics.BitOperations.ReverseEndianness$1$byte" => u(UnaryKind::Bswap8u),
        "Std.Numerics.BitOperations.ReverseEndianness$1$short" => u(UnaryKind::Bswap16s),
        "Std.Numerics.BitOperations.ReverseEndianness$1$ushort" => u(UnaryKind::Bswap16u),
        "Std.Numerics.BitOperations.ReverseEndianness$1$int" => u(UnaryKind::Bswap32s),
        "Std.Numerics.BitOperations.ReverseEndianness$1$uint" => u(UnaryKind::Bswap32u),
        "Std.Numerics.BitOperations.ReverseEndianness$1$long"
        | "Std.Numerics.BitOperations.ReverseEndianness$1$ulong" => u(UnaryKind::Bswap64),
        "Std.Numerics.BitOperations.RotateLeft"
        | "Std.Numerics.BitOperations.RotateLeft$2$uint$int" => b(BinKind::Rotl32),
        "Std.Numerics.BitOperations.RotateLeft$2$ulong$int" => b(BinKind::Rotl64),
        "Std.Numerics.BitOperations.RotateRight"
        | "Std.Numerics.BitOperations.RotateRight$2$uint$int" => b(BinKind::Rotr32),
        "Std.Numerics.BitOperations.RotateRight$2$ulong$int" => b(BinKind::Rotr64),
        "Std.Math.BigMulHigh" | "Std.Math.BigMulHigh$2$ulong$ulong" => b(BinKind::Umulh),
        "Std.Math.BigMulHigh$2$long$long" => b(BinKind::Smulh),
        "Std.Math.BigMul" | "Std.Math.BigMul$2$int$int" => b(BinKind::BigMulI32),
        "Std.Buffers.BinaryPrimitives.ReadUInt16LittleEndian"
        | "Std.Buffers.BinaryPrimitives.ReadUInt16LittleEndian$2$byte[]$int"
        | "Std.Buffers.BinaryPrimitives._readU16Le"
        | "Std.Buffers.BinaryPrimitives._readU16Le$2$byte[]$int" => rd(0),
        "Std.Buffers.BinaryPrimitives.ReadInt16LittleEndian"
        | "Std.Buffers.BinaryPrimitives.ReadInt16LittleEndian$2$byte[]$int" => rd(1),
        "Std.Buffers.BinaryPrimitives.ReadUInt16BigEndian"
        | "Std.Buffers.BinaryPrimitives.ReadUInt16BigEndian$2$byte[]$int" => rd(2),
        "Std.Buffers.BinaryPrimitives.ReadInt16BigEndian"
        | "Std.Buffers.BinaryPrimitives.ReadInt16BigEndian$2$byte[]$int" => rd(3),
        "Std.Buffers.BinaryPrimitives.ReadUInt32LittleEndian"
        | "Std.Buffers.BinaryPrimitives.ReadUInt32LittleEndian$2$byte[]$int"
        | "Std.Buffers.BinaryPrimitives._readU32Le"
        | "Std.Buffers.BinaryPrimitives._readU32Le$2$byte[]$int" => rd(4),
        "Std.Buffers.BinaryPrimitives.ReadInt32LittleEndian"
        | "Std.Buffers.BinaryPrimitives.ReadInt32LittleEndian$2$byte[]$int" => rd(5),
        "Std.Buffers.BinaryPrimitives.ReadUInt32BigEndian"
        | "Std.Buffers.BinaryPrimitives.ReadUInt32BigEndian$2$byte[]$int" => rd(6),
        "Std.Buffers.BinaryPrimitives.ReadInt32BigEndian"
        | "Std.Buffers.BinaryPrimitives.ReadInt32BigEndian$2$byte[]$int" => rd(7),
        "Std.Buffers.BinaryPrimitives.ReadUInt64LittleEndian"
        | "Std.Buffers.BinaryPrimitives.ReadUInt64LittleEndian$2$byte[]$int"
        | "Std.Buffers.BinaryPrimitives.ReadInt64LittleEndian"
        | "Std.Buffers.BinaryPrimitives.ReadInt64LittleEndian$2$byte[]$int"
        | "Std.Buffers.BinaryPrimitives._readU64Le"
        | "Std.Buffers.BinaryPrimitives._readU64Le$2$byte[]$int" => rd(8),
        "Std.Buffers.BinaryPrimitives.ReadUInt64BigEndian"
        | "Std.Buffers.BinaryPrimitives.ReadUInt64BigEndian$2$byte[]$int"
        | "Std.Buffers.BinaryPrimitives.ReadInt64BigEndian"
        | "Std.Buffers.BinaryPrimitives.ReadInt64BigEndian$2$byte[]$int" => rd(9),
        "Std.Buffers.BinaryPrimitives.WriteUInt16LittleEndian"
        | "Std.Buffers.BinaryPrimitives.WriteUInt16LittleEndian$3$byte[]$int$ushort"
        | "Std.Buffers.BinaryPrimitives.WriteInt16LittleEndian"
        | "Std.Buffers.BinaryPrimitives.WriteInt16LittleEndian$3$byte[]$int$short"
        | "Std.Buffers.BinaryPrimitives._writeU16Le"
        | "Std.Buffers.BinaryPrimitives._writeU16Le$3$byte[]$int$ushort" => wr(0),
        "Std.Buffers.BinaryPrimitives.WriteUInt16BigEndian"
        | "Std.Buffers.BinaryPrimitives.WriteUInt16BigEndian$3$byte[]$int$ushort"
        | "Std.Buffers.BinaryPrimitives.WriteInt16BigEndian"
        | "Std.Buffers.BinaryPrimitives.WriteInt16BigEndian$3$byte[]$int$short" => wr(1),
        "Std.Buffers.BinaryPrimitives.WriteUInt32LittleEndian"
        | "Std.Buffers.BinaryPrimitives.WriteUInt32LittleEndian$3$byte[]$int$uint"
        | "Std.Buffers.BinaryPrimitives.WriteInt32LittleEndian"
        | "Std.Buffers.BinaryPrimitives.WriteInt32LittleEndian$3$byte[]$int$int"
        | "Std.Buffers.BinaryPrimitives._writeU32Le"
        | "Std.Buffers.BinaryPrimitives._writeU32Le$3$byte[]$int$uint" => wr(2),
        "Std.Buffers.BinaryPrimitives.WriteUInt32BigEndian"
        | "Std.Buffers.BinaryPrimitives.WriteUInt32BigEndian$3$byte[]$int$uint"
        | "Std.Buffers.BinaryPrimitives.WriteInt32BigEndian"
        | "Std.Buffers.BinaryPrimitives.WriteInt32BigEndian$3$byte[]$int$int" => wr(3),
        "Std.Buffers.BinaryPrimitives.WriteUInt64LittleEndian"
        | "Std.Buffers.BinaryPrimitives.WriteUInt64LittleEndian$3$byte[]$int$ulong"
        | "Std.Buffers.BinaryPrimitives.WriteInt64LittleEndian"
        | "Std.Buffers.BinaryPrimitives.WriteInt64LittleEndian$3$byte[]$int$long"
        | "Std.Buffers.BinaryPrimitives._writeU64Le"
        | "Std.Buffers.BinaryPrimitives._writeU64Le$3$byte[]$int$ulong" => wr(4),
        "Std.Buffers.BinaryPrimitives.WriteUInt64BigEndian"
        | "Std.Buffers.BinaryPrimitives.WriteUInt64BigEndian$3$byte[]$int$ulong"
        | "Std.Buffers.BinaryPrimitives.WriteInt64BigEndian"
        | "Std.Buffers.BinaryPrimitives.WriteInt64BigEndian$3$byte[]$int$long" => wr(5),
        _ => None,
    }
}
