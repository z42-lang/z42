//! Heap object writes and insertion barriers; no VM, frame or opcode dependency.
use crate::gc::Heap;
use super::{ArrRef, ObjRef, FieldAccess, FieldWrite, StructArrayElem, Value, is_ref_tag, prim_width};

/// Store a resolved heap field and complete its insertion barrier. SATB deletion
/// is performed by the storage primitive; callers retain their own error policy.
#[inline]
pub(crate) fn store_field_access(heap: &Heap, object: &ObjRef, access: FieldAccess, value: &Value) -> anyhow::Result<()> {
    let wrote = object.borrow().store_access(access, value)?;
    wrote.with_barrier_value(value, |stored| heap.write_barrier_field(&Value::Object(*object), access.offset as usize, stored));
    Ok(())
}

/// Store a heap field by slot; absent storage retains its no-op behavior.
pub(crate) fn store_field_slot(heap: &Heap, object: &ObjRef, slot: usize, value: &Value) -> anyhow::Result<()> {
    let Some(access) = object.borrow().field_access_of(slot) else { return Ok(()) };
    store_field_access(heap, object, access, value)
}

/// Store a heap struct leaf using the reference that actually reaches storage.
pub(crate) fn store_struct_leaf(heap: &Heap, object: &ObjRef, byte_off: u32, kind: u8, value: &Value) -> anyhow::Result<()> {
    let wrote = object.borrow().store_struct_leaf(byte_off, kind, value)?;
    wrote.with_barrier_value(value, |stored| heap.write_barrier_field(&Value::Object(*object), byte_off as usize, stored));
    Ok(())
}

/// Store a leaf in a struct array element, after execution has resolved its handle.
pub(crate) fn store_struct_element_leaf(heap: &Heap, element: &StructArrayElem, byte_off: u32, kind: u8, value: &Value) -> anyhow::Result<()> {
    let array = element.arr.borrow();
    let i = element.index as usize;
    if is_ref_tag(kind) {
        let wrote = array.set_struct_elem_ref(i, byte_off, value)?;
        wrote.with_barrier_value(value, |stored| heap.write_barrier_array_elem(&Value::Array(element.arr), i, stored));
        Ok(())
    } else {
        array.set_struct_elem_prim(i, byte_off, prim_width(kind)?, kind, value)
    }
}

/// Store a typed element and complete the insertion barrier. The caller has
/// checked bounds and the typed IL site's representation contract.
#[inline]
pub(crate) fn store_array_element(heap: &Heap, array: &ArrRef, index: usize, value: &Value) {
    let wrote = array.borrow().set_boxed(index, *value);
    barrier_array_element(heap, array, index, wrote, value);
}

/// Store an untyped element; representation rejection leaves storage unchanged.
/// Language-level assignability and index validation remain the caller's policy.
pub(crate) fn try_store_array_element(heap: &Heap, array: &ArrRef, index: usize, value: &Value) -> anyhow::Result<()> {
    if let Value::BoxedStruct(boxed) = value {
        let layout = array.borrow().struct_layout();
        if let Some(plan) = layout.as_ref().and_then(|layout| layout.union_layout.as_deref()) {
            let elem = array.borrow().element_type();
            anyhow::ensure!(*boxed.type_desc().name == *elem, "inline union element type mismatch");
            let (mut bytes, refs) = boxed.borrow().boxed_blob();
            // Publish the active case as one complete image before marking the array's new edges.
            super::value::union_blob::with_encoded_payload(Some(heap), plan, &mut bytes, &refs, |encoded| {
                array.borrow().write_inline_union_encoded(index, encoded)
            })?;
            barrier_array_range(heap, array, index, 1);
            return Ok(());
        }
    }
    let wrote = array.borrow().try_set_boxed(index, *value)?;
    barrier_array_element(heap, array, index, wrote, value);
    Ok(())
}

/// 元素写入**之后**的写屏障（卡表 / 并发 shade；SATB 删除屏障在写原语里）：落进单元的引用
/// （`wrote`——装不进 8 B 的值是它的盒子）。`ArraySet`、经 `ref` 写元素、`Std.Array.SetValue` 共用这一份。
/// 调用时数组的借用必须已经放掉。
///
/// **装箱 struct 写进 `struct[]` 是例外**：写入把盒子的 blob **拷进**数组，数组持有的是那些引用叶子、
/// 不是盒子。拿盒子判龄的话，老盒子、年轻叶子就漏了卡（叶子此后只靠数组可达，下一次 minor 把它扫掉），
/// 所以这种写入对元素的每个引用叶子发屏障（`barrier_array_range`）。
#[inline]
pub(crate) fn barrier_array_element(heap: &Heap, arr: &ArrRef, i: usize, wrote: FieldWrite, v: &Value) {
    if matches!(v, Value::BoxedStruct(_)) && arr.borrow().struct_layout().is_some() {
        return barrier_array_range(heap, arr, i, 1);
    }
    wrote.with_barrier_value(v, |s| heap.write_barrier_array_elem(&Value::Array(*arr), i, s));
}

