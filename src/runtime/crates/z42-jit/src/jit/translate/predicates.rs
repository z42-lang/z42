//! Static type predicates + operator-kind enums + field/array shape probes.
//!
//! Split out of `translate/mod.rs` by refactor-jit-translate-split (H2).

use super::*;

/// True iff `reg_types[dst]`, `reg_types[a]`, `reg_types[b]` are all integer
/// types (`I8..U64`). Out-of-range or `Unknown` regs fall back to the slow
/// (helper-call) path.
///
/// jit-unbox-regalloc Phase 2A : widened from `== I64` to
/// `is_integer()`. Every narrow integer (`I8..U64`) is physically stored as
/// `Value::I64` (payload i64 @off8), and the VM computes **all** integer
/// arithmetic/bitwise ops as signed i64 wrapping regardless of the declared
/// type (`jit_add` fast path + `int_bitop_helper` + interp `exec_value` all
/// operate on the i64 payload). So the native `iadd`/`band`/… path is
/// byte-identical to the helper for any integer type — the old `== I64`
/// predicate was leaving `int`/`uint`/`short`/… arithmetic on the helper path
/// for no reason. Narrowing is handled separately by the explicit `Convert`
/// op (`emit_i64_convert`), not here (z42 has no implicit narrowing →
/// intermediates stay i64).
///
/// **Unsigned note**（fix-u64-semantics 已落地）: 任一侧静态 `U64` 的比较/除模/
/// 右移在 u64 位域执行——比较用 Unsigned `IntCC`、除模 `udiv`/`urem`、右移 `ushr`
/// （判据 `exec::ops::scalar::pair_u64` / `reg_is_u64`，与 interp 分派点同源）。
/// 动态（Unknown）站点与窄无符号 U8/U16/U32（零扩展恒正）保持 signed——后者
/// 逐位等价，前者是文档化的 signed 回落。
#[inline]
pub(super) fn is_int_typed(func: &Function, dst: u32, a: u32, b: u32) -> bool {
    let rt = &func.reg_types;
    let get = |i: u32| rt.get(i as usize).copied().unwrap_or(IrType::Unknown);
    get(dst).is_integer() && get(a).is_integer() && get(b).is_integer()
}

/// Binary op kind passed to `emit_i64_binop`. Mirrors the subset of
/// `Instruction` variants we specialize so far.
///
/// review.md C2 P1 follow-up : bitwise + shift opcodes added.
/// `Shl` / `Shr` mask the shift amount by 63 to match the helper
/// `jit_shl` / `jit_shr` behavior (`x << (y & 63)`).
/// fix-u64-semantics: `UShr` = 逻辑右移（左操作数静态 `U64` 的 `>>`）。
#[derive(Clone, Copy)]
pub(super) enum BinopKind { Add, Sub, Mul, BitAnd, BitOr, BitXor, Shl, Shr, UShr }

/// F64 binary op kind for `emit_f64_binop` (jit-native-float). `Div` is safe
/// natively: IEEE float divide-by-zero yields ±inf/NaN (no trap), unlike i64
/// `sdiv` which must stay on the helper for the catchable exception.
#[derive(Clone, Copy)]
pub(super) enum F64BinopKind { Add, Sub, Mul, Div }

/// Comparison op kind for `emit_i64_cmp`.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum CmpKind { Eq, Ne, Lt, Le, Gt, Ge }

/// Bool binary op kind for `emit_bool_binop`.
#[derive(Clone, Copy)]
pub(super) enum BoolBinopKind { And, Or }

/// Integer comparison fast-path predicate. Output is always `Bool` regardless
/// of input — we only need both operands to be integer types (`I8..U64`, all
/// stored as `Value::I64`). Phase 2A widened this from `== I64`; the native
/// compare is signed (`icmp`), matching the VM's uniform signed treatment of
/// all integer types incl. `U64` (see `is_int_typed`).
#[inline]
pub(super) fn is_int_cmp(func: &Function, a: u32, b: u32) -> bool {
    let rt = &func.reg_types;
    let get = |i: u32| rt.get(i as usize).copied().unwrap_or(IrType::Unknown);
    get(a).is_integer() && get(b).is_integer()
}

/// Bool binary-op predicate (And/Or): all three regs are Bool.
#[inline]
pub(super) fn is_bool_typed(func: &Function, dst: u32, a: u32, b: u32) -> bool {
    let rt = &func.reg_types;
    let is_bool = |i: u32| rt.get(i as usize).copied() == Some(IrType::Bool);
    is_bool(dst) && is_bool(a) && is_bool(b)
}

