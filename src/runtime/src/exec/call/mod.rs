//! Activation records and storage shared by all execution engines.
mod entry;
pub(crate) use entry::{invoke_entry, EntryError};

pub mod frames;
pub(super) mod frame_stack;
pub(super) mod reg_pool;
pub mod stack_alloc;
pub(super) mod struct_arena;
pub(super) mod transient_arena;
pub mod outcome;
pub mod forward;
pub mod type_param_env;
pub mod args {
    //! Borrowed call inputs; backends fill their own activation without an argument Vec.
    use crate::object::Value;

    pub enum CallArgs<'a> {
        Values(&'a [Value]),
        Registers { regs: &'a [Value], indices: &'a [u32] },
        Receiver { receiver: Value, regs: &'a [Value], indices: &'a [u32] },
    }
}
pub mod indirect_return;
pub mod builtin_abi;
pub(crate) mod engine_guards;
pub mod builtin_dispatch;
