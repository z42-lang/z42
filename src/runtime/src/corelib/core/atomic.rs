//! Lock-free atomic integer backing for `Std.Threading.AtomicInt` / `AtomicLong` / `AtomicBool`.
//!
//! Stores `Arc<AtomicI64>` inside `NativeData::AtomicI64` on a managed GC object so
//! atomic primitives hold zero GC values, require no global handle table, and reclaim
//! automatically when unreachable.

use std::sync::atomic::AtomicI64;
use std::sync::Arc;

use crate::exec::builtin_abi::BuiltinError;
use crate::object::{tokens::TypeId, NativeData, TypeDesc, Value};

fn atomic_handle_type_desc() -> Arc<TypeDesc> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Arc<TypeDesc>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            Arc::new(TypeDesc {
                name: "Std.Threading.AtomicHandle".to_string(),
                base_name: None,
                class_flags: 0,
                visibility: 0,
                fields: Vec::new(),
                field_index: crate::zpkg::NameIndex::new(),
                vtable: Vec::new(),
                vtable_index: crate::zpkg::NameIndex::new(),
                cold: None,
                id: TypeId::UNRESOLVED,
            })
        })
        .clone()
}

#[inline]
fn atomic_ref(h: &Value) -> Result<&Arc<AtomicI64>, BuiltinError> {
    if let Value::Object(rc) = h {
        if let NativeData::AtomicI64(a) = rc.borrow().native() {
            return Ok(a);
        }
    }
    Err(not_an_atomic(h))
}

#[cold]
#[inline(never)]
fn not_an_atomic(h: &Value) -> BuiltinError {
    match h {
        Value::Null => BuiltinError::ArgumentNull("Value cannot be null. (Parameter 'atomic')".into()),
        _ => BuiltinError::Argument("The object is not an atomic handle (Interlocked.HandleNew). (Parameter 'atomic')".into()),
    }
}

#[z42_macros::builtins]
pub(crate) mod typed {
    use super::{atomic_handle_type_desc, atomic_ref};
    use crate::exec::builtin_abi::BuiltinError;
    use crate::object::{NativeData, Value};
    use crate::vm::VmContext;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::Arc;

    /// Allocate a new GC-managed lock-free atomic 64-bit integer initialized to `initial`.
    #[builtin(name = "__atomic_new")]
    pub(crate) fn atomic_new(ctx: &VmContext, initial: i64) -> Value {
        ctx.heap().alloc_object(
            atomic_handle_type_desc(),
            Vec::new(),
            NativeData::AtomicI64(Arc::new(AtomicI64::new(initial))),
        )
    }

    /// Sequentially-consistent atomic load.
    #[builtin(name = "__atomic_load")]
    pub(crate) fn atomic_load(handle: &Value) -> Result<i64, BuiltinError> {
        Ok(atomic_ref(handle)?.load(Ordering::SeqCst))
    }

    /// Sequentially-consistent atomic store.
    #[builtin(name = "__atomic_store")]
    pub(crate) fn atomic_store(handle: &Value, value: i64) -> Result<(), BuiltinError> {
        atomic_ref(handle)?.store(value, Ordering::SeqCst);
        Ok(())
    }

    /// Sequentially-consistent atomic swap, returning the previous value.
    #[builtin(name = "__atomic_exchange")]
    pub(crate) fn atomic_exchange(handle: &Value, value: i64) -> Result<i64, BuiltinError> {
        Ok(atomic_ref(handle)?.swap(value, Ordering::SeqCst))
    }

    /// Sequentially-consistent atomic compare-exchange: writes `desired` iff current == `expected`;
    /// always returns the previous observed value.
    #[builtin(name = "__atomic_compare_exchange")]
    pub(crate) fn atomic_compare_exchange(
        handle: &Value,
        expected: i64,
        desired: i64,
    ) -> Result<i64, BuiltinError> {
        let prev = match atomic_ref(handle)?.compare_exchange(
            expected,
            desired,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(v) | Err(v) => v,
        };
        Ok(prev)
    }

    /// Sequentially-consistent atomic fetch-add, returning the previous value.
    #[builtin(name = "__atomic_fetch_add")]
    pub(crate) fn atomic_fetch_add(handle: &Value, delta: i64) -> Result<i64, BuiltinError> {
        Ok(atomic_ref(handle)?.fetch_add(delta, Ordering::SeqCst))
    }
}

#[cfg(test)]
#[path = "atomic_tests.rs"]
mod tests;