/// Bool unary-op predicate (Not): both regs are Bool.
#[inline]
pub(super) fn is_bool_typed_unary(func: &Function, dst: u32, src: u32) -> bool {
    let rt = &func.reg_types;
    let is_bool = |i: u32| rt.get(i as usize).copied() == Some(IrType::Bool);
    is_bool(dst) && is_bool(src)
}

/// Integer unary-op predicate (BitNot / Neg fast-path): both regs are integer
/// types (`I8..U64`). Phase 2A widened this from `== I64`; native `ineg`/`bnot`
/// on the i64 payload is byte-identical to the helper (`Value::I64(-n)` /
/// `Value::I64(!n)`) for any narrow integer, all stored as `Value::I64`.
#[inline]
pub(super) fn is_int_typed_unary(func: &Function, dst: u32, src: u32) -> bool {
    let rt = &func.reg_types;
    let is_int = |i: u32| rt.get(i as usize).copied().unwrap_or(IrType::Unknown).is_integer();
    is_int(dst) && is_int(src)
}

/// jit-native-float: `true` iff `dst`, `a`, `b` are all `IrType::F64` (double).
/// Only `F64` — `F32` is stored widened as `Value::F64` and must round to f32
/// precision on write, which the native `fadd`/… path does not do, so `F32`
/// keeps the helper path. Mixed int/float also stays on the helper (which
/// promotes int→f64).
#[inline]
pub(super) fn is_f64_typed(func: &Function, dst: u32, a: u32, b: u32) -> bool {
    let rt = &func.reg_types;
    let is_f64 = |i: u32| rt.get(i as usize).copied() == Some(IrType::F64);
    is_f64(dst) && is_f64(a) && is_f64(b)
}

/// jit-native-float: both compare operands are `F64` (dst is Bool).
#[inline]
pub(super) fn is_f64_cmp(func: &Function, a: u32, b: u32) -> bool {
    let rt = &func.reg_types;
    let is_f64 = |i: u32| rt.get(i as usize).copied() == Some(IrType::F64);
    is_f64(a) && is_f64(b)
}

/// jit-native-float: both unary operands are `F64` (Neg).
#[inline]
pub(super) fn is_f64_typed_unary(func: &Function, dst: u32, src: u32) -> bool {
    let rt = &func.reg_types;
    let is_f64 = |i: u32| rt.get(i as usize).copied() == Some(IrType::F64);
    is_f64(dst) && is_f64(src)
}

/// Predicate: `reg_types[reg]` is `expected`. Used by const-emit fast paths.
#[inline]
pub(super) fn is_typed(func: &Function, reg: u32, expected: IrType) -> bool {
    func.reg_types.get(reg as usize).copied() == Some(expected)
}

