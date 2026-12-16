//! Dispatch cache representation and publication primitives.
pub(crate) mod ic;
pub(crate) mod vcall;
pub(crate) mod ctor;
pub(crate) mod isa;
pub(crate) mod receiver;
pub(crate) mod functions;
pub(in crate::metadata) mod isa_cache;
pub(in crate::metadata) mod instance_isa;

// Dependents outside `metadata` name these entries here; the submodules stay the owners.
pub use ctor::{instance_type_args, site_for};
pub(crate) use ctor::make_fallback_type_desc;
pub use functions::fn_by_id;
pub(crate) use functions::{call_arity, lazy_call_id, CallArity};
pub use ic::{FieldIc, FieldIcEntry, FIELD_IC_GUARD_MASK, ObjNewSite, VCallIc};
pub(crate) use ic::{
    assert_field_ic_loc, ctorless_hit, ctorless_note, field_ic_install, field_ic_lookup,
    fn_registration_mark, note_fn_registration, vcall_ic_install,
};
pub(crate) use isa::has_erased_array_type_argument;
pub(in crate::metadata) use isa_cache::pair_key;
pub(crate) use receiver::{prim_isa, primitive_class_name, value_synthetic_type_id};
pub use vcall::vcall_ic_hit;
pub(crate) use vcall::{
    erased_iface_slot_key, iface_slot_implementation, iface_slot_method,
    iface_slot_method_template, receiver_type_id, resolve_virtual,
};

#[cfg(all(test, z42_test_facade))]
mod isa_cache_tests;
