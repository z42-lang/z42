//! Lock-free atomic primitives backing `Std.Threading.AtomicInt`, `AtomicLong`, `AtomicBool`,
//! and `AtomicReference<T>`.
//!
//! - `AtomicInt` stores `Arc<AtomicI32>` in `NativeData::AtomicI32` for true 32-bit wrap-around
//!   and compare-exchange semantics.
//! - `AtomicLong` / `AtomicBool` store `Arc<AtomicI64>` in `NativeData::AtomicI64`.
//! - `AtomicReference<T>` allocates a 1-slot GC-traced managed object (`AtomicRefHandle`,
//!   `NativeData::None`) and mutates slot 0's 8-byte `ref_word` atomically while firing
//!   generational card-table insertion barriers and concurrent SATB deletion barriers.

use std::sync::atomic::{AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::exec::builtin_abi::BuiltinError;
use crate::object::{
    synthesize_object_layout, tokens::TypeId, FieldSlot, NativeData, ObjRef, TypeDesc,
    TypeDescCold, Value,
};

fn atomic_handle_type_desc() -> Arc<TypeDesc> {
    static CACHE: OnceLock<Arc<TypeDesc>> = OnceLock::new();
    Arc::clone(CACHE.get_or_init(|| {
        Arc::new(TypeDesc {
            name: "Std.Threading.AtomicHandle".to_string(),
            base_name: None,
            class_flags: 0,
            visibility: 0,
            fields: Vec::new(),
            field_index: crate::zpkg::NameIndex::new(),
            vtable: Vec::new(),
            owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
            cold: None,
            id: TypeId::UNRESOLVED,
        })
    }))
}

fn atomic_ref_handle_type_desc() -> &'static Arc<TypeDesc> {
    static CACHE: OnceLock<Arc<TypeDesc>> = OnceLock::new();
    CACHE.get_or_init(|| {
        let fields = vec![FieldSlot {
            name: "value".into(),
            type_tag: "object".into(),
            visibility: 1,
        }];
        let layout = Arc::new(synthesize_object_layout(&fields));
        let field_index = fields
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.to_string(), i))
            .collect();
        Arc::new(TypeDesc {
            name: "Std.Threading.AtomicRefHandle".to_string(),
            base_name: None,
            class_flags: 0,
            visibility: 0,
            fields,
            field_index,
            vtable: Vec::new(),
            owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
            cold: Some(Box::new(TypeDescCold {
                composed_object_layout: Some(layout),
                ..Default::default()
            })),
            id: TypeId::UNRESOLVED,
        })
    })
}

#[inline]
fn atomic64_ref(h: &Value) -> Result<&Arc<AtomicI64>, BuiltinError> {
    if let Value::Object(rc) = h {
        if let NativeData::AtomicI64(a) = rc.borrow().native() {
            return Ok(a);
        }
    }
    Err(not_an_atomic(h))
}

#[inline]
fn atomic32_ref(h: &Value) -> Result<&Arc<AtomicI32>, BuiltinError> {
    if let Value::Object(rc) = h {
        if let NativeData::AtomicI32(a) = rc.borrow().native() {
            return Ok(a);
        }
    }
    Err(not_an_atomic(h))
}

#[inline]
fn atomic_ref_obj(h: &Value) -> Result<ObjRef, BuiltinError> {
    if let Value::Object(rc) = h {
        if std::ptr::eq(
            &*rc.borrow().type_desc,
            &**atomic_ref_handle_type_desc(),
        ) {
            return Ok(*rc);
        }
    }
    Err(not_an_atomic_ref(h))
}

#[cold]
#[inline(never)]
fn not_an_atomic(h: &Value) -> BuiltinError {
    match h {
        Value::Null => {
            BuiltinError::ArgumentNull("Value cannot be null. (Parameter 'atomic')".into())
        }
        _ => BuiltinError::Argument(
            "The object is not a matching atomic integer handle. (Parameter 'atomic')".into(),
        ),
    }
}

