//! Value representation and primitive cell codecs.

mod representation;
mod payloads;
mod codec;
mod cells;
pub mod ref_word;
pub mod tparam_cell;
pub mod struct_blob;
pub(crate) mod union_blob;
pub use representation::Value;
pub use payloads::{closure_data_of, ClosureData, PinSourceKind, PinnedViewData, RefKind, StructArrayElem};
pub use codec::{decode_prim, encode_prim, is_ref_tag, prim_from_bits, prim_to_bits, prim_width};
pub use cells::Cells;

pub mod format;
pub mod boxed_hash;

mod interface_ref;
pub use interface_ref::InterfaceRef;

mod kind;
pub use kind::value_kind_name;
