//! Inline Cranelift emit for f64 ops, numeric convert, and constants.
//!
//! Split out of `translate/mod.rs` by refactor-jit-translate-split (H2).

use super::*;

/// Emit native I64-source integer convert (Convert opcode fast path).
/// All narrow ints (I8/I16/I32/U8/U16/U32) are stored as Value::I64
/// payload internally, so the conversion is just a sign-trunc or
/// zero-trunc of the i64 bits — output type tag stays TAG_I64.
///
/// Caller must have verified `reg_types[src].is_integer()` (I8..U64, all
/// stored as `Value::I64`) and `to_tag` ∈
/// {T_I8, T_I16, T_I32, T_I64, T_U8, T_U16, T_U32, T_U64}.
pub(super) fn emit_i64_narrow_bits(
    builder: &mut FunctionBuilder,
    si: cranelift_codegen::ir::Value,
    to_tag: u8,
) -> cranelift_codegen::ir::Value {
    use z42_abi::types::type_tag;
    match to_tag {
        // I64 / U64: no truncation — pass through.
        type_tag::I64 | type_tag::U64 => si,
        // Signed narrowing: ireduce → sextend back to i64 (sign-extend bits).
        type_tag::I8 => {
            let low = builder.ins().ireduce(types::I8, si);
            builder.ins().sextend(types::I64, low)
        }
        type_tag::I16 => {
            let low = builder.ins().ireduce(types::I16, si);
            builder.ins().sextend(types::I64, low)
        }
        type_tag::I32 => {
            let low = builder.ins().ireduce(types::I32, si);
            builder.ins().sextend(types::I64, low)
        }
        // Unsigned narrowing: zero-extend low N bits — equivalent to
        // bit-and with the mask.
        type_tag::U8 => {
            let mask = builder.ins().iconst(types::I64, 0xFF);
            builder.ins().band(si, mask)
        }
        type_tag::U16 => {
            let mask = builder.ins().iconst(types::I64, 0xFFFF);
            builder.ins().band(si, mask)
        }
        type_tag::U32 => {
            let mask = builder.ins().iconst(types::I64, 0xFFFFFFFF);
            builder.ins().band(si, mask)
        }
        // Caller's `type_tag::is_int` restricts to_tag — this is unreachable.
        _ => si,
    }
}

pub(super) fn emit_i64_convert(
    builder: &mut FunctionBuilder,
    regs_base: cranelift_codegen::ir::Value,
    cache: &mut RegCache,
    promoted: &[bool],
    dst: u32,
    src: u32,
    to_tag: u8,
) {
    let si = load_int(builder, cache, promoted, regs_base, src);
    let result = emit_i64_narrow_bits(builder, si, to_tag);
    store_int(builder, cache, promoted, dst, result);
}

/// Emit `frame.regs[dst] = Value::F64(src as f64)` for an integer→float `Convert`.
/// All narrow ints are stored as `Value::I64` with the payload already sign/zero-extended
/// to i64, so a single `fcvt_from_sint`/`fcvt_from_uint` matches interp's full-f64
/// precision for both `F32` and `F64` targets.
pub(super) fn emit_int_to_f64(
    builder: &mut FunctionBuilder,
    regs_base: cranelift_codegen::ir::Value,
    cache: &mut RegCache,
    promoted: &[bool],
    dst: u32,
    src: u32,
    src_signed: bool,
) {
    let si = load_int(builder, cache, promoted, regs_base, src);
    let f = if src_signed {
        builder.ins().fcvt_from_sint(types::F64, si)
    } else {
        builder.ins().fcvt_from_uint(types::F64, si)
    };
    store_f64(builder, promoted, regs_base, dst, f);
}