#[cold]
#[inline(never)]
fn not_an_atomic_ref(h: &Value) -> BuiltinError {
    match h {
        Value::Null => {
            BuiltinError::ArgumentNull("Value cannot be null. (Parameter 'atomic')".into())
        }
        _ => BuiltinError::Argument(
            "The object is not an AtomicReference handle. (Parameter 'atomic')".into(),
        ),
    }
}

// `MemoryOrder` encoding:
// 0 = Relaxed, 1 = Acquire, 2 = Release, 3 = AcqRel, 4 = SeqCst.
#[inline]
fn parse_load_order(order: i64) -> Result<Ordering, BuiltinError> {
    match order {
        0 => Ok(Ordering::Relaxed),
        1 => Ok(Ordering::Acquire),
        4 => Ok(Ordering::SeqCst),
        2 | 3 => Err(BuiltinError::Argument(
            "Atomic Load does not accept Release or AcqRel memory ordering.".into(),
        )),
        _ => Err(BuiltinError::ArgumentOutOfRange(
            "Unknown MemoryOrder value.".into(),
        )),
    }
}

#[inline]
fn parse_store_order(order: i64) -> Result<Ordering, BuiltinError> {
    match order {
        0 => Ok(Ordering::Relaxed),
        2 => Ok(Ordering::Release),
        4 => Ok(Ordering::SeqCst),
        1 | 3 => Err(BuiltinError::Argument(
            "Atomic Store does not accept Acquire or AcqRel memory ordering.".into(),
        )),
        _ => Err(BuiltinError::ArgumentOutOfRange(
            "Unknown MemoryOrder value.".into(),
        )),
    }
}

#[inline]
fn parse_rmw_order(order: i64) -> Result<Ordering, BuiltinError> {
    match order {
        0 => Ok(Ordering::Relaxed),
        1 => Ok(Ordering::Acquire),
        2 => Ok(Ordering::Release),
        3 => Ok(Ordering::AcqRel),
        4 => Ok(Ordering::SeqCst),
        _ => Err(BuiltinError::ArgumentOutOfRange(
            "Unknown MemoryOrder value.".into(),
        )),
    }
}

#[inline]
fn parse_cas_orders(order: i64) -> Result<(Ordering, Ordering), BuiltinError> {
    match order {
        0 => Ok((Ordering::Relaxed, Ordering::Relaxed)),
        1 => Ok((Ordering::Acquire, Ordering::Acquire)),
        2 => Ok((Ordering::Release, Ordering::Relaxed)),
        3 => Ok((Ordering::AcqRel, Ordering::Acquire)),
        4 => Ok((Ordering::SeqCst, Ordering::SeqCst)),
        _ => Err(BuiltinError::ArgumentOutOfRange(
            "Unknown MemoryOrder value.".into(),
        )),
    }
}

#[z42_rs::builtins]
pub(crate) mod typed {
    use super::{
        atomic32_ref, atomic64_ref, atomic_handle_type_desc, atomic_ref_handle_type_desc,
        atomic_ref_obj, parse_cas_orders, parse_load_order, parse_rmw_order, parse_store_order,
    };
    use crate::exec::builtin_abi::BuiltinError;
    use crate::object::{
        atomic_cas_ref_slot0, atomic_load_ref_slot0, atomic_store_ref_slot0, atomic_swap_ref_slot0,
        NativeData, TypeArgs, Value,
    };
    use crate::vm::VmContext;
    use std::sync::atomic::{AtomicI32, AtomicI64, Ordering};
    use std::sync::Arc;

    // ── 64-bit AtomicI64 (default SeqCst + explicit MemoryOrder + bitwise) ───

    /// Allocate a new GC-managed lock-free atomic 64-bit integer initialized to `initial`.
    #[builtin(name = "__atomic_new")]
    pub(crate) fn atomic_new(ctx: &VmContext, initial: i64) -> Value {
        ctx.heap().alloc_object(
            atomic_handle_type_desc(),
            Vec::new(),
            NativeData::AtomicI64(Arc::new(AtomicI64::new(initial))),
        )
    }

