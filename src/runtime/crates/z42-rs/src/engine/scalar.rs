//! Pure `no_std` scalar semantics single source of truth over [`AbiValue`] and [`IrType`].
//!
//! Shared directly by Core (`exec::ops::scalar`), `z42-interp`, and `z42-jit` so
//! arithmetic, comparison, bitwise, logical, and primitive numeric conversion rules
//! execute inline in every engine without crossing any FFI boundary.
//!
//! Heap-dependent cases (e.g. string concatenation in `Add`, reference/boxed equality
//! in `Eq`/`Ne`, boxed-primitive unboxing in `Convert`) explicitly return
//! [`ScalarError::FallbackToRuntime`] so the caller dispatches to Core's `ObjectService`.

use crate::engine::ir::{IrFunction, IrInsn, IrTerm, IrType, IR_METHOD_FLAG_VCALL_FORWARD};
use z42_abi::types::{type_tag, value_tag, AbiValue};

/// Low-6-bit shift count mask shared across interp, JIT helpers, and JIT inline codegen.
pub const SHIFT_MASK: i64 = 63;

/// Comparison opcode independent of the execution engine.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmpOp {
    Lt = 0,
    Le = 1,
    Gt = 2,
    Ge = 3,
    Eq = 4,
    Ne = 5,
}

/// Outcome failure codes for pure scalar operations.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScalarError {
    TypeMismatch = 1,
    DivByZero = 2,
    InvalidCast = 3,
    NullUnbox = 4,
    InvalidUnicodeScalar = 5,
    UnknownTargetTag = 6,
    /// Operation involves heap/boxed semantics that require Core's `ObjectService`.
    FallbackToRuntime = 7,
}

/// Integer payloads use i64 even when the IR operation produces a signed int.
/// Apply its width at the definition, before a consumer can observe the high bits.
#[inline(always)]
pub fn int_result(types: &[IrType], dst: u32, n: i64) -> i64 {
    wrap_int(types.get(dst as usize) == Some(&IrType::I32), n)
}

#[inline(always)]
pub const fn wrap_int(i32_result: bool, n: i64) -> i64 {
    if i32_result { n as i32 as i64 } else { n }
}

#[inline(always)]
pub fn numeric_result(types: &[IrType], dst: u32, value: AbiValue) -> AbiValue {
    if value.tag == value_tag::I64 {
        AbiValue::from_i64(int_result(types, dst, value.payload as i64))
    } else {
        value
    }
}

/// True iff `types[r]` is statically `IrType::U64`.
#[inline(always)]
pub fn reg_is_u64(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied() == Some(IrType::U64)
}

/// True iff either operand is statically `IrType::U64`.
#[inline(always)]
pub fn pair_u64(types: &[IrType], a: u32, b: u32) -> bool {
    reg_is_u64(types, a) || reg_is_u64(types, b)
}

#[inline(always)]
pub const fn int_div(x: i64, y: i64) -> i64 {
    x.wrapping_div(y)
}

#[inline(always)]
pub const fn int_rem(x: i64, y: i64) -> i64 {
    x.wrapping_rem(y)
}

#[inline(always)]
pub const fn uint_div(x: i64, y: i64) -> i64 {
    ((x as u64).wrapping_div(y as u64)) as i64
}

#[inline(always)]
pub const fn uint_rem(x: i64, y: i64) -> i64 {
    ((x as u64).wrapping_rem(y as u64)) as i64
}

#[inline(always)]
pub const fn shift_left(x: i64, count: i64) -> i64 {
    x << (count & SHIFT_MASK)
}

#[inline(always)]
pub const fn uint_shr(x: i64, count: i64) -> i64 {
    ((x as u64) >> ((count & SHIFT_MASK) as u64)) as i64
}

#[inline(always)]
pub const fn shift_right(x: i64, count: i64, unsigned_lhs: bool) -> i64 {
    if unsigned_lhs {
        uint_shr(x, count)
    } else {
        x >> (count & SHIFT_MASK)
    }
}

