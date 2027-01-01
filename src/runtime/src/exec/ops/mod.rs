//! Engine-independent instruction operations.
pub mod object;
pub(crate) mod convert;
pub mod structs;
pub(crate) mod union_frame;
pub(crate) mod union_heap;
pub(crate) mod semantic_builtins;
pub mod vcall;
pub(crate) mod shared_interface;
pub(crate) mod shared_call;
pub mod obj_new;
pub mod cast;
pub(crate) mod exception;
pub mod call;
pub mod stringify;
pub mod references;
pub mod const_string;

// Dependents outside `exec` name these entries here; the submodules stay the owners.
pub use call::fn_ref_id;
pub(crate) use cast::is_subclass_or_eq_td;
pub(crate) use object::array::{ElemMode, elem_mode};
pub(crate) use object::array::read_union_into;
pub(crate) use object::array_bulk::{check_untyped_store, copy_range, elem_get_boxed};
pub(crate) use object::field::load_named;
pub(crate) use object::statics::{read_union, write_union};
pub use object::struct_leaf::struct_value_eq;
pub(crate) use object::struct_leaf::{
    box_struct_blob, boxed_struct_field_get, same_typed_struct_value_eq, struct_value_hash,
    value_type_equals,
};
pub use object::OpError;
pub use stringify::stringify_dispatch;
pub(crate) use structs::{
    adapt_imported_struct, box_struct_slot, copy_struct_region, inline_array_addr,
    inline_array_get, inline_array_set, project_inline_struct, snapshot_struct_view, write_region,
};