    /// Sequentially-consistent atomic 64-bit load.
    #[builtin(name = "__atomic_load")]
    pub(crate) fn atomic_load(handle: &Value) -> Result<i64, BuiltinError> {
        Ok(atomic64_ref(handle)?.load(Ordering::SeqCst))
    }

    /// Ordered atomic 64-bit load.
    #[builtin(name = "__atomic_load_ord")]
    pub(crate) fn atomic_load_ord(handle: &Value, order: i64) -> Result<i64, BuiltinError> {
        let ord = parse_load_order(order)?;
        Ok(atomic64_ref(handle)?.load(ord))
    }

    /// Sequentially-consistent atomic 64-bit store.
    #[builtin(name = "__atomic_store")]
    pub(crate) fn atomic_store(handle: &Value, value: i64) -> Result<(), BuiltinError> {
        atomic64_ref(handle)?.store(value, Ordering::SeqCst);
        Ok(())
    }

    /// Ordered atomic 64-bit store.
    #[builtin(name = "__atomic_store_ord")]
    pub(crate) fn atomic_store_ord(
        handle: &Value,
        value: i64,
        order: i64,
    ) -> Result<(), BuiltinError> {
        let ord = parse_store_order(order)?;
        atomic64_ref(handle)?.store(value, ord);
        Ok(())
    }

    /// Sequentially-consistent atomic 64-bit swap, returning the previous value.
    #[builtin(name = "__atomic_exchange")]
    pub(crate) fn atomic_exchange(handle: &Value, value: i64) -> Result<i64, BuiltinError> {
        Ok(atomic64_ref(handle)?.swap(value, Ordering::SeqCst))
    }

    /// Ordered atomic 64-bit swap, returning the previous value.
    #[builtin(name = "__atomic_exchange_ord")]
    pub(crate) fn atomic_exchange_ord(
        handle: &Value,
        value: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let ord = parse_rmw_order(order)?;
        Ok(atomic64_ref(handle)?.swap(value, ord))
    }

    /// Sequentially-consistent atomic 64-bit compare-exchange.
    #[builtin(name = "__atomic_compare_exchange")]
    pub(crate) fn atomic_compare_exchange(
        handle: &Value,
        expected: i64,
        desired: i64,
    ) -> Result<i64, BuiltinError> {
        let prev = match atomic64_ref(handle)?.compare_exchange(
            expected,
            desired,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(v) | Err(v) => v,
        };
        Ok(prev)
    }

    /// Ordered atomic 64-bit compare-exchange.
    #[builtin(name = "__atomic_compare_exchange_ord")]
    pub(crate) fn atomic_compare_exchange_ord(
        handle: &Value,
        expected: i64,
        desired: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let (success, failure) = parse_cas_orders(order)?;
        let prev = match atomic64_ref(handle)?.compare_exchange(expected, desired, success, failure)
        {
            Ok(v) | Err(v) => v,
        };
        Ok(prev)
    }

    /// Sequentially-consistent atomic 64-bit fetch-add, returning the previous value.
    #[builtin(name = "__atomic_fetch_add")]
    pub(crate) fn atomic_fetch_add(handle: &Value, delta: i64) -> Result<i64, BuiltinError> {
        Ok(atomic64_ref(handle)?.fetch_add(delta, Ordering::SeqCst))
    }

    /// Ordered atomic 64-bit fetch-add, returning the previous value.
    #[builtin(name = "__atomic_fetch_add_ord")]
    pub(crate) fn atomic_fetch_add_ord(
        handle: &Value,
        delta: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let ord = parse_rmw_order(order)?;
        Ok(atomic64_ref(handle)?.fetch_add(delta, ord))
    }

