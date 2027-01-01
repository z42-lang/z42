//! Values, object storage, layouts and managed handles.
//!
//! The object root and its public value and array modules expose the same types.
//! ```
//! use z42::object::{self, array, value};
//! let _: object::Value = value::Value::I64(42);
//! let _: Option<&object::ArrayObject> = None::<&array::ArrayObject>;
//! ```
//!
//! ```
//! use z42::object::ObjectProtocol;
//! let _: Option<ObjectProtocol<(), ()>> = None;
//! ```
//! ```compile_fail
//! use z42::object::header;
//! ```
//! ```compile_fail
//! use z42::object::protocol::ObjectProtocol;
//! ```
//! Storage consumers use the owning object contract:
//! ```
//! use z42::object::{ScriptObject, OwnedObject, NativeData, FieldWrite, Monitor};
//! let _: Option<OwnedObject> = None;
//! let _: Option<&ScriptObject> = None;
//! let _ = NativeData::None;
//! let _ = FieldWrite::NotRef;
//! let _: Option<Monitor> = None;
//! ```
//! ```compile_fail
//! use z42::object::object::ScriptObject;
//! ```
//! ```compile_fail
//! use z42::object::storage::ScriptObject;
//! ```

//! Heap access implementations stay private; consumers use the object contract.
//! ```compile_fail
//! use z42::object::heap_access::store_field_slot;
//! ```
//! ```compile_fail
//! use z42::object::struct_access::box_struct;
//! ```
//! ```compile_fail
//! use z42::object::types::TypeDesc;
//! ```
//! ```compile_fail
//! use z42::object::Cells;
//! ```
//! ```compile_fail
//! use z42::object::store_field_slot;
//! ```
//! ```compile_fail
//! use z42::object::ReflectedTypeKey;
//! ```

mod protocol;
pub use protocol::ObjectProtocol;
pub mod identity;
/// Runtime token family (TypeId / FnId / StaticFieldId / BuiltinId …) —
/// cross-domain identity primitives owned by the representation layer;
/// `object::tokens` re-exports it as the minting/registry side.
pub mod tokens;
pub mod value;
mod types;
pub(crate) mod header;
mod storage;
mod fields;
mod heap_access;
mod struct_access;
mod owned_object;
mod monitor;
#[cfg_attr(not(feature = "interp"), allow(dead_code))]
mod continuation;
mod reflected_type;
pub mod array;
pub mod string;

pub use value::{
    closure_data_of, decode_prim, encode_prim, format, prim_from_bits,
    prim_to_bits, prim_width, ref_word, tparam_cell,
    ClosureData, InlineRefOwner, InterfaceRef, PinSourceKind, PinnedViewData, RefKind,
    StructArrayElem, Value,
};
pub(crate) use value::{is_ref_tag, struct_blob, value_kind_name, Cells};
pub use types::{
    compose_object_layout, default_value_for, default_value_for_tag,
    ElemType, ElemTypeInfo, EmbeddedUnion, FieldAccess,
    FieldCell, FieldLoc, FieldSlot, ObjectLayout, StructFieldLayout, StructTypeCell, StructTypeLayout,
    TypeArgs, TypeArgsInfo, TypeDesc, TypeDescCold, TypeParamElem, STRUCT_LEAF_ARCSTRING,
    STRUCT_LEAF_GCREF, STRUCT_LEAF_GCREF_ARRAY, STRUCT_LEAF_GCREF_CLOSURE, STRUCT_LEAF_PRIM,
    STRUCT_LEAF_STRUCT, STRUCT_REF_ARC_STRING, STRUCT_REF_GCREF, TAG_ARRAY, TAG_BOOL, TAG_CHAR,
    TAG_F32, TAG_F64, TAG_I8, TAG_I16, TAG_I32, TAG_I64, TAG_OBJECT, TAG_STR, TAG_U8, TAG_U16,
    TAG_U32, TAG_U64, TAG_UNKNOWN,
};
pub(crate) use types::{
    empty_struct_matches, generic_field_zero_overrides, is_prim_tag, named_struct_layout,
    prim_cell_width, resolve_prim_tag, synthesize_object_layout, tag_from_type_name,
    type_args_from_name, MtaForwardShape, MtaForwardStep,
};
pub use header::{ArrRef, ObjRef, VarGcRef, WeakArrRef, WeakObjRef};
pub use storage::{NativeData, ScriptObject};
#[cfg(feature = "interp")]
pub use storage::TaskCompletions;
pub use storage::ObjHeader;
pub(crate) use storage::TypeDescRef;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
pub use storage::object_jit_layout;
pub use fields::FieldWrite;
pub(crate) use heap_access::{
    atomic_cas_ref_slot0, atomic_load_ref_slot0, atomic_store_ref_slot0, atomic_swap_ref_slot0,
    barrier_array_range, store_array_element, store_field_access, store_field_slot,
    store_struct_element_leaf, store_struct_leaf, try_store_array_element,
};
pub(crate) use struct_access::{
    box_struct, box_struct_with_args, fill_boxed_struct, plain_blob_box, refs_store_as_words,
    snapshot_struct_box, snapshot_struct_element, write_plain_blob,
};
pub use owned_object::OwnedObject;
pub use monitor::Monitor;
pub use continuation::ContinuationInfo;
#[cfg(test)]
pub(crate) use continuation::alloc_continuation;
#[cfg_attr(not(feature = "interp"), allow(unused_imports))]
pub(crate) use continuation::{
    alloc_continuation_rooted, continuation_meta, continuation_next, continuation_values, RefTarget,
    for_each_continuation_live_value, set_continuation_next, ResumedStructView,
};
pub(crate) use monitor::{Acquired, ExecOwner, MonitorWaker};
pub(crate) use reflected_type::{
    ReflectedTypeHandle, ReflectedTypeKey, ReflectedTypeShape, TypeDescriptorTable,
};
pub(crate) use reflected_type::{MethodDeclarationKey, MethodProjectionKey};
pub use array::{packed_array_data, reference_array_data, ArrayMode, ArrayObject};
pub(crate) use array::{ArrayDesc, ElemKind, CELL_STRIDE, REF_STRIDE};
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
pub use array::jit_layout as array_jit_layout;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
pub use string::jit_layout as string_jit_layout;
pub use string::Str;

#[cfg(test)]
mod object_tests;
