//! Type shapes, field tags and pure layout operations.

mod field;
mod type_desc;
mod layout;
pub(crate) mod named_struct_layout;
mod elem_type;
mod type_args;
pub use field::{
    default_value_for, default_value_for_tag,
    FieldSlot, TAG_ARRAY, TAG_BOOL, TAG_CHAR, TAG_F32, TAG_F64, TAG_I8, TAG_I16, TAG_I32, TAG_I64,
    TAG_OBJECT, TAG_STR, TAG_U8, TAG_U16, TAG_U32, TAG_U64, TAG_UNKNOWN,
};
pub(crate) use field::{empty_struct_matches, generic_field_zero_overrides, type_args_from_name};
pub use type_desc::{TypeDesc, TypeDescCold};
pub use layout::{
    compose_object_layout, EmbeddedUnion, FieldAccess, FieldCell, FieldLoc, ObjectLayout,
    StructFieldLayout, StructTypeCell, StructTypeLayout, STRUCT_LEAF_ARCSTRING, STRUCT_LEAF_GCREF,
    STRUCT_LEAF_GCREF_ARRAY, STRUCT_LEAF_GCREF_CLOSURE, STRUCT_LEAF_PRIM, STRUCT_LEAF_STRUCT,
    STRUCT_REF_ARC_STRING, STRUCT_REF_GCREF,
};
pub(crate) use layout::{
    is_prim_tag, prim_cell_width, resolve_prim_tag, synthesize_object_layout, tag_from_type_name,
};
pub use elem_type::{ElemType, ElemTypeInfo, TypeParamElem};
pub use type_args::{TypeArgs, TypeArgsInfo};
pub(crate) use type_args::{MtaForwardShape, MtaForwardStep};