    /// Ordered atomic 64-bit bitwise fetch-and, returning the previous value.
    #[builtin(name = "__atomic_fetch_and_ord")]
    pub(crate) fn atomic_fetch_and_ord(
        handle: &Value,
        mask: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let ord = parse_rmw_order(order)?;
        Ok(atomic64_ref(handle)?.fetch_and(mask, ord))
    }

    /// Ordered atomic 64-bit bitwise fetch-or, returning the previous value.
    #[builtin(name = "__atomic_fetch_or_ord")]
    pub(crate) fn atomic_fetch_or_ord(
        handle: &Value,
        mask: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let ord = parse_rmw_order(order)?;
        Ok(atomic64_ref(handle)?.fetch_or(mask, ord))
    }

    /// Ordered atomic 64-bit bitwise fetch-xor, returning the previous value.
    #[builtin(name = "__atomic_fetch_xor_ord")]
    pub(crate) fn atomic_fetch_xor_ord(
        handle: &Value,
        mask: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let ord = parse_rmw_order(order)?;
        Ok(atomic64_ref(handle)?.fetch_xor(mask, ord))
    }

    // ── 32-bit AtomicI32 (true 32-bit wrap-around + MemoryOrder + bitwise) ───

    /// Allocate a new GC-managed lock-free atomic 32-bit integer initialized to `initial`.
    #[builtin(name = "__atomic32_new")]
    pub(crate) fn atomic32_new(ctx: &VmContext, initial: i64) -> Value {
        ctx.heap().alloc_object(
            atomic_handle_type_desc(),
            Vec::new(),
            NativeData::AtomicI32(Arc::new(AtomicI32::new(initial as i32))),
        )
    }

    /// Ordered atomic 32-bit load.
    #[builtin(name = "__atomic32_load")]
    pub(crate) fn atomic32_load(handle: &Value, order: i64) -> Result<i64, BuiltinError> {
        let ord = parse_load_order(order)?;
        Ok(i64::from(atomic32_ref(handle)?.load(ord)))
    }

    /// Ordered atomic 32-bit store.
    #[builtin(name = "__atomic32_store")]
    pub(crate) fn atomic32_store(
        handle: &Value,
        value: i64,
        order: i64,
    ) -> Result<(), BuiltinError> {
        let ord = parse_store_order(order)?;
        atomic32_ref(handle)?.store(value as i32, ord);
        Ok(())
    }

    /// Ordered atomic 32-bit swap, returning the previous value.
    #[builtin(name = "__atomic32_exchange")]
    pub(crate) fn atomic32_exchange(
        handle: &Value,
        value: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let ord = parse_rmw_order(order)?;
        Ok(i64::from(atomic32_ref(handle)?.swap(value as i32, ord)))
    }

    /// Ordered atomic 32-bit compare-exchange, returning the previously observed value.
    #[builtin(name = "__atomic32_compare_exchange")]
    pub(crate) fn atomic32_compare_exchange(
        handle: &Value,
        expected: i64,
        desired: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let (success, failure) = parse_cas_orders(order)?;
        let prev = match atomic32_ref(handle)?.compare_exchange(
            expected as i32,
            desired as i32,
            success,
            failure,
        ) {
            Ok(v) | Err(v) => v,
        };
        Ok(i64::from(prev))
    }

    /// Ordered atomic 32-bit fetch-add, returning the previous value.
    #[builtin(name = "__atomic32_fetch_add")]
    pub(crate) fn atomic32_fetch_add(
        handle: &Value,
        delta: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let ord = parse_rmw_order(order)?;
        Ok(i64::from(atomic32_ref(handle)?.fetch_add(delta as i32, ord)))
    }

    /// Ordered atomic 32-bit bitwise fetch-and, returning the previous value.
    #[builtin(name = "__atomic32_fetch_and")]
    pub(crate) fn atomic32_fetch_and(
        handle: &Value,
        mask: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let ord = parse_rmw_order(order)?;
        Ok(i64::from(atomic32_ref(handle)?.fetch_and(mask as i32, ord)))
    }