/// How to natively load/store a register's static primitive type against an object's
/// field cell — mirroring `prim_from_bits` / `prim_to_bits`. `load_ty` = the cell's
/// width, `ext` = how to widen a loaded scalar into the 16B register payload, `reg_tag` = the `Value` discriminant stamped into
/// the register tag byte (int types → `Value::I64` = 0; floats → `Value::F64` = 1),
/// `field_tag` = the exact `TAG_*` the cell must have — the kind byte the site's `FieldIC`
/// entry is compared against (`field_ic`), so a register typed differently from the field
/// never takes the native path. `None` for types not inlined (F32 / Str / Ref / Void /
/// Unknown) → those keep the `jit_field_get`/`jit_field_set` helper (references have their
/// own inline path).
#[derive(Clone, Copy)]
pub(super) struct FieldPrim {
    pub(super) load_ty: cranelift_codegen::ir::Type,
    pub(super) ext: FieldExt,
    pub(super) reg_tag: i64,
    pub(super) field_tag: u8,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum FieldExt { Sext, Uext, Keep, Float }

pub(super) fn field_prim_kind(
    func: &Function, reg: u32, layout: &z42_abi::jit::JitVmLayout,
) -> Option<FieldPrim> {
    let (load_ty, ext, reg_tag, field_tag) = match func.reg_types.get(reg as usize).copied()? {
        IrType::I8  => (types::I8,  FieldExt::Sext,  0, layout.field_tag_i8),
        IrType::I16 => (types::I16, FieldExt::Sext,  0, layout.field_tag_i16),
        IrType::I32 => (types::I32, FieldExt::Sext,  0, layout.field_tag_i32),
        IrType::I64 => (types::I64, FieldExt::Keep,  0, layout.field_tag_i64),
        IrType::U8  => (types::I8,  FieldExt::Uext,  0, layout.field_tag_u8),
        IrType::U16 => (types::I16, FieldExt::Uext,  0, layout.field_tag_u16),
        IrType::U32 => (types::I32, FieldExt::Uext,  0, layout.field_tag_u32),
        IrType::U64 => (types::I64, FieldExt::Keep,  0, layout.field_tag_u64),
        IrType::F64 => (types::F64, FieldExt::Float, 1, layout.field_tag_f64),
        // `Value::Bool` / `Value::Char`: the payload's low byte / low 4 bytes (always 0/1 and a
        // valid scalar value), zero-extended like `prim_from_bits`.
        IrType::Bool => (types::I8, FieldExt::Uext, 2, layout.field_tag_bool),
        IrType::Char => (types::I32, FieldExt::Uext, 3, layout.field_tag_char),
        _ => return None, // F32 / Str / Ref / Void / Unknown → helper
    };
    Some(FieldPrim { load_ty, ext, reg_tag, field_tag })
}

/// Array-element classifier for the JIT inline get/set fast path
/// (jit-inline-i32-arrays). Returns `(val_tag, mode)`:
/// - `val_tag`: the `Value` tag written into the 16-byte register (0=I64, 1=F64).
///   `int` is stored as `Value::I64`, so I32 uses tag 0.
/// - `mode`: the expected backing mode for a packed read.
///
/// The destination type of an ArrayGet is the expected element type. The
/// stored value of an ArraySet can be wider than the element on a narrowing
/// store, so stores use this only as an eligibility predicate.
pub(super) fn arr_prim_elem(func: &Function, reg: u32) -> Option<(u8, z42_abi::jit::JitPackedArrayMode)> {
    use z42_abi::jit::JitPackedArrayMode;
    match func.reg_types.get(reg as usize).copied() {
        Some(IrType::I64) => Some((TAG_I64, JitPackedArrayMode::I64)),
        Some(IrType::F64) => Some((TAG_F64, JitPackedArrayMode::F64)),
        Some(IrType::I32) => Some((TAG_I64, JitPackedArrayMode::I32)),
        Some(IrType::Char) => Some((TAG_CHAR, JitPackedArrayMode::Chars)),
        _ => None,
    }
}

/// R3 reference-read gate: an `ArrayGet` whose `dst` holds a whole `Value` (a reference,
/// a string, or an erased `T`) — the REF / MIXED inline read writes the decoded tagged `Value`.
pub(super) fn arr_ref_elem(func: &Function, reg: u32) -> bool {
    matches!(func.reg_types.get(reg as usize).copied(),
        Some(IrType::Ref) | Some(IrType::Str) | Some(IrType::Unknown))
}

/// Index-register gate for the array inline fast path: accept `I32` (`int i`)
/// as well as `I64` (`long i`). Both are stored as a `Value::I64` payload in the
/// register, so reading the index as an i64 is correct regardless.
pub(super) fn idx_int_ok(func: &Function, reg: u32) -> bool {
    is_typed(func, reg, IrType::I64) || is_typed(func, reg, IrType::I32)
}

/// True when `reg_types[reg]` is a primitive (drop-free) type — I64 / F64
/// / Bool / Char. Used by inline `ConstNull` to verify the existing slot
/// value is safe to overwrite without running Drop.
pub(super) fn is_drop_free_primitive(func: &Function, reg: u32) -> bool {
    matches!(
        func.reg_types.get(reg as usize).copied(),
        Some(IrType::I64) | Some(IrType::F64) | Some(IrType::Bool) | Some(IrType::Char)
    )
}

/// True iff register `r` has static IR type `U64` (mirrors `exec::ops::scalar::reg_is_u64`).
#[inline]
pub(super) fn reg_is_u64(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied() == Some(IrType::U64)
}

/// True iff either operand has static IR type `U64` (mirrors `exec::ops::scalar::pair_u64`).
#[inline]
pub(super) fn pair_u64(types: &[IrType], a: u32, b: u32) -> bool {
    reg_is_u64(types, a) || reg_is_u64(types, b)
}

/// Extract owning type prefix from a qualified method name (mirrors `exec::call::forward::owner_type`).
#[inline]
pub(super) fn owner_type(name: &str) -> Option<&str> {
    let base = name.split(['$', ':']).next()?;
    base.rsplit_once('.').map(|(owner, _)| owner)
}
