// add-array-base-class:
// Std.Array native bindings。`Clone` 浅拷贝;元素是引用类型时共享引用,与 C#
// `System.Array.Clone()` 语义一致。
// add-json-serde: reflective array create/get/set —— serde 反射建/读写
// T[](元素类型只以运行期 Type 已知,无法静态 `new T[n]`)。System.Array parity。
// P1-8 批次 12b:整域迁 builtin ABI v2;实参经 `FromArg` 直读(数组收 `ArrRef` 句柄,
// null/非数组在 ABI 层报 `NullReference`/`InvalidCast`),错误按 C# 口径类型化
// (越界 → `IndexOutOfRangeException`,负长度/负下标 → `ArgumentOutOfRangeException`)。

use crate::exec::ops::ElemMode;
use crate::corelib::core::convert::box_prim_to_heap;
use crate::corelib::core::reflection::type_full_name;
use crate::object::ArrRef;
use crate::object::{default_value_for, ArrayObject};
use crate::object::Value;
use crate::vm::VmContext;

/// Normalize any element-type spelling (short alias / VM tag / FQ wrapper) to the
/// **short element tag** the array modes key on (`ElemKind::of`). Reference types
/// (`string`, user classes) pass through → a REF / MIXED array.
fn elem_tag(name: &str) -> &str {
    match name {
        "sbyte" | "i8" | "Std.SByte" => "sbyte",
        "byte" | "u8" | "Std.Byte" => "byte",
        "short" | "i16" | "Std.Int16" => "short",
        "ushort" | "u16" | "Std.UInt16" => "ushort",
        "int" | "i32" | "Std.Int32" => "int",
        "uint" | "u32" | "Std.UInt32" => "uint",
        "long" | "i64" | "Std.Int64" => "long",
        "ulong" | "u64" | "Std.UInt64" => "ulong",
        "float" | "f32" | "Std.Single" => "float",
        "double" | "f64" | "Std.Double" => "double",
        "bool" | "Std.Boolean" => "bool",
        "char" | "Std.Char" => "char",
        "string" | "Std.String" => "string",
        "object" | "Std.Object" => "object",
        other => other,
    }
}

/// The FQ wrapper name for an **integer** element tag (used to box a packed-int
/// element into a `Std.Int32`/… `BoxedStruct` for reflective GetValue). `None` for
/// non-integer tags (float/double/bool/char box to their own `Value` variant; refs
/// are already object-representation).
fn int_wrapper_fqn(tag: &str) -> Option<&'static str> {
    Some(match tag {
        "sbyte" => "Std.SByte",
        "byte" => "Std.Byte",
        "short" => "Std.Int16",
        "ushort" => "Std.UInt16",
        "int" => "Std.Int32",
        "uint" => "Std.UInt32",
        "long" => "Std.Int64",
        "ulong" => "Std.UInt64",
        _ => return None,
    })
}

/// Read the fully qualified element-type name from a reflective `Std.Type`.
fn type_name_of(v: &Value) -> Option<String> {
    match type_full_name(v) {
        Value::Str(name) => Some(name.to_string()),
        _ => None,
    }
}

#[z42_macros::builtins]
pub(crate) mod typed {
    use super::*;
    use crate::exec::builtin_abi::BuiltinError;

    /// Conservative storage query: only packed primitive arrays are known reference-free.
    #[builtin(name = "__array_may_contain_refs", pure)]
    pub(crate) fn may_contain_refs(array: ArrRef) -> bool {
        !array.borrow().mode().is_prim()
    }

    /// `Array.CreateInstance(Type elementType, int length)` — allocate an `elemType[]`
    /// of length `n`, default-initialised. Primitive element types pack (`int` → a PRIM
    /// array of 4 B elements, etc.); reference types get a REF / MIXED array. The array
    /// carries its short element tag so `GetType().GetElementType()` round-trips.
    /// add-json-serde.
    #[builtin(name = "__array_create")]
    pub(crate) fn create(ctx: &VmContext, elem_type: &Value, length: i64) -> Result<Value, BuiltinError> {
        let n = usize::try_from(length).map_err(|_| BuiltinError::ArgumentOutOfRange(format!(
            "Array.CreateInstance: length must be non-negative, got {length}")))?;
        let name = type_name_of(elem_type).ok_or_else(|| BuiltinError::Argument(
            "Array.CreateInstance: element type has no name".into()))?;
        let tag = elem_tag(&name);
        let default = default_value_for(tag);
        let heap = ctx.heap();
        let et = crate::object::ElemType::intern(tag);
        // Same mode choice as `ArrayNew` (REF for a class / interface element type, …).
        let arr = match crate::exec::ops::elem_mode(ctx, et, false) {
            ElemMode::Struct(layout) => ArrayObject::alloc_struct(heap, et, n, layout),
            ElemMode::Kind(kind) => ArrayObject::alloc_filled(heap, et, kind, n, default),
        };
        if matches!(arr, Value::Null) {
            return Err(BuiltinError::Exception {
                class: "Std.OutOfMemoryException",
                message: format!(
                    "Array.CreateInstance: failed to allocate array of `{name}` with length {n}"
                ),
            });
        }
        Ok(arr)
    }

