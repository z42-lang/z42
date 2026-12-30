//! `Std.Array` 的无类型 / 批量元素操作：`CopyRange`（`__array_copy`）、`GetValue` 的元素读取、
//! `SetValue` 的值 struct 元素校验，以及批量写入后的写屏障。corelib 只解析参数、把 [`OpError`] 抛给用户。
//!
//! 元素可以是任意模式。值 struct 数组（STRUCT：元素 blob 紧凑打包，引用叶子是 8 B 引用字）
//! 的读不能走 `get_boxed`——它没有堆、装不了箱——所以这里按两侧 backing 选一条路：
//!
//! | 源 → 目的 | 做法 | 类型不符 |
//! |---|---|---|
//! | `T[]` → `T[]`（同一 struct） | 逐元素拷 blob，引用叶子经引用字写原语（同数组按 memmove 方向） | 元素类型不同 → `ArrayTypeMismatchException` |
//! | struct[] → 引用数组（`object[]` / 接口数组） | 逐元素装箱 | 目的元素类型装不下这个 struct → `ArrayTypeMismatchException` |
//! | 引用数组 → struct[] | 先逐元素校验是该 struct 的装箱，再逐元素拆进去 | 数组类型不兼容 → `ArrayTypeMismatchException`；某个元素不是（含 null）→ `InvalidCastException` |
//! | struct[] ↔ 基元数组 | — | `ArrayTypeMismatchException` |
//! | 引用数组窄化或接口转换 | 校验并拷贝同一份值快照 | 类型不兼容或元素不可转换 |
//! | 其余（基元 / 引用之间） | `ArrayObject::copy_elems_from`（同种 PRIM backing 一次切片拷贝，REF → REF 逐字） | 元素种类不符 → `InvalidCastException` |
//!
//! 抛异常时目的数组不动。写入之后对写入区间里**每个引用槽**（REF / MIXED / FROZEN 的元素、struct[] 元素的每个
//! 引用叶子）里的堆引用发 `write_barrier_array_elem`；覆盖前的旧引用由各写入原语交给 SATB。

use crate::zpkg::index::type_names::{builtin_fqn, erased};
use crate::object::ArrRef;
use crate::exec::ops::cast::{
    array_isa_in_registry, array_type_is_registered, bound_param_extra_isa, isa_object, isa_td, is_subclass_or_eq_td,
};
use crate::metadata::dispatch::{has_erased_array_type_argument, prim_isa, primitive_class_name};
use crate::metadata::dispatch::isa::{open_store_matches, type_name_matches, unannotated};
use crate::object::tokens::TypeKeyCell;
use crate::object::{ArrayMode, ArrayObject, ElemType};
use crate::object::Value;
use crate::vm::VmContext;

use super::error::{OpError, OpResult, INVALID_CAST_EXC};

/// `Array.CopyRange(src, si, dst, di, n)`：`src[si..si+n]` → `dst[di..di+n]`，同一数组内重叠按 memmove。
pub(crate) fn copy_range(
    ctx: &VmContext, src: &ArrRef, si: usize, dst: &ArrRef, di: usize, n: usize,
) -> OpResult<()> {
    if n == 0 {
        return Ok(());
    }
    // 同一数组：元素类型必然相同，按 memmove 方向在数组内移动。
    if ArrRef::ptr_eq(src, dst) {
        {
            let a = dst.borrow();
            let len = a.len();
            if n > len || si > len - n || di > len - n {
                return Err(OpError::copy_range_out_of_bounds(len, si, len, di, n));
            }
            a.copy_elems_within(si, di, n);
        }
        crate::object::barrier_array_range(ctx.heap(), dst, di, n);
        return Ok(());
    }
    let (s, d) = (Shape::of(&src.borrow()), Shape::of(&dst.borrow()));
    if n > s.len || n > d.len || si > s.len - n || di > d.len - n {
        return Err(OpError::copy_range_out_of_bounds(s.len, si, d.len, di, n));
    }
    // 类型判定会查类型表（可能触发惰性加载）。数组没有锁（对象模型 R4）：两条线程同时互相拷贝
    // 两个数组只是逐元素竞争，没有取锁顺序问题。
    match plan(ctx, &s, &d)? {
        Plan::Direct => dst.borrow().copy_elems_from(&src.borrow(), si, di, n),
        Plan::Box => box_into(ctx, src, si, dst, di, n)?,
        Plan::Unbox => return copy_checked(ctx, src, si, dst, di, n, |v| check_struct_box(&dst.borrow(), v)),
        Plan::CheckedPrimitive => {
            let array = dst.borrow();
            return copy_checked(ctx, src, si, dst, di, n, |v| check_untyped_store(ctx, &array, v));
        }
        Plan::Checked { open } => {
            let key = TypeKeyCell::new();
            let target = type_name(&d.elem);
            return copy_checked(ctx, src, si, dst, di, n, |v| check_reference(ctx, target, open, v, &key));
        }
    }
    crate::object::barrier_array_range(ctx.heap(), dst, di, n);
    Ok(())
}