/// 批量写入 `dst[di..di+n]` **之后**的写屏障：区间内每个引用槽（REF / MIXED / FROZEN 的元素、
/// struct[] 元素的每个引用叶子）里的堆引用各发一次 `write_barrier_array_elem`——槽里实际落下的引用，
/// 装箱的值给盒子（`ArrayObject::visit_elem_refs`；只收集真正的引用，`List<int>` 的扩容拷贝不分配）。
/// 并发模式要逐个染色新值，所以不能只发一次。调用时数组的借用必须已经放掉。
pub(crate) fn barrier_array_range(heap: &Heap, dst: &ArrRef, di: usize, n: usize) {
    let mut hits: Vec<(usize, Value)> = Vec::new();
    dst.borrow().visit_elem_refs(di, n, |i, v| hits.push((i, *v)));
    if hits.is_empty() {
        return;
    }
    let owner = Value::Array(*dst);
    for (i, v) in &hits {
        heap.write_barrier_array_elem(&owner, *i, v);
    }
}


#[inline]
fn normalize_atomic_ref(v: &Value) -> Value {
    match v {
        Value::InterfaceRef(view) => view.receiver(),
        other => *other,
    }
}

/// Atomically load slot 0 of an `AtomicRefHandle` with explicit memory `ord`.
#[inline]
pub(crate) fn atomic_load_ref_slot0(object: &ObjRef, ord: std::sync::atomic::Ordering) -> Value {
    let b = object.borrow();
    let w = b.cells().load_word(0, ord);
    // SAFETY: slot 0 of `AtomicRefHandle` is a GC-traced reference word owned by `object`.
    unsafe { super::value::ref_word::decode(w) }
}

/// Atomically store `value` into slot 0 of an `AtomicRefHandle` with generational + SATB barriers.
#[inline]
pub(crate) fn atomic_store_ref_slot0(
    heap: &Heap,
    object: &ObjRef,
    value: &Value,
    ord: std::sync::atomic::Ordering,
) -> Result<(), &'static str> {
    use std::sync::atomic::Ordering;
    let norm = normalize_atomic_ref(value);
    let Some(w) = super::value::ref_word::encode(&norm) else {
        return Err("AtomicReference value must be a reference type or null");
    };
    {
        let b = object.borrow();
        let c = b.cells();
        if crate::gc::satb::marking_any() {
            let swap_ord = match ord {
                Ordering::SeqCst => Ordering::SeqCst,
                _ => Ordering::AcqRel,
            };
            let old = c.swap_word_ordered(0, w, swap_ord);
            if old != 0 {
                super::value::ref_word::record_old_word(old);
            }
        } else {
            c.store_word(0, w, ord);
        }
    }
    if norm.is_heap_ref() {
        heap.write_barrier_field(&Value::Object(*object), 0, &norm);
    }
    Ok(())
}

/// Atomically swap slot 0 of an `AtomicRefHandle` with `value`, returning the previous value.
#[inline]
pub(crate) fn atomic_swap_ref_slot0(
    heap: &Heap,
    object: &ObjRef,
    value: &Value,
    ord: std::sync::atomic::Ordering,
) -> Result<Value, &'static str> {
    let norm = normalize_atomic_ref(value);
    let Some(w) = super::value::ref_word::encode(&norm) else {
        return Err("AtomicReference value must be a reference type or null");
    };
    let prev = {
        let b = object.borrow();
        let old = b.cells().swap_word_ordered(0, w, ord);
        if old != 0 && crate::gc::satb::marking_any() {
            super::value::ref_word::record_old_word(old);
        }
        // SAFETY: decoded immediately before any safepoint; SATB recorded when marking.
        unsafe { super::value::ref_word::decode(old) }
    };
    if norm.is_heap_ref() {
        heap.write_barrier_field(&Value::Object(*object), 0, &norm);
    }
    Ok(prev)
}

/// Atomically compare-and-swap slot 0 of an `AtomicRefHandle`, returning the previously observed value.
#[inline]
pub(crate) fn atomic_cas_ref_slot0(
    heap: &Heap,
    object: &ObjRef,
    expected: &Value,
    desired: &Value,
    success: std::sync::atomic::Ordering,
    failure: std::sync::atomic::Ordering,
) -> Result<Value, &'static str> {
    let norm_exp = normalize_atomic_ref(expected);
    let norm_des = normalize_atomic_ref(desired);
    let Some(exp_w) = super::value::ref_word::encode(&norm_exp) else {
        return Err("AtomicReference expected value must be a reference type or null");
    };
    let Some(des_w) = super::value::ref_word::encode(&norm_des) else {
        return Err("AtomicReference desired value must be a reference type or null");
    };
    let (won, observed) = {
        let b = object.borrow();
        match b.cells().cas_word_ordered(0, exp_w, des_w, success, failure) {
            Ok(old) => {
                if old != 0 && crate::gc::satb::marking_any() {
                    super::value::ref_word::record_old_word(old);
                }
                // SAFETY: decoded immediately before any safepoint; SATB recorded when marking.
                (true, unsafe { super::value::ref_word::decode(old) })
            }
            // SAFETY: observed reference word in a live `AtomicRefHandle`.
            Err(actual) => (false, unsafe { super::value::ref_word::decode(actual) }),
        }
    };
    if won && norm_des.is_heap_ref() {
        heap.write_barrier_field(&Value::Object(*object), 0, &norm_des);
    }
    Ok(observed)
}

#[cfg(test)]
#[path = "heap_access_tests.rs"]
mod heap_access_tests;