    /// `Array.GetValue(int index)` — read element `i` as an object. Packed integers are
    /// boxed to the matching wrapper (`BoxedStruct`); double / bool / char / reference
    /// elements are already object-representation. add-json-serde.
    #[builtin(name = "__array_get", this = "GetValue")]
    pub(crate) fn get(ctx: &VmContext, this: ArrRef, index: i64) -> Result<Value, BuiltinError> {
        let i = index.try_into().map_err(|_| index_oob("__array_get", index, &this))?;
        let tag = {
            let a = this.borrow();
            if i >= a.len() {
                return Err(index_oob("__array_get", index, &this));
            }
            elem_tag(&a.element_type()).to_string()
        };
        // 值 struct 数组的元素装箱成快照（`get_boxed` 没有堆，装不了箱）。
        let raw = crate::exec::ops::elem_get_boxed(ctx, &this, i)?;
        match (int_wrapper_fqn(&tag), &raw) {
            (Some(fqn), Value::I64(n)) => box_prim_to_heap(ctx, fqn, *n).map_err(|e| BuiltinError::Internal(format!(
                "__array_get: boxing element {i} as `{fqn}`: {e}"))),
            _ => Ok(raw),
        }
    }

    /// `Array.SetValue(object value, int index)` — write `value` into element `i`,
    /// unboxing a boxed primitive into the packed slot. Arg order mirrors C# as an
    /// instance method (`this` = array).
    #[builtin(name = "__array_set", this = "SetValue")]
    pub(crate) fn set(ctx: &VmContext, this: ArrRef, value: &Value, index: i64) -> Result<(), BuiltinError> {
        let i = index.try_into().map_err(|_| index_oob("__array_set", index, &this))?;
        let raw = {
            let a = this.borrow();
            if i >= a.len() {
                return Err(index_oob("__array_set", index, &this));
            }
            match value {
                Value::BoxedStruct(s) => {
                    let elem = a.element_type();
                    let scalar = crate::zpkg::index::type_names::builtin_keyword(&elem)
                        .is_some_and(|kind| !matches!(kind, "object" | "string"));
                    if scalar || a.zero() != 0 || s.type_desc().is_enum() && &*s.type_desc().name == &*elem {
                        s.borrow().boxed_prim_i64().map(Value::I64).unwrap_or(*value)
                    } else {
                        *value
                    }
                }
                _ => *value,
            }
        };
        crate::exec::ops::check_untyped_store(ctx, &this.borrow(), &raw)?;
        // Untyped callers reject representation mismatches before mutating storage.
        crate::object::try_store_array_element(ctx.heap(), &this, i, &raw)
            .map_err(|e| BuiltinError::InvalidCast(format!("Array.SetValue: {e}")))?;
        Ok(())
    }

    /// `Array.CopyRange(source, sourceIndex, destination, destinationIndex, length)` —
    /// bulk element move, mirroring `System.Array.Copy(Array, int, Array, int, int)`.
    /// perf-bulk-array-copy: the script-side `Array.Copy<T>` was a per-element `for`
    /// loop, so every copied element paid an interpreted `ArrayGet` + `ArraySet`. This
    /// is the same "one bulk primitive, the algorithm stays in script" shape as
    /// `__str_to_chars` / `__str_substring`: it copies a range and nothing else.
    ///
    /// The element semantics — every backing incl. value-struct arrays, boxing / unboxing,
    /// type checks (`ArrayTypeMismatchException` / `InvalidCastException`), overlap, write
    /// barrier — live in `crate::exec::ops::copy_range`; this only parses the arguments.
    #[builtin(name = "__array_copy")]
    pub(crate) fn copy(
        ctx: &VmContext, src: ArrRef, src_index: i64, dst: ArrRef, dst_index: i64, length: i64,
    ) -> Result<(), BuiltinError> {
        let si = non_negative("__array_copy", "sourceIndex", src_index)?;
        let di = non_negative("__array_copy", "destinationIndex", dst_index)?;
        let n = non_negative("__array_copy", "length", length)?;
        crate::exec::ops::copy_range(ctx, &src, si, &dst, di, n)?;
        Ok(())
    }