/// `Array.GetValue(i)` 的元素：值 struct 数组的元素装箱成一份快照（独立于数组），其余同 `get_boxed`。
/// 调用方已检查下标。
pub(crate) fn elem_get_boxed(ctx: &VmContext, arr: &ArrRef, i: usize) -> OpResult<Value> {
    let (et, elem) = {
        let a = arr.borrow();
        if a.struct_layout_ref().is_some_and(|layout| layout.size == 0) {
            return new_empty_struct(ctx, a.element_type());
        }
        match a.struct_elem(i) {
            None => return Ok(a.get_boxed(i)),
            Some(blob) => (a.element_type(), blob),
        }
    };
    box_struct(ctx, et, &elem.0, &elem.1)
}

/// 无类型写入（`Array.SetValue`）前的校验，不符 → `InvalidCastException`（同 C#），数组不动：
/// 值 struct 数组只收该 struct 的装箱（null 也不行）；基元数组只收同种值（`prim_backing_accepts`，
/// 不拓宽）；引用数组按声明的元素类型校验。
pub(crate) fn check_untyped_store(ctx: &VmContext, arr: &ArrayObject, v: &Value) -> OpResult<()> {
    if arr.struct_layout_ref().is_some() {
        return check_struct_box(arr, v);
    }
    match arr.prim_backing_kind() {
        Some(kind) if !arr.prim_backing_accepts(v) => Err(OpError::array_elem_store_rejected(kind, v)),
        Some(_) => Ok(()),
        None => {
            let elem = arr.element_type();
            if matches!(v, Value::Null) || accepts_any(ctx, &elem) { return Ok(()); }
            check_reference(ctx, type_name(&elem), has_open_arguments(ctx, &elem), v, &TypeKeyCell::new())
        }
    }
}

// ── 拷贝计划 ─────────────────────────────────────────────────────────────────

/// 一侧数组决定拷贝路线的全部信息。
struct Shape {
    len: usize,
    elem: ElemType,
    /// 值 struct 或 union 数组的元素布局。
    strukt: Option<std::sync::Arc<crate::object::StructTypeLayout>>,
    /// 基元 backing 的种类标签（`int[]` …）；引用 / struct backing 为 `None`。
    prim: Option<&'static str>,
}

impl Shape {
    fn of(a: &ArrayObject) -> Self {
        Shape {
            len: a.len(),
            elem: a.element_type(),
            strukt: a.struct_layout(),
            prim: a.prim_backing_kind(),
        }
    }
    fn kind(&self) -> &str {
        self.prim.map(|p| p.trim_end_matches("[]")).unwrap_or(&self.elem)
    }
}

enum Plan { Direct, Box, Unbox, CheckedPrimitive, Checked { open: bool } }

fn plan(ctx: &VmContext, s: &Shape, d: &Shape) -> OpResult<Plan> {
    let mismatch = || OpError::array_type_mismatch(s.kind(), d.kind());
    let is_union = crate::object::value::is_storage_name;
    if s.elem != d.elem && (is_union(&s.elem) || is_union(&d.elem)) {
        return Err(mismatch());
    }
    match (&s.strukt, &d.strukt) {
        (Some(sl), Some(dl)) => {
            if *s.elem != *d.elem { return Err(mismatch()); }
            if sl.size != dl.size || sl.ref_offsets != dl.ref_offsets || sl.union_layout != dl.union_layout
                || sl.embedded_unions != dl.embedded_unions {
                return Err(OpError::internal(format!(
                    "Array.CopyRange: two `{}[]` arrays with different element layouts", &*d.elem)));
            }
            Ok(Plan::Direct)
        }
        (Some(_), None) if d.prim.is_none() && holds_box_of(ctx, &d.elem, &s.elem) => Ok(Plan::Box),
        (None, Some(_)) if s.prim.is_none() && holds_box_of(ctx, &s.elem, &d.elem) => Ok(Plan::Unbox),
        (Some(_), None) | (None, Some(_)) => Err(mismatch()),
        (None, None) if d.prim.is_some() => Ok(if s.prim == d.prim { Plan::Direct } else { Plan::CheckedPrimitive }),
        (None, None) if s.elem == d.elem || accepts_any(ctx, &d.elem) => Ok(Plan::Direct),
        // Open positions cannot prove either an upcast or disjoint classes.
        (None, None) if has_open_arguments(ctx, &d.elem) => Ok(Plan::Checked { open: true }),
        (None, None) if assignable_name(ctx, &s.elem, &d.elem) => Ok(Plan::Direct),
        (None, None) if !has_open_arguments(ctx, &s.elem) && known_class(ctx, &s.elem)
            && known_class(ctx, &d.elem) && !assignable_name(ctx, &d.elem, &s.elem) => Err(mismatch()),
        (None, None) => Ok(Plan::Checked { open: false }),
    }
}

