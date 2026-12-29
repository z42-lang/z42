//! Pure name indexing, formatting and generic-marker operations.

pub mod name;
pub mod type_names;
pub mod type_param_markers;
pub mod well_known_names;

pub use name::{intern_symbol, NameIndex};
pub use well_known_names::{
    int_wrapper_scalar_spec, is_scalar_prim_wrapper, STD_DELEGATE, STD_ENUM, STD_OBJECT,
    STD_SINGLE, STD_STRING, STD_VALUE_TYPE,
};
