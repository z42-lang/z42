//! Value representation and primitive cell codecs.

mod representation;
mod payloads;
mod codec;
mod cells;
pub mod ref_word;
pub mod tparam_cell;
pub(crate) mod struct_blob;
pub(crate) mod union_blob;
pub use representation::Value;
pub use payloads::{closure_data_of, ClosureData, PinSourceKind, PinnedViewData, RefKind, StructArrayElem};
pub use codec::{decode_prim, encode_prim, prim_from_bits, prim_to_bits, prim_width};
pub(crate) use codec::is_ref_tag;
pub(crate) use cells::Cells;

pub mod format;
pub(crate) mod boxed_hash;
pub(crate) use boxed_hash::{hash_struct_payload, hash_struct_with_floats, normalize_signed_zero};
pub use format::{value_to_str, with_value_str};
#[cfg(test)]
pub(crate) use format::FmtBuf;
pub use ref_word::KIND_MASK;
pub(crate) use ref_word::decode_for_trace;
pub(crate) use union_blob::is_storage_name;

mod interface_ref;
pub use interface_ref::InterfaceRef;

mod kind;
pub(crate) use kind::value_kind_name;