#[inline(always)]
fn numeric_binop(
    a: AbiValue,
    b: AbiValue,
    unsigned: bool,
    int_op: impl FnOnce(i64, i64) -> i64,
    float_op: impl FnOnce(f64, f64) -> f64,
) -> Result<AbiValue, ScalarError> {
    match (a.tag, b.tag) {
        (value_tag::I64, value_tag::I64) => Ok(AbiValue::from_i64(int_op(a.payload as i64, b.payload as i64))),
        (value_tag::F64, value_tag::F64) => Ok(AbiValue::from_f64(float_op(
            f64::from_bits(a.payload),
            f64::from_bits(b.payload),
        ))),
        (value_tag::F64, value_tag::I64) => {
            let y = if unsigned { b.payload as f64 } else { (b.payload as i64) as f64 };
            Ok(AbiValue::from_f64(float_op(f64::from_bits(a.payload), y)))
        }
        (value_tag::I64, value_tag::F64) => {
            let x = if unsigned { a.payload as f64 } else { (a.payload as i64) as f64 };
            Ok(AbiValue::from_f64(float_op(x, f64::from_bits(b.payload))))
        }
        _ => Err(ScalarError::TypeMismatch),
    }
}

/// Wrapping numeric addition (`I64` / `F64` with mixed widening).
/// String concatenation (`Str` on either side) returns [`ScalarError::FallbackToRuntime`].
#[inline(always)]
pub fn add_numeric(a: AbiValue, b: AbiValue, unsigned: bool) -> Result<AbiValue, ScalarError> {
    if a.tag == value_tag::STR || b.tag == value_tag::STR {
        return Err(ScalarError::FallbackToRuntime);
    }
    numeric_binop(a, b, unsigned, i64::wrapping_add, |x, y| x + y)
}

#[inline(always)]
pub fn sub_numeric(a: AbiValue, b: AbiValue, unsigned: bool) -> Result<AbiValue, ScalarError> {
    numeric_binop(a, b, unsigned, i64::wrapping_sub, |x, y| x - y)
}

#[inline(always)]
pub fn mul_numeric(a: AbiValue, b: AbiValue, unsigned: bool) -> Result<AbiValue, ScalarError> {
    numeric_binop(a, b, unsigned, i64::wrapping_mul, |x, y| x * y)
}

#[inline(always)]
pub fn div_numeric(a: AbiValue, b: AbiValue, unsigned: bool) -> Result<AbiValue, ScalarError> {
    if a.tag == value_tag::I64 && b.tag == value_tag::I64 && b.payload == 0 {
        return Err(ScalarError::DivByZero);
    }
    if unsigned {
        numeric_binop(a, b, true, uint_div, |x, y| x / y)
    } else {
        numeric_binop(a, b, false, int_div, |x, y| x / y)
    }
}

#[inline(always)]
pub fn rem_numeric(a: AbiValue, b: AbiValue, unsigned: bool) -> Result<AbiValue, ScalarError> {
    if a.tag == value_tag::I64 && b.tag == value_tag::I64 && b.payload == 0 {
        return Err(ScalarError::DivByZero);
    }
    if unsigned {
        numeric_binop(a, b, true, uint_rem, |x, y| x % y)
    } else {
        numeric_binop(a, b, false, int_rem, |x, y| x % y)
    }
}

#[inline(always)]
pub fn neg_numeric(v: AbiValue) -> Result<AbiValue, ScalarError> {
    match v.tag {
        value_tag::I64 => Ok(AbiValue::from_i64((v.payload as i64).wrapping_neg())),
        value_tag::F64 => Ok(AbiValue::from_f64(-f64::from_bits(v.payload))),
        _ => Err(ScalarError::TypeMismatch),
    }
}

#[inline(always)]
pub fn bit_not(v: AbiValue) -> Result<AbiValue, ScalarError> {
    if v.tag == value_tag::I64 {
        Ok(AbiValue::from_i64(!(v.payload as i64)))
    } else {
        Err(ScalarError::TypeMismatch)
    }
}

#[inline(always)]
pub fn bit_binop(
    a: AbiValue,
    b: AbiValue,
    op: impl FnOnce(i64, i64) -> i64,
) -> Result<AbiValue, ScalarError> {
    if a.tag == value_tag::I64 && b.tag == value_tag::I64 {
        Ok(AbiValue::from_i64(op(a.payload as i64, b.payload as i64)))
    } else {
        Err(ScalarError::TypeMismatch)
    }
}

#[inline(always)]
pub fn bit_and(a: AbiValue, b: AbiValue) -> Result<AbiValue, ScalarError> {
    bit_binop(a, b, |x, y| x & y)
}

#[inline(always)]
pub fn bit_or(a: AbiValue, b: AbiValue) -> Result<AbiValue, ScalarError> {
    bit_binop(a, b, |x, y| x | y)
}