/// Emit `frame.regs[dst] = Value::I64(f as T)` for an F64→integer `Convert` via
/// saturating `fcvt_to_sint_sat` / `fcvt_to_uint_sat` (matching Rust `as` and NaN→0).
pub(super) fn emit_f64_to_int(
    builder: &mut FunctionBuilder,
    regs_base: cranelift_codegen::ir::Value,
    cache: &mut RegCache,
    promoted: &[bool],
    dst: u32,
    src: u32,
    to_tag: u8,
) {
    use z42_abi::types::type_tag;
    let f = load_f64(builder, promoted, regs_base, src);
    let result = match to_tag {
        type_tag::I8 => {
            let v = builder.ins().fcvt_to_sint_sat(types::I8, f);
            builder.ins().sextend(types::I64, v)
        }
        type_tag::I16 => {
            let v = builder.ins().fcvt_to_sint_sat(types::I16, f);
            builder.ins().sextend(types::I64, v)
        }
        type_tag::I32 => {
            let v = builder.ins().fcvt_to_sint_sat(types::I32, f);
            builder.ins().sextend(types::I64, v)
        }
        type_tag::I64 => builder.ins().fcvt_to_sint_sat(types::I64, f),
        type_tag::U64 => builder.ins().fcvt_to_uint_sat(types::I64, f),
        type_tag::U8 => {
            let v = builder.ins().fcvt_to_uint_sat(types::I8, f);
            builder.ins().uextend(types::I64, v)
        }
        type_tag::U16 => {
            let v = builder.ins().fcvt_to_uint_sat(types::I16, f);
            builder.ins().uextend(types::I64, v)
        }
        type_tag::U32 => {
            let v = builder.ins().fcvt_to_uint_sat(types::I32, f);
            builder.ins().uextend(types::I64, v)
        }
        // Caller's `type_tag::is_int` restricts to_tag to the eight integer widths.
        _ => builder.ins().fcvt_to_sint_sat(types::I64, f),
    };
    store_int(builder, cache, promoted, dst, result);
}

/// Emit native `frame.regs[dst] = frame.regs[src]` as a full 16-byte `AbiValue` copy.
/// Valid for every `Value` variant under tracing GC (`AbiValue` is `Copy`, no drop/refcount work).
pub(super) fn emit_value_copy(
    builder: &mut FunctionBuilder,
    regs_base: cranelift_codegen::ir::Value,
    dst: u32,
    src: u32,
) {
    if dst == src {
        return;
    }
    let flags = MemFlagsData::trusted();
    let addr_src = reg_addr(builder, regs_base, src);
    let addr_dst = reg_addr(builder, regs_base, dst);
    let lo = builder.ins().load(types::I64, flags, addr_src, 0);
    let hi = builder.ins().load(types::I64, flags, addr_src, 8);
    builder.ins().store(flags, lo, addr_dst, 0);
    builder.ins().store(flags, hi, addr_dst, 8);
}

/// jit-native-float: emit `frame.regs[dst] = Value::F64(a OP b)` with native
/// Cranelift `fadd`/`fsub`/`fmul`/`fdiv` on the f64 payloads. Caller verified
/// all three regs are `F64`. Result discriminant `TAG_F64`. Matches interp's
/// `int_binop_helper` float arm (plain IEEE f64 arithmetic).
pub(super) fn emit_f64_binop(
    builder: &mut FunctionBuilder,
    regs_base: cranelift_codegen::ir::Value,
    promoted: &[bool],
    dst: u32, a: u32, b: u32,
    op: F64BinopKind,
) {
    // Operands read via resident F64 Variable (2C) or memory, resolved by load_f64.
    let ai = load_f64(builder, promoted, regs_base, a);
    let bi = load_f64(builder, promoted, regs_base, b);
    let result = match op {
        F64BinopKind::Add => builder.ins().fadd(ai, bi),
        F64BinopKind::Sub => builder.ins().fsub(ai, bi),
        F64BinopKind::Mul => builder.ins().fmul(ai, bi),
        F64BinopKind::Div => builder.ins().fdiv(ai, bi),
    };
    store_f64(builder, promoted, regs_base, dst, result);
}

