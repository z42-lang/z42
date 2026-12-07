//! Static storage and initialization facts. Execution and waiting belong to exec/init.
mod cctor;
mod table;
mod union_slot;
pub(crate) use union_slot::StaticUnionSlot;
pub use cctor::CctorRegistry;
pub(crate) use cctor::{
    CctorState, CCTOR_SENTINEL, is_module_pseudo_type,
    owner_class_of_static_field, owner_class_of_static_func,
};
pub use table::{StaticTable, StaticCell};
pub(crate) use table::StaticOwner;

mod fields;
pub use fields::StaticFields;