#[inline(always)]
pub fn bit_xor(a: AbiValue, b: AbiValue) -> Result<AbiValue, ScalarError> {
    bit_binop(a, b, |x, y| x ^ y)
}

#[inline(always)]
pub fn shl(a: AbiValue, b: AbiValue) -> Result<AbiValue, ScalarError> {
    bit_binop(a, b, shift_left)
}

#[inline(always)]
pub fn shr(a: AbiValue, b: AbiValue, unsigned_lhs: bool) -> Result<AbiValue, ScalarError> {
    bit_binop(a, b, |x, y| shift_right(x, y, unsigned_lhs))
}

#[inline(always)]
pub fn logical_and(a: AbiValue, b: AbiValue) -> Result<AbiValue, ScalarError> {
    match (a.as_bool(), b.as_bool()) {
        (Some(x), Some(y)) => Ok(AbiValue::from_bool(x && y)),
        _ => Err(ScalarError::TypeMismatch),
    }
}

#[inline(always)]
pub fn logical_or(a: AbiValue, b: AbiValue) -> Result<AbiValue, ScalarError> {
    match (a.as_bool(), b.as_bool()) {
        (Some(x), Some(y)) => Ok(AbiValue::from_bool(x || y)),
        _ => Err(ScalarError::TypeMismatch),
    }
}

#[inline(always)]
pub fn logical_not(v: AbiValue) -> Result<AbiValue, ScalarError> {
    match v.as_bool() {
        Some(b) => Ok(AbiValue::from_bool(!b)),
        None => Err(ScalarError::TypeMismatch),
    }
}

#[inline(always)]
fn ordered<const UNSIGNED: bool, const INCLUSIVE: bool>(
    a: AbiValue,
    b: AbiValue,
) -> Result<bool, ScalarError> {
    #[inline(always)]
    fn cmp<T: PartialOrd>(x: T, y: T, inclusive: bool) -> bool {
        if inclusive { x <= y } else { x < y }
    }
    let widen = |bits: u64| if UNSIGNED { bits as f64 } else { (bits as i64) as f64 };
    match (a.tag, b.tag) {
        (value_tag::I64, value_tag::I64) if UNSIGNED => Ok(cmp(a.payload, b.payload, INCLUSIVE)),
        (value_tag::I64, value_tag::I64) => Ok(cmp(a.payload as i64, b.payload as i64, INCLUSIVE)),
        (value_tag::F64, value_tag::F64) => Ok(cmp(
            f64::from_bits(a.payload),
            f64::from_bits(b.payload),
            INCLUSIVE,
        )),
        (value_tag::F64, value_tag::I64) => Ok(cmp(
            f64::from_bits(a.payload),
            widen(b.payload),
            INCLUSIVE,
        )),
        (value_tag::I64, value_tag::F64) => Ok(cmp(
            widen(a.payload),
            f64::from_bits(b.payload),
            INCLUSIVE,
        )),
        (value_tag::CHAR, value_tag::CHAR) if !UNSIGNED => {
            Ok(cmp(a.payload as u32, b.payload as u32, INCLUSIVE))
        }
        (value_tag::CHAR, value_tag::I64) if !UNSIGNED => {
            Ok(cmp((a.payload as u32) as i64, b.payload as i64, INCLUSIVE))
        }
        (value_tag::I64, value_tag::CHAR) if !UNSIGNED => {
            Ok(cmp(a.payload as i64, (b.payload as u32) as i64, INCLUSIVE))
        }
        _ => Err(ScalarError::TypeMismatch),
    }
}

