//! Array storage, element access and native sorting.

mod array;
mod array_elems;
mod array_access;
mod array_sort;
mod union_elems;
pub use array::{ArrayDesc, ArrayMode, ArrayObj, ElemKind, CELL_STRIDE, REF_STRIDE};
#[cfg(all(feature = "jit", target_pointer_width = "64"))]
pub use array::jit_layout;

pub use array_access::{packed_array_data, reference_array_data};