fn type_name(name: &str) -> &str {
    let name = unannotated(name);
    match name {
        "Object" => "Std.Object",
        "Array" => "Std.Array",
        other => builtin_fqn(other).unwrap_or(other),
    }
}

fn accepts_any(ctx: &VmContext, name: &str) -> bool {
    // T accepts anything. T[] still requires an array and Box<T> a Box.
    name.is_empty() || type_name(name) == "Std.Object"
        || (!name.contains(['<', '[']) && has_open_arguments(ctx, name))
}

fn has_open_arguments(ctx: &VmContext, name: &str) -> bool {
    crate::zpkg::index::type_param_markers::has_markers(name)
        || has_erased_array_type_argument(name, &|arg| array_type_is_registered(ctx, ctx.module().map(|module| module.as_ref()), arg))
}

fn known_class(ctx: &VmContext, name: &str) -> bool {
    let name = type_name(name);
    if name.ends_with("[]") || matches!(name, "Std.String" | "Std.Object" | "Std.Array") {
        return true;
    }
    lookup_desc(ctx, erased(name))
        .is_some_and(|td| td.class_flags & crate::zpkg::ir::CLASS_FLAG_INTERFACE == 0)
}

fn lookup_desc(ctx: &VmContext, name: &str) -> Option<std::sync::Arc<crate::object::TypeDesc>> {
    ctx.loader().resolve_type(name)
}

fn assignable_name(ctx: &VmContext, src: &str, dst: &str) -> bool {
    let (src, dst) = (type_name(src), type_name(dst));
    if src == dst || dst == "Std.Object" {
        return true;
    }
    // The general type-test wildcard for erased arguments does not prove a bulk upcast safe.
    if has_open_arguments(ctx, src) {
        return false;
    }
    if let Some(elem) = src.strip_suffix("[]") {
        return array_isa_in_registry(ctx, ctx.module().map(|module| module.as_ref()), elem, dst);
    }
    ctx.module().is_some_and(|m| is_subclass_or_eq_td(ctx, &m.type_registry, src, dst))
}

fn check_reference(ctx: &VmContext, target: &str, open: bool, value: &Value, key: &TypeKeyCell) -> OpResult<()> {
    let module = ctx.module().map(|m| m.as_ref());
    let registered = |name: &str| array_type_is_registered(ctx, module, name);
    let matches = match value {
        Value::Null => true,
        Value::InterfaceRef(view) => view.matches_target(target),
        Value::Array(a) => {
            let elem = a.borrow().element_type();
            array_isa_in_registry(ctx, module, &elem, target)
                || (open && target.strip_suffix("[]").is_some_and(|pattern| type_name_matches(pattern, &elem, &registered)))
        }
        _ if prim_isa(value, target) => true,
        _ => ctx.module().is_some_and(|m| {
            let registry = &m.type_registry;
            match value {
                Value::Object(o) | Value::BoxedStruct(o)
                    if open && target.ends_with('>') && erased(target) == erased(&o.type_desc().name) => {
                    open_store_matches(target, &o.type_desc().name, o.type_args(), &registered)
                }
                Value::Object(o) => isa_object(ctx, registry, o.type_desc(), o.type_args_handle(), target, key),
                Value::BoxedStruct(b) => isa_td(ctx, registry, b.type_desc(), target, key),
                _ => bound_param_extra_isa(ctx, registry, value, target)
                    || primitive_class_name(value).is_some_and(|src| is_subclass_or_eq_td(ctx, registry, src, target)),
            }
        }),
    };
    if matches {
        return Ok(());
    }
    Err(OpError::array_elem_store_rejected(target, value))
}

/// 元素类型为 `holder` 的引用数组能不能装 `strukt` 的装箱：`object` / 未知（Rust 合成的数组、
/// 擦除的型参）/ 该 struct 实现的接口。`string` 与其它已知的类 → 不能。
fn holds_box_of(ctx: &VmContext, holder: &str, strukt: &str) -> bool {
    let holder = unannotated(holder);
    if holder.ends_with("[]") { return false; }
    match holder {
        "" | "object" | "Std.Object" => return true,
        "string" | "Std.String" => return false,
        _ => {}
    }
    let definition = erased(holder);
    if definition != holder && has_open_arguments(ctx, holder) {
        let registered = |name: &str| array_type_is_registered(ctx, ctx.module().map(|m| m.as_ref()), name);
        if type_name_matches(holder, strukt, &registered) { return true; }
        return ctx.module().is_some_and(|m| is_subclass_or_eq_td(ctx, &m.type_registry, strukt, holder));
    }
    let Some(m) = ctx.module() else { return true };
    let known = lookup_desc(ctx, holder).is_some()
        || (definition != holder && lookup_desc(ctx, definition).is_some());
    !known || crate::exec::ops::cast::is_subclass_or_eq_td(ctx, &m.type_registry, strukt, holder)
}