/// Equality over primitive / null / direct-handle pairs.
/// Returns [`ScalarError::FallbackToRuntime`] when strings, boxed structs,
/// interface projections, or stack/struct references need Core's `Value::PartialEq`.
#[inline(always)]
pub fn eval_eq_primitive(a: AbiValue, b: AbiValue, unsigned: bool) -> Result<bool, ScalarError> {
    match (a.tag, b.tag) {
        (value_tag::I64, value_tag::I64) => Ok(a.payload == b.payload),
        (value_tag::F64, value_tag::F64) => {
            Ok(f64::from_bits(a.payload) == f64::from_bits(b.payload))
        }
        (value_tag::BOOL, value_tag::BOOL) => Ok((a.payload as u8 != 0) == (b.payload as u8 != 0)),
        (value_tag::CHAR, value_tag::CHAR) => Ok(a.payload as u32 == b.payload as u32),
        (value_tag::NULL, value_tag::NULL) => Ok(true),
        (value_tag::FUNC_REF, value_tag::FUNC_REF) => Ok(a.payload as u32 == b.payload as u32),
        (value_tag::F64, value_tag::I64) => {
            let y = if unsigned { b.payload as f64 } else { (b.payload as i64) as f64 };
            Ok(f64::from_bits(a.payload) == y)
        }
        (value_tag::I64, value_tag::F64) => {
            let x = if unsigned { a.payload as f64 } else { (a.payload as i64) as f64 };
            Ok(x == f64::from_bits(b.payload))
        }
        (value_tag::CHAR, value_tag::I64) => Ok((a.payload as u32 as i64) == (b.payload as i64)),
        (value_tag::I64, value_tag::CHAR) => Ok((a.payload as i64) == (b.payload as u32 as i64)),
        (value_tag::OBJECT, value_tag::OBJECT)
        | (value_tag::ARRAY, value_tag::ARRAY)
        | (value_tag::CLOSURE, value_tag::CLOSURE) => Ok(a.payload == b.payload),
        // Any pair involving Str, BoxedStruct, StructRef*, AbiInterfaceRef, or Stack*
        // delegates to Core's Value::PartialEq (which handles content/unboxed/projection equality).
        (t1, t2)
            if matches!(
                t1,
                value_tag::STR
                    | value_tag::BOXED_STRUCT
                    | value_tag::STRUCT_REF
                    | value_tag::STRUCT_REF_HEAP
                    | value_tag::INTERFACE_REF
                    | value_tag::STACK_OBJECT
                    | value_tag::STACK_ARRAY
            ) || matches!(
                t2,
                value_tag::STR
                    | value_tag::BOXED_STRUCT
                    | value_tag::STRUCT_REF
                    | value_tag::STRUCT_REF_HEAP
                    | value_tag::INTERFACE_REF
                    | value_tag::STACK_OBJECT
                    | value_tag::STACK_ARRAY
            ) =>
        {
            Err(ScalarError::FallbackToRuntime)
        }
        // Distinct non-widening primitive / null / handle tags are never equal.
        _ => Ok(false),
    }
}

/// Unified comparison evaluator over [`AbiValue`] for both signed and `U64` domains.
#[inline(always)]
pub fn eval_cmp_primitive(
    op: CmpOp,
    a: AbiValue,
    b: AbiValue,
    unsigned: bool,
) -> Result<bool, ScalarError> {
    match op {
        CmpOp::Lt => {
            if unsigned { ordered::<true, false>(a, b) } else { ordered::<false, false>(a, b) }
        }
        CmpOp::Le => {
            if unsigned { ordered::<true, true>(a, b) } else { ordered::<false, true>(a, b) }
        }
        CmpOp::Gt => {
            if unsigned { ordered::<true, false>(b, a) } else { ordered::<false, false>(b, a) }
        }
        CmpOp::Ge => {
            if unsigned { ordered::<true, true>(b, a) } else { ordered::<false, true>(b, a) }
        }
        CmpOp::Eq => eval_eq_primitive(a, b, unsigned),
        CmpOp::Ne => eval_eq_primitive(a, b, unsigned).map(|eq| !eq),
    }
}

/// Fast unchecked comparison when static `reg_types` guarantee both operands are `I64`.
#[inline(always)]
pub const fn eval_cmp_i64(op: CmpOp, a: i64, b: i64, unsigned: bool) -> bool {
    if unsigned {
        let (x, y) = (a as u64, b as u64);
        match op {
            CmpOp::Lt => x < y,
            CmpOp::Le => x <= y,
            CmpOp::Gt => x > y,
            CmpOp::Ge => x >= y,
            CmpOp::Eq => x == y,
            CmpOp::Ne => x != y,
        }
    } else {
        match op {
            CmpOp::Lt => a < b,
            CmpOp::Le => a <= b,
            CmpOp::Gt => a > b,
            CmpOp::Ge => a >= b,
            CmpOp::Eq => a == b,
            CmpOp::Ne => a != b,
        }
    }
}

#[inline(always)]
fn unicode_scalar(u: u32) -> Result<AbiValue, ScalarError> {
    match char::from_u32(u) {
        Some(c) => Ok(AbiValue::from_char(c)),
        None => Err(ScalarError::InvalidUnicodeScalar),
    }
}