    /// Ordered atomic 32-bit bitwise fetch-or, returning the previous value.
    #[builtin(name = "__atomic32_fetch_or")]
    pub(crate) fn atomic32_fetch_or(
        handle: &Value,
        mask: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let ord = parse_rmw_order(order)?;
        Ok(i64::from(atomic32_ref(handle)?.fetch_or(mask as i32, ord)))
    }

    /// Ordered atomic 32-bit bitwise fetch-xor, returning the previous value.
    #[builtin(name = "__atomic32_fetch_xor")]
    pub(crate) fn atomic32_fetch_xor(
        handle: &Value,
        mask: i64,
        order: i64,
    ) -> Result<i64, BuiltinError> {
        let ord = parse_rmw_order(order)?;
        Ok(i64::from(atomic32_ref(handle)?.fetch_xor(mask as i32, ord)))
    }

    // ── GC-safe AtomicReference<T> (traced slot 0 + write & SATB barriers) ───

    /// Allocate a 1-slot GC-traced `AtomicRefHandle` initialized to `initial`.
    #[builtin(name = "__atomic_ref_new")]
    pub(crate) fn atomic_ref_new(
        ctx: &VmContext,
        initial: &Value,
    ) -> Result<Value, BuiltinError> {
        let _pin = ctx.heap().pin_all([*initial]);
        let cell = ctx
            .heap()
            .alloc_instance(Arc::clone(atomic_ref_handle_type_desc()), TypeArgs::empty());
        if !matches!(initial, Value::Null) {
            let obj = atomic_ref_obj(&cell)?;
            atomic_store_ref_slot0(ctx.heap(), &obj, initial, Ordering::Release)
                .map_err(|msg| BuiltinError::Argument(msg.into()))?;
        }
        Ok(cell)
    }

    /// Ordered atomic reference load.
    #[builtin(name = "__atomic_ref_load")]
    pub(crate) fn atomic_ref_load(handle: &Value, order: i64) -> Result<Value, BuiltinError> {
        let ord = parse_load_order(order)?;
        let obj = atomic_ref_obj(handle)?;
        Ok(atomic_load_ref_slot0(&obj, ord))
    }

    /// Ordered atomic reference store with generational and SATB barriers.
    #[builtin(name = "__atomic_ref_store")]
    pub(crate) fn atomic_ref_store(
        ctx: &VmContext,
        handle: &Value,
        value: &Value,
        order: i64,
    ) -> Result<(), BuiltinError> {
        let ord = parse_store_order(order)?;
        let obj = atomic_ref_obj(handle)?;
        atomic_store_ref_slot0(ctx.heap(), &obj, value, ord)
            .map_err(|msg| BuiltinError::Argument(msg.into()))
    }

    /// Ordered atomic reference exchange with generational and SATB barriers.
    #[builtin(name = "__atomic_ref_exchange")]
    pub(crate) fn atomic_ref_exchange(
        ctx: &VmContext,
        handle: &Value,
        value: &Value,
        order: i64,
    ) -> Result<Value, BuiltinError> {
        let ord = parse_rmw_order(order)?;
        let obj = atomic_ref_obj(handle)?;
        atomic_swap_ref_slot0(ctx.heap(), &obj, value, ord)
            .map_err(|msg| BuiltinError::Argument(msg.into()))
    }

    /// Ordered atomic reference compare-exchange with generational and SATB barriers.
    #[builtin(name = "__atomic_ref_compare_exchange")]
    pub(crate) fn atomic_ref_compare_exchange(
        ctx: &VmContext,
        handle: &Value,
        expected: &Value,
        desired: &Value,
        order: i64,
    ) -> Result<Value, BuiltinError> {
        let (success, failure) = parse_cas_orders(order)?;
        let obj = atomic_ref_obj(handle)?;
        atomic_cas_ref_slot0(ctx.heap(), &obj, expected, desired, success, failure)
            .map_err(|msg| BuiltinError::Argument(msg.into()))
    }
}

#[cfg(test)]
#[path = "atomic_tests.rs"]
mod tests;
