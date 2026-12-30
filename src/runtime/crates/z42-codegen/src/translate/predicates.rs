//! Static type predicates + operator-kind enums + field/array shape probes.

use super::*;
use z42_rs::engine::layout::{PackedArrayMode, VmLayout};
use z42_rs::engine::ir::IrType;

#[inline]
pub(super) fn is_int_typed(rt: &[IrType], dst: u32, a: u32, b: u32) -> bool {
    let get = |i: u32| rt.get(i as usize).copied().unwrap_or(IrType::Unknown);
    get(dst).is_integer() && get(a).is_integer() && get(b).is_integer()
}

#[derive(Clone, Copy)]
pub(super) enum BinopKind {
    Add,
    Sub,
    Mul,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    UShr,
}

#[derive(Clone, Copy)]
pub(super) enum F64BinopKind {
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum CmpKind {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy)]
pub(super) enum BoolBinopKind {
    And,
    Or,
}

#[inline]
pub(super) fn is_int_cmp(rt: &[IrType], a: u32, b: u32) -> bool {
    let get = |i: u32| rt.get(i as usize).copied().unwrap_or(IrType::Unknown);
    get(a).is_integer() && get(b).is_integer()
}

#[inline]
pub(super) fn is_bool_typed(rt: &[IrType], dst: u32, a: u32, b: u32) -> bool {
    let is_bool = |i: u32| rt.get(i as usize).copied() == Some(IrType::Bool);
    is_bool(dst) && is_bool(a) && is_bool(b)
}

#[inline]
pub(super) fn is_bool_typed_unary(rt: &[IrType], dst: u32, src: u32) -> bool {
    let is_bool = |i: u32| rt.get(i as usize).copied() == Some(IrType::Bool);
    is_bool(dst) && is_bool(src)
}

#[inline]
pub(super) fn is_int_typed_unary(rt: &[IrType], dst: u32, src: u32) -> bool {
    let is_int = |i: u32| {
        rt.get(i as usize)
            .copied()
            .unwrap_or(IrType::Unknown)
            .is_integer()
    };
    is_int(dst) && is_int(src)
}

#[inline]
pub(super) fn is_f64_typed(rt: &[IrType], dst: u32, a: u32, b: u32) -> bool {
    let is_f64 = |i: u32| rt.get(i as usize).copied() == Some(IrType::F64);
    is_f64(dst) && is_f64(a) && is_f64(b)
}

#[inline]
pub(super) fn is_f64_cmp(rt: &[IrType], a: u32, b: u32) -> bool {
    let is_f64 = |i: u32| rt.get(i as usize).copied() == Some(IrType::F64);
    is_f64(a) && is_f64(b)
}

#[inline]
pub(super) fn is_f64_typed_unary(rt: &[IrType], dst: u32, src: u32) -> bool {
    let is_f64 = |i: u32| rt.get(i as usize).copied() == Some(IrType::F64);
    is_f64(dst) && is_f64(src)
}

#[inline]
pub(super) fn is_typed(rt: &[IrType], reg: u32, expected: IrType) -> bool {
    rt.get(reg as usize).copied() == Some(expected)
}

#[derive(Clone, Copy)]
pub(super) struct FieldPrim {
    pub(super) load_ty: cranelift_codegen::ir::Type,
    pub(super) ext: FieldExt,
    pub(super) reg_tag: i64,
    pub(super) field_tag: u8,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum FieldExt {
    Sext,
    Uext,
    Keep,
    Float,
}

pub(super) fn field_prim_kind(
    rt: &[IrType],
    reg: u32,
    layout: &VmLayout,
) -> Option<FieldPrim> {
    let (load_ty, ext, reg_tag, field_tag) = match rt.get(reg as usize).copied()? {
        IrType::I8 => (types::I8, FieldExt::Sext, 0, layout.field_tag_i8),
        IrType::I16 => (types::I16, FieldExt::Sext, 0, layout.field_tag_i16),
        IrType::I32 => (types::I32, FieldExt::Sext, 0, layout.field_tag_i32),
        IrType::I64 => (types::I64, FieldExt::Keep, 0, layout.field_tag_i64),
        IrType::U8 => (types::I8, FieldExt::Uext, 0, layout.field_tag_u8),
        IrType::U16 => (types::I16, FieldExt::Uext, 0, layout.field_tag_u16),
        IrType::U32 => (types::I32, FieldExt::Uext, 0, layout.field_tag_u32),
        IrType::U64 => (types::I64, FieldExt::Keep, 0, layout.field_tag_u64),
        IrType::F64 => (types::F64, FieldExt::Float, 1, layout.field_tag_f64),
        IrType::Bool => (types::I8, FieldExt::Uext, 2, layout.field_tag_bool),
        IrType::Char => (types::I32, FieldExt::Uext, 3, layout.field_tag_char),
        _ => return None,
    };
    Some(FieldPrim {
        load_ty,
        ext,
        reg_tag,
        field_tag,
    })
}

pub(super) fn arr_prim_elem(rt: &[IrType], reg: u32) -> Option<(u8, PackedArrayMode)> {
    match rt.get(reg as usize).copied() {
        Some(IrType::U8) => Some((TAG_I64, PackedArrayMode::Bytes)),
        Some(IrType::I64) => Some((TAG_I64, PackedArrayMode::I64)),
        Some(IrType::F64) => Some((TAG_F64, PackedArrayMode::F64)),
        Some(IrType::I32) => Some((TAG_I64, PackedArrayMode::I32)),
        Some(IrType::Char) => Some((TAG_CHAR, PackedArrayMode::Chars)),
        _ => None,
    }
}

pub(super) fn arr_ref_elem(rt: &[IrType], reg: u32) -> bool {
    matches!(
        rt.get(reg as usize).copied(),
        Some(IrType::Ref) | Some(IrType::Str) | Some(IrType::Unknown)
    )
}

pub(super) fn idx_int_ok(rt: &[IrType], reg: u32) -> bool {
    is_typed(rt, reg, IrType::I64) || is_typed(rt, reg, IrType::I32)
}

pub(super) fn is_drop_free_primitive(rt: &[IrType], reg: u32) -> bool {
    matches!(
        rt.get(reg as usize).copied(),
        Some(
            IrType::I8
                | IrType::I16
                | IrType::I32
                | IrType::I64
                | IrType::U8
                | IrType::U16
                | IrType::U32
                | IrType::U64
                | IrType::F32
                | IrType::F64
                | IrType::Bool
                | IrType::Char
        )
    )
}

#[inline]
pub(super) fn reg_is_u64(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied() == Some(IrType::U64)
}

#[inline]
pub(super) fn pair_u64(types: &[IrType], a: u32, b: u32) -> bool {
    reg_is_u64(types, a) || reg_is_u64(types, b)
}

#[inline]
pub(super) fn owner_type(name: &str) -> Option<&str> {
    let base = name.split(['$', ':']).next()?;
    base.rsplit_once('.').map(|(owner, _)| owner)
}