/// jit-native-float: emit `frame.regs[dst] = Value::Bool(a OP b)` for F64 operands
/// via native `fcmp`. Uses ORDERED comparisons (NaN → false) for
/// Eq/Lt/Le/Gt/Ge and UNORDERED-or-not-equal for Ne (NaN != NaN → true),
/// matching Rust's f64 `==`/`<`/… used by interp `numeric_lt`/`ops::compare`.
///
/// SEMANTICS: `scalar::eval_cmp` (F64 arm; CMP = ordered, `Ne` unordered).
/// The `FloatCC::NotEqual` for Ne mirrors `scalar::eval_cmp`'s `va != vb`
/// on NaN (→ true). Inline Cranelift mirror; byte-identity pinned by diff tests.
pub(super) fn emit_f64_cmp(
    builder: &mut FunctionBuilder,
    regs_base: cranelift_codegen::ir::Value,
    promoted: &[bool],
    dst: u32, a: u32, b: u32,
    kind: CmpKind,
    store_mem: bool,
) -> cranelift_codegen::ir::Value {
    let ai = load_f64(builder, promoted, regs_base, a);
    let bi = load_f64(builder, promoted, regs_base, b);
    let result_i8 = builder.ins().fcmp(float_cc_for_cmp(kind), ai, bi);
    if store_mem {
        let addr_dst = reg_addr(builder, regs_base, dst);
        store_const_tag(builder, addr_dst, TAG_BOOL, result_i8);
    }
    result_i8
}

pub(super) fn float_cc_for_cmp(kind: CmpKind) -> cranelift_codegen::ir::condcodes::FloatCC {
    use cranelift_codegen::ir::condcodes::FloatCC;
    match kind {
        CmpKind::Eq => FloatCC::Equal,             // ordered: NaN==NaN → false
        CmpKind::Ne => FloatCC::NotEqual,          // unordered: NaN!=NaN → true
        CmpKind::Lt => FloatCC::LessThan,
        CmpKind::Le => FloatCC::LessThanOrEqual,
        CmpKind::Gt => FloatCC::GreaterThan,
        CmpKind::Ge => FloatCC::GreaterThanOrEqual,
    }
}

/// jit-native-float: emit `frame.regs[dst] = Value::F64(-src)` via native `fneg`
/// (flips the IEEE sign bit; `-NaN` stays NaN). Caller verified both F64.
pub(super) fn emit_f64_neg(
    builder: &mut FunctionBuilder,
    regs_base: cranelift_codegen::ir::Value,
    promoted: &[bool],
    dst: u32, src: u32,
) {
    let si     = load_f64(builder, promoted, regs_base, src);
    let result = builder.ins().fneg(si);
    store_f64(builder, promoted, regs_base, dst, result);
}

/// Emit native `frame.regs[dst] = Value::F64(val)`.
pub(super) fn emit_const_f64(
    builder: &mut FunctionBuilder,
    regs_base: cranelift_codegen::ir::Value,
    dst: u32, val: f64,
) {
    let addr_dst = reg_addr(builder, regs_base, dst);
    let v        = builder.ins().f64const(val);
    store_const_tag(builder, addr_dst, TAG_F64, v);
}

/// Emit native `frame.regs[dst] = Value::Bool(val)`.
pub(super) fn emit_const_bool(
    builder: &mut FunctionBuilder,
    regs_base: cranelift_codegen::ir::Value,
    dst: u32, val: bool,
) {
    let addr_dst = reg_addr(builder, regs_base, dst);
    let v        = builder.ins().iconst(types::I8, if val { 1 } else { 0 });
    store_const_tag(builder, addr_dst, TAG_BOOL, v);
}

/// Emit native `frame.regs[dst] = Value::Char(val)` — store TAG_CHAR + 4 B
/// codepoint payload. Caller must have verified `reg_types[dst] == Char`
/// (review.md C11 #4).
pub(super) fn emit_const_char(
    builder: &mut FunctionBuilder,
    regs_base: cranelift_codegen::ir::Value,
    dst: u32, val: char,
) {
    let addr_dst = reg_addr(builder, regs_base, dst);
    let v        = builder.ins().iconst(types::I32, val as u32 as i64);
    store_const_tag(builder, addr_dst, TAG_CHAR, v);
}

/// Emit native `frame.regs[dst] = Value::Null` — just stores TAG_NULL.
/// Caller must have verified the previous slot value is Drop-free (any
/// primitive `IrType` — I64/F64/Bool/Char). For Ref/Str/Unknown dst we
/// keep the helper path so the Drop runs (review.md C11 #4).
pub(super) fn emit_const_null(
    builder: &mut FunctionBuilder,
    regs_base: cranelift_codegen::ir::Value,
    dst: u32,
) {
    let addr_dst = reg_addr(builder, regs_base, dst);
    // Payload slot is left as-is; the discriminant alone defines `Null`.
    store_tag_const(builder, addr_dst, TAG_NULL);
}