    #[builtin(name = "__array_snapshot")]
    pub(crate) fn snapshot(ctx: &VmContext, src: ArrRef, start: i64, length: i64) -> Result<Value, BuiltinError> {
        let start = non_negative("__array_snapshot", "start", start)?;
        let n = non_negative("__array_snapshot", "length", length)?;
        let source = src.borrow();
        let len = source.len();
        if start > len || n > len {
            return Err(BuiltinError::ArgumentOutOfRange(format!(
                "Array.Snapshot: start {start}, length {n}, array length {len}")));
        }
        let first = n.min(len - start);
        let heap = ctx.heap();
        let oom = || BuiltinError::Exception {
            class: "Std.OutOfMemoryException",
            message: format!("Array.Snapshot: failed to allocate {n} elements"),
        };
        // Erased generic buffers retain their nominal element type and boxed values.
        // Only materialize the storage descriptor when exporting the array.
        if source.mode() == crate::object::ArrayMode::Mixed {
            let name = format!("$union.{}", &*source.element_type());
            if let Some(layout) = ctx.loader().resolve_type(&name).and_then(|td| td.struct_layout())
                .filter(|layout| layout.union_layout.is_some())
            {
                let elem = crate::object::ElemType::intern(&name);
                let result = ArrayObject::alloc_struct(heap, elem, n, layout.clone());
                let Value::Array(dst) = &result else { return Err(oom()) };
                let _root = heap.pin_all([result.clone()]);
                // Boxes and inline arrays share the encoded heap representation. Take
                // a complete image under the source lock, then publish it separately.
                let mut bytes = smallvec::SmallVec::<[u8; 64]>::from_elem(0, layout.size);
                for i in 0..n {
                    let value = source.get_boxed(if i < first { start + i } else { i - first });
                    let boxed = match value {
                        Value::Null => continue,
                        Value::BoxedStruct(b) if *b.type_desc().name == *elem
                            && b.type_desc().struct_layout_ref().is_some_and(|sl|
                                std::ptr::eq(sl, layout.as_ref()) || sl == layout.as_ref()) => b,
                        _ => return Err(BuiltinError::InvalidCast(format!("Array.Snapshot: expected {name}"))),
                    };
                    crate::object::value::union_blob::read(&boxed.borrow().cells(), 0, &mut bytes)
                        .and_then(|()| dst.borrow().write_inline_union_encoded(i, &bytes))
                        .map_err(|e| BuiltinError::Internal(e.to_string()))?;
                }
                if layout.ref_count() != 0 { crate::object::barrier_array_range(heap, dst, 0, n); }
                return Ok(result);
            }
        }
        let result = heap.alloc_array_with(source.desc(), n, source.struct_layout(), &mut |dst| {
            if first > 0 { dst.copy_elems_from(source, start, 0, first); }
            if first < n { dst.copy_elems_from(source, 0, first, n - first); }
        });
        if matches!(result, Value::Null) { return Err(oom()); }
        Ok(result)
    }

    #[builtin(name = "__array_grow_copy")]
    pub(crate) fn grow_copy(
        ctx: &VmContext, src: ArrRef, count: i64, new_length: i64,
    ) -> Result<Value, BuiltinError> {
        let count = non_negative("__array_grow_copy", "count", count)?;
        let new_len = non_negative("__array_grow_copy", "newLength", new_length)?;
        let source = src.borrow();
        let src_len = source.len();
        if count > src_len || count > new_len {
            return Err(BuiltinError::ArgumentOutOfRange(format!(
                "Array.GrowCopy: count {count}, source length {src_len}, newLength {new_len}")));
        }
        let result = ctx.heap().alloc_array_with(
            source.desc(),
            new_len,
            source.struct_layout(),
            &mut |dst| {
                if count > 0 {
                    dst.copy_elems_from(source, 0, 0, count);
                }
            },
        );
        if matches!(result, Value::Null) {
            return Err(BuiltinError::Exception {
                class: "Std.OutOfMemoryException",
                message: format!("Array.GrowCopy: failed to allocate {new_len} elements"),
            });
        }
        Ok(result)
    }