#[inline(always)]
fn known_type_tag(to_tag: u8) -> bool {
    matches!(to_tag, type_tag::BOOL..=type_tag::STR | type_tag::OBJECT | type_tag::ARRAY)
}

#[inline(always)]
fn convert_from_i64(x: i64, to_tag: u8, u64_src: bool) -> Result<AbiValue, ScalarError> {
    Ok(match to_tag {
        type_tag::I8 => AbiValue::from_i64((x as i8) as i64),
        type_tag::I16 => AbiValue::from_i64((x as i16) as i64),
        type_tag::I32 => AbiValue::from_i64((x as i32) as i64),
        type_tag::I64 => AbiValue::from_i64(x),
        type_tag::U8 => AbiValue::from_i64((x as u8) as i64),
        type_tag::U16 => AbiValue::from_i64((x as u16) as i64),
        type_tag::U32 => AbiValue::from_i64((x as u32) as i64),
        type_tag::U64 => AbiValue::from_i64(x),
        type_tag::F32 | type_tag::F64 => {
            AbiValue::from_f64(if u64_src { (x as u64) as f64 } else { x as f64 })
        }
        type_tag::CHAR => return unicode_scalar(x as u32),
        _ if known_type_tag(to_tag) => return Err(ScalarError::InvalidCast),
        _ => return Err(ScalarError::UnknownTargetTag),
    })
}

#[inline(always)]
fn convert_from_f64(f: f64, to_tag: u8) -> Result<AbiValue, ScalarError> {
    Ok(match to_tag {
        type_tag::F32 | type_tag::F64 => AbiValue::from_f64(f),
        type_tag::I8 => AbiValue::from_i64((f as i8) as i64),
        type_tag::I16 => AbiValue::from_i64((f as i16) as i64),
        type_tag::I32 => AbiValue::from_i64((f as i32) as i64),
        type_tag::I64 => AbiValue::from_i64(f as i64),
        type_tag::U8 => AbiValue::from_i64((f as u8) as i64),
        type_tag::U16 => AbiValue::from_i64((f as u16) as i64),
        type_tag::U32 => AbiValue::from_i64((f as u32) as i64),
        type_tag::U64 => AbiValue::from_i64((f as u64) as i64),
        type_tag::CHAR => return unicode_scalar(f as u32),
        _ if known_type_tag(to_tag) => return Err(ScalarError::InvalidCast),
        _ => return Err(ScalarError::UnknownTargetTag),
    })
}

#[inline(always)]
fn convert_from_char(u: u32, to_tag: u8) -> Result<AbiValue, ScalarError> {
    Ok(match to_tag {
        type_tag::I8 => AbiValue::from_i64((u as i8) as i64),
        type_tag::I16 => AbiValue::from_i64((u as i16) as i64),
        type_tag::I32 => AbiValue::from_i64((u as i32) as i64),
        type_tag::I64 => AbiValue::from_i64(u as i64),
        type_tag::U8 => AbiValue::from_i64((u as u8) as i64),
        type_tag::U16 => AbiValue::from_i64((u as u16) as i64),
        type_tag::U32 => AbiValue::from_i64(u as i64),
        type_tag::U64 => AbiValue::from_i64(u as i64),
        type_tag::F32 | type_tag::F64 => AbiValue::from_f64(u as f64),
        type_tag::CHAR => return unicode_scalar(u),
        _ if known_type_tag(to_tag) => return Err(ScalarError::InvalidCast),
        _ => return Err(ScalarError::UnknownTargetTag),
    })
}

/// Pure primitive & identity value conversion.
/// Returns [`ScalarError::FallbackToRuntime`] for `BoxedStruct` so Core can unbox
/// a boxed primitive before converting.
#[inline(always)]
pub fn convert_primitive(
    v: AbiValue,
    to_tag: u8,
    u64_src: bool,
) -> Result<AbiValue, ScalarError> {
    match v.tag {
        value_tag::I64 => return convert_from_i64(v.payload as i64, to_tag, u64_src),
        value_tag::F64 => return convert_from_f64(f64::from_bits(v.payload), to_tag),
        value_tag::CHAR => return convert_from_char(v.payload as u32, to_tag),
        value_tag::BOXED_STRUCT => return Err(ScalarError::FallbackToRuntime),
        _ => {}
    }
    match (v.tag, to_tag) {
        (value_tag::STR, type_tag::STR)
        | (value_tag::ARRAY, type_tag::ARRAY)
        | (value_tag::OBJECT, type_tag::OBJECT)
        | (value_tag::BOOL, type_tag::BOOL)
        | (value_tag::NULL, type_tag::STR | type_tag::OBJECT | type_tag::ARRAY) => Ok(v),
        _ if !known_type_tag(to_tag) => Err(ScalarError::UnknownTargetTag),
        (value_tag::NULL, _) => Err(ScalarError::NullUnbox),
        _ => Err(ScalarError::InvalidCast),
    }
}

