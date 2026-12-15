//! Specialize the shared argument view without copying the caller's registers.
pub type CallArgs<'a> = z42_engine::CallArgs<'a, crate::object::Value>;