    #[builtin(name = "__array_try_clear_range")]
    pub(crate) fn try_clear_range(array: &Value, index: i64, length: i64) -> Result<bool, BuiltinError> {
        let Value::Array(array) = array else { return Ok(false) };
        let index = non_negative("__array_try_clear_range", "index", index)?;
        let length = non_negative("__array_try_clear_range", "length", length)?;
        let a = array.borrow();
        let len = a.len();
        if index > len || length > len - index {
            return Err(BuiltinError::ArgumentOutOfRange(format!(
                "__array_try_clear_range: index {index}, length {length}, array length {len}",
            )));
        }
        a.try_clear_elems(index, length).map_err(|err| BuiltinError::Internal(err.to_string()))
    }

    /// `List<T>.Sort()` / `Array.Sort<T>(T[])` 的基元快路径 — stable-sort
    /// `array[0, count)` natively when every element there is one primitive kind
    /// (int-like / double / char / string), in exactly the order the elements' own
    /// `CompareTo` gives (see `ArrayObject::sort_prims_prefix`). `false` = declined, array
    /// untouched: the caller's script merge sort runs instead. A permutation only moves
    /// references the array already holds; the one new reference a store can produce
    /// (a box, when a MIXED cell had fixed another primitive kind) goes to the write
    /// barrier.
    #[builtin(name = "__array_sort_prims")]
    pub(crate) fn sort_prims(ctx: &VmContext, array: ArrRef, count: i64) -> Result<bool, BuiltinError> {
        let n = usize::try_from(count).map_err(|_| BuiltinError::ArgumentOutOfRange(format!(
            "__array_sort_prims: count must be non-negative, got {count}")))?;
        let sorted = array.borrow().sort_prims_prefix(n);
        let owner = Value::Array(array);
        for b in sorted.iter().flatten() {
            ctx.heap().write_barrier_array_elem(&owner, 0, b);
        }
        Ok(sorted.is_some())
    }

    /// Search built-in equality representations without issuing per-element virtual calls.
    /// -2 leaves custom equality and exceptional ranges to the script loop.
    #[builtin(name = "__array_search_prims")]
    pub(crate) fn search_prims(array: &Value, value: &Value, start: i64, stop: i64, backwards: bool) -> i64 {
        const DECLINED: i64 = -2;
        let Value::Array(array) = array else { return DECLINED };
        let array = array.borrow();
        let (Ok(start), Ok(stop)) = (usize::try_from(start), usize::try_from(stop)) else {
            return DECLINED;
        };
        let mut range = if backwards {
            if start >= array.len() || stop > start { return DECLINED; }
            stop..start + 1
        } else {
            if stop > array.len() || start > stop { return DECLINED; }
            start..stop
        };
        let mode = array.mode();
        let is_string = matches!(mode, crate::object::ArrayMode::Ref | crate::object::ArrayMode::Mixed)
            && elem_tag(&array.element_type()) == "string"
            && matches!(value, Value::Null | Value::Str(_));
        if !(is_string || mode.is_prim() && array.prim_backing_accepts(value)) {
            return DECLINED;
        }
        if is_string {
            return match array.search_string_elems(value, range, backwards) {
                Ok(Some(index)) => index as i64,
                Ok(None) => -1,
                Err(()) => DECLINED,
            };
        }
        let find = |index| (array.get_boxed(index) == *value).then_some(index as i64);
        if backwards { range.rev().find_map(find) } else { range.find_map(find) }.unwrap_or(-1)
    }

    /// `Array.Clone()` — shallow copy of the receiver array. Reference-type elements
    /// are shared (the new array's slots reference the same heap objects). Empty arrays
    /// return another empty array (not the same reference).
    #[builtin(name = "__array_clone", this = "Clone")]
    pub(crate) fn clone(ctx: &VmContext, this: ArrRef) -> Result<Value, BuiltinError> {
        // `deep_copy` allocates a fresh array block with the same bytes (reference
        // elements stay shared: a copied reference word names the same referent).
        let copy = this.borrow().deep_copy(ctx.heap());
        if matches!(copy, Value::Null) {
            return Err(BuiltinError::Exception {
                class: "Std.OutOfMemoryException",
                message: format!(
                    "Array.Clone: failed to allocate clone of length {}",
                    this.borrow().len()
                ),
            });
        }
        Ok(copy)
    }

    fn non_negative(who: &str, what: &str, v: i64) -> Result<usize, BuiltinError> {
        usize::try_from(v).map_err(|_| BuiltinError::ArgumentOutOfRange(format!(
            "{who}: {what} must be non-negative, got {v}")))
    }

    fn index_oob(who: &str, index: i64, arr: &ArrRef) -> BuiltinError {
        BuiltinError::IndexOutOfRange(format!(
            "{who}: index {index} out of bounds (len {})", arr.borrow().len()))
    }
}

#[cfg(test)]
#[path = "array_tests.rs"]
mod array_tests;
