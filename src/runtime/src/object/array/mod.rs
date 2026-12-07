//! Array storage, element access and native sorting.

mod storage;
mod elements;
mod access;
mod sort;
mod union_elements;
pub use storage::{ArrayMode, ArrayObj};
pub(crate) use storage::{ArrayDesc, ElemKind, CELL_STRIDE, REF_STRIDE};
#[cfg(all(feature = "jit", target_pointer_width = "64"))]
pub use storage::jit_layout;

pub use access::{packed_array_data, reference_array_data};