/// 值必须是元素类型 `elem` 的装箱 struct。
fn check_struct_box(array: &ArrayObject, v: &Value) -> OpResult<()> {
    let elem = array.element_type();
    let accepts = if array.struct_layout_ref().is_some_and(|layout| layout.size == 0) {
        array.accepts_empty_struct(v)
    } else {
        matches!(v, Value::BoxedStruct(b) if *b.type_desc().name == *elem)
    };
    if accepts { return Ok(()); }
    Err(OpError::array_elem_store_rejected(&elem, v))
}

/// struct[] → 引用数组：逐元素装箱。
/// 每个盒子一出生就写进目的数组（目的数组在调用方寄存器里，是根）。
fn box_into(
    ctx: &VmContext, src: &ArrRef, si: usize, dst: &ArrRef, di: usize, n: usize,
) -> OpResult<()> {
    for k in 0..n {
        let boxed = elem_get_boxed(ctx, src, si + k)?;
        // 下一个盒子的分配可能触发回收：这一个先发屏障，不等整段写完。
        crate::object::store_array_element(ctx.heap(), dst, di + k, &boxed);
    }
    Ok(())
}

fn copy_checked(
    ctx: &VmContext, src: &ArrRef, si: usize, dst: &ArrRef, di: usize, n: usize,
    check: impl Fn(&Value) -> OpResult<()>,
) -> OpResult<()> {
    let heap = ctx.heap();
    let source = src.borrow();
    let direct_refs = source.mode() == ArrayMode::Ref && dst.borrow().mode() == ArrayMode::Ref;
    let snapshot = if direct_refs {
        source.snapshot_ref_range(heap, si, n)
    } else {
        ArrayObject::alloc_frozen_from(heap, n, |i| source.get_boxed(si + i))
    };
    let Value::Array(values) = snapshot else {
        return Err(OpError::oom("Array.CopyRange snapshot".into()));
    };
    // The snapshot is one GC root even if a checked range contains many references.
    let _root = heap.pin_all([snapshot]);
    for value in values.borrow().iter_boxed() {
        check(&value)?;
    }
    if direct_refs {
        dst.borrow().copy_elems_from(&values.borrow(), 0, di, n);
        crate::object::barrier_array_range(ctx.heap(), dst, di, n);
        return Ok(());
    }
    for (i, value) in values.borrow().iter_boxed().enumerate() {
        crate::object::try_store_array_element(ctx.heap(), dst, di + i, &value)
            .map_err(|e| OpError::throw(INVALID_CAST_EXC, e.to_string()))?;
    }
    Ok(())
}

/// Read an empty array slot as a fresh value, mirroring the object representation
/// used for `new Empty()` without invoking user code.
fn new_empty_struct(ctx: &VmContext, elem: ElemType) -> OpResult<Value> {
    let name: &str = &elem;
    let class = lookup_desc(ctx, name).or_else(|| lookup_desc(ctx, erased(name)))
        .ok_or_else(|| OpError::internal(format!("unknown empty struct type `{name}`")))?;
    let args = if class.name == name {
        class.type_args_handle()
    } else {
        crate::object::TypeArgs::intern(&crate::object::type_args_from_name(name))
    };
    match super::static_defaults::zero_payload_value(ctx, class, args) {
        Value::Null => Err(OpError::oom(format!("an empty struct `{name}`"))),
        v => Ok(v),
    }
}

/// 按数组分配时的类型解析规则装箱，优先使用特化布局。
fn box_struct(ctx: &VmContext, elem: ElemType, bytes: &[u8], refs: &[Value]) -> OpResult<Value> {
    let name: &str = &elem;
    let td = super::array::element_descriptor(ctx, name)
        .ok_or_else(|| anyhow::anyhow!("__box_struct: unknown struct type `{name}`"))?;
    match crate::object::box_struct(ctx.heap(), td, bytes, refs)? {
        Value::Null => Err(OpError::oom(format!("a boxed {name}"))),
        v => Ok(v),
    }
}

#[cfg(test)]
#[path = "array_bulk_tests.rs"]
mod array_bulk_tests;