/// Pure total integer leaf operation over zero or one argument and a compile-time constant.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntLeafOp {
    Add = 0,
    Sub = 1,
    ReverseSub = 2,
    Mul = 3,
    BitAnd = 4,
    BitOr = 5,
    BitXor = 6,
    Const = 7,
    /// Returns the integer receiver itself (`return this;`, e.g. `Int32.GetHashCode()`).
    Identity = 8,
    /// Returns `bool` equality between integer receiver and integer argument (`return this == other;`).
    Eq = 9,
}

/// Sentinel stored in empty 64-bit inline `VCall` leaf PIC slots (`type_id = UNRESOLVED`, `op = 0`).
/// Never equals any valid runtime `type_id` (Core reserves `u32::MAX` as `UNRESOLVED`), so an
/// inline Cranelift probe can match with a single 32-bit compare `(word as u32) == tid`.
pub const VCALL_LEAF_PIC_EMPTY: u64 = u32::MAX as u64;
/// Number of inline PIC slots per eligible `VCall` site (4 × 8B = 32B).
pub const VCALL_LEAF_PIC_SLOTS: usize = 4;

/// Encoded 4-bit opcodes in bits `32..36` of a packed 64-bit `VCall` leaf PIC word.
/// `Sub(k)` normalizes to `PIC_OP_ADD` with negated immediate `-k` when `-k` fits in `i28`.
pub const PIC_OP_CONST: u64 = 1;
pub const PIC_OP_ADD: u64 = 2;
pub const PIC_OP_REVERSE_SUB: u64 = 3;
pub const PIC_OP_MUL: u64 = 4;
pub const PIC_OP_BIT_AND: u64 = 5;
pub const PIC_OP_BIT_OR: u64 = 6;
pub const PIC_OP_BIT_XOR: u64 = 7;
pub const PIC_OP_IDENTITY: u64 = 8;
pub const PIC_OP_EQ_I64: u64 = 9;
/// Arithmetic ops occupy 2..=7, leaving 10..=15 for their signed 32-bit variants.
/// Identity and equality (8, 9) are separate primitives, never arithmetic hits.
pub const PIC_ARITH_I32: u64 = 8;

const PIC_IMM_SHIFT: u32 = 36;
const PIC_IMM_MIN: i64 = -(1i64 << 27);
const PIC_IMM_MAX: i64 = (1i64 << 27) - 1;

/// Verified single-block pure scalar leaf (`k`, `this`, `this == x`, `x <op> k`, or `k - x`)
/// shared by `z42-interp` and `z42-jit` to elide call frames without crossing Core FFI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScalarIntLeaf {
    pub literal: i64,
    pub op: IntLeafOp,
    pub i32_result: bool,
}

impl ScalarIntLeaf {
    /// Extract a pure scalar leaf from an instance/virtual method already vetted by
    /// Core (`IR_METHOD_FLAG_VCALL_FORWARD` guarantees `!is_static`, `params_from == 0xff`,
    /// no generic parameters, no `NoInlining`/`NoOptimization`/`Sret`, and no exceptions).
    pub fn from_vcall_ir(ir: &IrFunction) -> Option<Self> {
        if (ir.method_flags & IR_METHOD_FLAG_VCALL_FORWARD) == 0 || ir.exceptions_len != 0 {
            return None;
        }
        match ir.param_count {
            1 => Self::match_nullary_const_block(ir, 1).or_else(|| Self::match_identity_block(ir)),
            2 => Self::match_unary_block(ir, 1, 2).or_else(|| Self::match_eq_block(ir)),
            _ => None,
        }
    }

    /// Extract a pure integer leaf from a static 1-argument function (`param_count == 1`).
    pub fn from_unary_static_ir(ir: &IrFunction) -> Option<Self> {
        if ir.method_flags != 0 || ir.exceptions_len != 0 || ir.param_count != 1 {
            return None;
        }
        Self::match_unary_block(ir, 0, 1)
    }

