//! Borrowed operands stay rooted in the caller until the callee takes ownership.
use crate::object::Value;

#[derive(Clone, Copy)]
pub enum CallArgs<'a> {
    Values(&'a [Value]),
    Registers { regs: &'a [Value], indices: &'a [u32] },
    Receiver { receiver: Value, regs: &'a [Value], indices: &'a [u32] },
}
