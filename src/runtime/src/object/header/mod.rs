//! Managed block headers, mark bits and tagged handles.

pub(crate) mod marks;
mod obj_ref;
mod arr_ref;
mod block;
mod var_ref;
pub use obj_ref::{ObjRef, WeakObjRef};
pub use arr_ref::{ArrRef, WeakArrRef};
pub(crate) use marks::{MarkKind, next_epoch};
pub(crate) use block::{
    drop_type_bit, BlockType, GcBlockHeader, GcWord, PayloadDropGlue, ALIVE_GEN_BIT, FIRST_GEN,
    KIND_WORD_OFFSET, MAX_GEN_AGE,
};
pub(crate) use block::{payload_ptr_of, BLOCK_ALIGN};
pub use var_ref::VarGcRef;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
pub(crate) use block::{
    AGE_MASK, AGE_SHIFT, ASCII_STR_BIT, HEADER_SIZE_OFFSET, HEADER_TYPE_TAG_OFFSET, REMEMBERED_BIT,
};
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
pub(crate) use var_ref::{ADDR_BITS, HANDLE_ADDR_MASK};
