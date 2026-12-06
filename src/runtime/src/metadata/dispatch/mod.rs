//! Dispatch cache representation and publication primitives.
pub mod ic;
pub mod vcall;
pub mod ctor;
pub mod isa;
pub mod receiver;
pub mod functions;
pub mod isa_cache;

// Dependents outside `metadata` name these entries here; the submodules stay the owners.
pub use ctor::make_fallback_type_desc;
pub use functions::{call_arity, fn_by_id, lazy_call_id, CallArity};
pub use ic::{
    field_ic_install, field_ic_lookup, note_fn_registration, FieldIC, FieldICEntry, ObjNewSite,
    VCallIC, assert_field_ic_loc, ctorless_hit, ctorless_note, fn_registration_mark,
    vcall_ic_install,
};
pub(crate) use isa::has_erased_array_type_argument;
pub(crate) use isa_cache::pair_key;
pub use receiver::{prim_isa, primitive_class_name, value_synthetic_type_id};
pub use vcall::resolve_virtual;
pub(crate) use vcall::{
    erased_iface_slot_key, iface_slot_implementation, iface_slot_method,
    iface_slot_method_template, receiver_type_id,
};

#[cfg(all(test, z42_test_facade))]
mod isa_cache_tests;