    #[inline(always)]
    pub const fn is_nullary(self) -> bool {
        matches!(self.op, IntLeafOp::Const | IntLeafOp::Identity)
    }

    /// True when the leaf operates directly on an integer primitive receiver (`%0`),
    /// rather than an object receiver.
    #[inline(always)]
    pub const fn uses_i64_receiver(self) -> bool {
        matches!(self.op, IntLeafOp::Identity | IntLeafOp::Eq)
    }

    /// True when the leaf produces a `Value::Bool` instead of `Value::I64`.
    #[inline(always)]
    pub const fn returns_bool(self) -> bool {
        matches!(self.op, IntLeafOp::Eq)
    }

    fn match_identity_block(ir: &IrFunction) -> Option<Self> {
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let [block] = blocks else { return None };
        let IrTerm::RetVal { reg: ret } = block.terminator else {
            return None;
        };
        let body = insns
            .get(block.insns_start as usize..)?
            .get(..block.insns_len as usize)?;
        let ok = match body {
            [] => ret == 0,
            [IrInsn::Copy { dst, src: 0 }] => *dst == ret,
            _ => false,
        };
        ok.then_some(Self {
            literal: 0,
            op: IntLeafOp::Identity,
            i32_result: false,
        })
    }

    fn match_eq_block(ir: &IrFunction) -> Option<Self> {
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let reg_types = unsafe { ir.reg_types() };
        let [block] = blocks else { return None };
        let IrTerm::RetVal { reg: ret } = block.terminator else {
            return None;
        };
        if !reg_types.get(1)?.is_integer() || *reg_types.get(ret as usize)? != IrType::Bool {
            return None;
        }
        let body = insns
            .get(block.insns_start as usize..)?
            .get(..block.insns_len as usize)?;
        let [IrInsn::Eq { dst, a, b }] = body else {
            return None;
        };
        if *dst != ret || !((*a == 0 && *b == 1) || (*a == 1 && *b == 0)) {
            return None;
        }
        Some(Self {
            literal: 0,
            op: IntLeafOp::Eq,
            i32_result: false,
        })
    }

    fn match_nullary_const_block(ir: &IrFunction, min_lit_reg: u32) -> Option<Self> {
        // SAFETY: `IrFunction` spans are immutable Core-owned slices valid for the module lifetime.
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let reg_types = unsafe { ir.reg_types() };
        let [block] = blocks else { return None };
        let body = insns
            .get(block.insns_start as usize..)?
            .get(..block.insns_len as usize)?;
        let [only] = body else { return None };
        let (lit_reg, literal) = match *only {
            IrInsn::ConstI32 { dst, val } => (dst, i64::from(val)),
            IrInsn::ConstI64 { dst, val } => (dst, val),
            _ => return None,
        };
        if lit_reg < min_lit_reg {
            return None;
        }
        let IrTerm::RetVal { reg: ret } = block.terminator else {
            return None;
        };
        if ret != lit_reg || !reg_types.get(ret as usize)?.is_integer() {
            return None;
        }
        Some(Self {
            literal,
            op: IntLeafOp::Const,
            i32_result: false,
        })
    }

    fn match_unary_block(ir: &IrFunction, arg_reg: u32, min_lit_reg: u32) -> Option<Self> {
        // SAFETY: `IrFunction` spans are immutable Core-owned slices valid for the module lifetime.
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let reg_types = unsafe { ir.reg_types() };
        let [block] = blocks else { return None };
        let body = insns
            .get(block.insns_start as usize..)?
            .get(..block.insns_len as usize)?;
        let [first, second] = body else { return None };
        let (lit_reg, literal) = match *first {
            IrInsn::ConstI32 { dst, val } => (dst, i64::from(val)),
            IrInsn::ConstI64 { dst, val } => (dst, val),
            _ => return None,
        };
        if lit_reg < min_lit_reg {
            return None;
        }
        let IrTerm::RetVal { reg: ret } = block.terminator else {
            return None;
        };
        if !reg_types.get(arg_reg as usize)?.is_integer()
            || !reg_types.get(lit_reg as usize)?.is_integer()
            || !reg_types.get(ret as usize)?.is_integer()
        {
            return None;
        }
        let (dst, a, b, op) = match *second {
            IrInsn::Add { dst, a, b } => (dst, a, b, IntLeafOp::Add),
            IrInsn::Sub { dst, a, b } => (dst, a, b, IntLeafOp::Sub),
            IrInsn::Mul { dst, a, b } => (dst, a, b, IntLeafOp::Mul),
            IrInsn::BitAnd { dst, a, b } => (dst, a, b, IntLeafOp::BitAnd),
            IrInsn::BitOr { dst, a, b } => (dst, a, b, IntLeafOp::BitOr),
            IrInsn::BitXor { dst, a, b } => (dst, a, b, IntLeafOp::BitXor),
            _ => return None,
        };
        if dst != ret {
            return None;
        }
        let ordered = if a == arg_reg && b == lit_reg {
            op
        } else if a == lit_reg && b == arg_reg {
            if op == IntLeafOp::Sub {
                IntLeafOp::ReverseSub
            } else {
                op
            }
        } else {
            return None;
        };
        Some(Self {
            literal,
            op: ordered,
            i32_result: reg_types[dst as usize] == IrType::I32,
        })
    }

    #[inline(always)]
    pub const fn eval(self, x: i64) -> i64 {
        let k = self.literal;
        let n = match self.op {
            IntLeafOp::Add => x.wrapping_add(k),
            IntLeafOp::Sub => x.wrapping_sub(k),
            IntLeafOp::ReverseSub => k.wrapping_sub(x),
            IntLeafOp::Mul => x.wrapping_mul(k),
            IntLeafOp::BitAnd => x & k,
            IntLeafOp::BitOr => x | k,
            IntLeafOp::BitXor => x ^ k,
            IntLeafOp::Const => k,
            IntLeafOp::Identity => x,
            IntLeafOp::Eq => 0,
        };
        wrap_int(self.i32_result, n)
    }

    /// Pack `(type_id, op, signed 28-bit literal)` into one atomic 64-bit word for inline JIT PICs.
    /// Returns `None` if `type_id == u32::MAX` (`UNRESOLVED`) or the normalized literal overflows `i28`.
    #[inline]
    pub const fn pack_pic_word(self, type_id: u32) -> Option<u64> {
        if type_id == u32::MAX {
            return None;
        }
        let (pic_op, lit) = match self.op {
            IntLeafOp::Const => (PIC_OP_CONST, self.literal),
            IntLeafOp::Add => (PIC_OP_ADD, self.literal),
            IntLeafOp::Sub => {
                let Some(neg) = self.literal.checked_neg() else {
                    return None;
                };
                (PIC_OP_ADD, neg)
            }
            IntLeafOp::ReverseSub => (PIC_OP_REVERSE_SUB, self.literal),
            IntLeafOp::Mul => (PIC_OP_MUL, self.literal),
            IntLeafOp::BitAnd => (PIC_OP_BIT_AND, self.literal),
            IntLeafOp::BitOr => (PIC_OP_BIT_OR, self.literal),
            IntLeafOp::BitXor => (PIC_OP_BIT_XOR, self.literal),
            IntLeafOp::Identity => (PIC_OP_IDENTITY, 0),
            IntLeafOp::Eq => (PIC_OP_EQ_I64, 0),
        };
        if lit < PIC_IMM_MIN || lit > PIC_IMM_MAX {
            return None;
        }
        let pic_op = if self.i32_result { pic_op | PIC_ARITH_I32 } else { pic_op };
        let imm_bits = ((lit as u64) & 0x0FFF_FFFF) << PIC_IMM_SHIFT;
        Some((type_id as u64) | (pic_op << 32) | imm_bits)
    }

    /// Decode a packed PIC word back into `(type_id, pic_op, sign_extended_literal)`.
    #[inline(always)]
    pub const fn decode_pic_word(word: u64) -> (u32, u64, i64) {
        let tid = word as u32;
        let op = (word >> 32) & 0xF;
        let lit = (word as i64) >> PIC_IMM_SHIFT;
        (tid, op, lit)
    }
}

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
                let (IrInsn::FieldGet { dst: r0, obj: 0, ic_ptr: ic0, .. },
                     IrInsn::FieldGet { dst: r1, obj: 0, ic_ptr: ic1, .. }) = (f0, f1) else {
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
                    return Some(Self::UnaryF64Leaf { op: ordered, imm_bits: val.to_bits() });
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
    pub const fn encode_field_kind(layout: &crate::engine::layout::VmLayout, tag: u8) -> Option<u64> {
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
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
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
                let (t0, off0) = unsafe { crate::engine::append::match_field_ic_tid(layout, arg_tid, ic0)? };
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

#[cfg(test)]
#[path = "scalar_tests.rs"]
mod tests;
