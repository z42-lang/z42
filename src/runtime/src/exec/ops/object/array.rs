//! 数组：分配、元素读写、长度的唯一实现，外加 ref 解引用与 JIT 打包快路用的原语。
//!
//! 数组形态：堆数组 `Array`（变长区里的一块：头 + 元素；REF / MIXED / PRIM / STRUCT / FROZEN，见
//! `object::ArrayObject`）、栈数组 `StackArray`（逃逸分析，经 per-context 栈 arena）。模式在分配时由元素类型定
//! （[`elem_mode`]）。`Null` → `NullReferenceException`；
//! 下标越界（含负数）→ `IndexOutOfRangeException`；长度为负 → `OverflowException`。

use crate::object::{
    default_value_for_tag, ArrayMode, ArrayObject, ElemKind, ElemType, StructArrayElem,
    StructTypeLayout,
};
use crate::object::Value;
use crate::object::ArrRef;
use crate::vm::VmContext;

use super::error::{ArrayOp, OpError, OpResult};

/// 下标检查：`I64` 且落在 `[0, len)` → `usize`；越界（含负数）→ `IndexOutOfRangeException`；
/// 非整数 → 内部错误（编译器保证下标是整数）。
#[inline(always)]
pub(crate) fn checked_index(op: ArrayOp, idx: &Value, len: usize) -> OpResult<usize> {
    match idx {
        Value::I64(n) if (*n as u64) < len as u64 => Ok(*n as usize),
        Value::I64(n) => Err(OpError::index_out_of_range(*n, len)),
        other => Err(OpError::internal(format!(
            "{}: array index must be an integer, got {other:?}", op.opcode()))),
    }
}

#[cold]
fn not_an_array(op: ArrayOp, v: &Value) -> OpError {
    match v {
        Value::Null => OpError::null_array(op),
        other => OpError::internal(format!("{}: expected array, got {other:?}", op.opcode())),
    }
}

/// `ArrayGet`。值 struct 数组（STRUCT）的元素以 `StructRefHeap` 句柄返回（指向数组字节，
/// 支持原地 `arr[i].x`），句柄载荷进 transient arena，`frame_id` 按需取（惰性分配）。
/// 空 struct 没有可寻址字段，读取时直接物化零值。
/// 擦除型参读取的值可以跨帧传输，返回独立装箱快照。
#[inline(always)]
pub fn array_get<F: FnOnce() -> u32>(ctx: &VmContext, arr: &Value, idx: &Value, erased: bool, frame_id: F) -> OpResult<Value> {
    if let Value::Array(rc) = arr {
        let a = rc.borrow();
        let i = checked_index(ArrayOp::Get, idx, a.len())?;
        if a.mode() != ArrayMode::Struct {
            return Ok(a.get_boxed(i));   // 打包基元在这里装回 Value
        }
        if !erased {
            if let Some(layout) = a.inline_union_layout().filter(|layout| layout.size <= 8) {
                let mut bits = [0; 8];
                a.read_inline_union(i, &mut bits[..layout.size], &mut [])?;
                return Ok(Value::I64(i64::from_le_bytes(bits)));
            }
        }
        if erased || a.struct_layout_ref().is_some_and(|layout| layout.size == 0) {
            return super::array_bulk::elem_get_boxed(ctx, rc, i);
        }
        return Ok(struct_elem_handle(ctx, *rc, i, frame_id()));
    }
    array_get_rare(ctx, arr, idx)
}

/// 值 struct 数组元素的 `StructRefHeap` 句柄：载荷进 transient arena，盖上当前帧号。
#[inline(never)]
fn struct_elem_handle(ctx: &VmContext, arr: ArrRef, i: usize, fid: u32) -> Value {
    ctx.exec().alloc_struct_elem(fid, StructArrayElem { arr, index: i as u32 })
}

#[inline(never)]
fn array_get_rare(ctx: &VmContext, arr: &Value, idx: &Value) -> OpResult<Value> {
    match arr {
        Value::StackArray { idx: aidx, frame_id: afid } => {
            ctx.exec().stack_array_get(*aidx, *afid, |len| checked_index(ArrayOp::Get, idx, len))?
        }
        other => Err(not_an_array(ArrayOp::Get, other)),
    }
}

/// `ArraySet`。堆数组写入堆引用时发 `write_barrier_array_elem`（基元不发；写进单元的是盒子时给盒子）；
/// 栈数组不发。
#[inline(always)]
pub fn array_set(ctx: &VmContext, arr: &Value, idx: &Value, v: &Value) -> OpResult<()> {
    if let Value::Array(rc) = arr {
        let i = {
            let a = rc.borrow();
            let i = checked_index(ArrayOp::Set, idx, a.len())?;
            if let Some(layout) = a.inline_union_layout() {
                if matches!(v, Value::Null) {
                    return Ok(a.clear_struct_range(i, 1)?);
                }
                if matches!(v, Value::BoxedStruct(_)) {
                    return Ok(crate::object::try_store_array_element(ctx.heap(), rc, i, v)?);
                }
                write_inline_union(ctx, a, i, v, layout)?;
                if layout.ref_count() != 0 {
                    crate::object::barrier_array_range(ctx.heap(), rc, i, 1);
                }
                return Ok(());
            }
            // Erased default(T) in existing bytecode can be Null for a value struct.
            if matches!(v, Value::Null) && a.mode() == ArrayMode::Struct {
                return Ok(a.clear_struct_range(i, 1)?);
            }
            i
        };
        crate::object::store_array_element(ctx.heap(), rc, i, v);
        return Ok(());
    }
    array_set_rare(ctx, arr, idx, v)
}

#[inline(never)]
fn array_set_rare(ctx: &VmContext, arr: &Value, idx: &Value, v: &Value) -> OpResult<()> {
    match arr {
        Value::StackArray { idx: aidx, frame_id } => {
            ctx.exec().stack_array_set(*aidx, *frame_id, *v, |len| checked_index(ArrayOp::Set, idx, len))?
        }
        other => Err(not_an_array(ArrayOp::Set, other)),
    }
}

/// `ArrayLen`。
#[inline]
pub fn array_len(ctx: &VmContext, arr: &Value) -> OpResult<i64> {
    match arr {
        Value::Array(rc) => Ok(rc.borrow().len() as i64),
        Value::StackArray { idx, frame_id } => {
            Ok(ctx.exec().stack_array_len(*idx, *frame_id)? as i64)
        }
        other => Err(not_an_array(ArrayOp::Len, other)),
    }
}

/// `LoadElemAddr` 的检查：只有堆数组能取元素地址，下标此刻就校验（与读写同一规则）。
pub fn check_elem_addr(arr: &Value, idx: &Value) -> OpResult<(ArrRef, usize)> {
    match arr {
        Value::Array(rc) => {
            let i = checked_index(ArrayOp::Addr, idx, rc.borrow().len())?;
            Ok((*rc, i))
        }
        other => Err(not_an_array(ArrayOp::Addr, other)),
    }
}

/// 经 `ref` 读元素（`RefKind::Array`）。
pub(crate) fn elem_load(ctx: &VmContext, gc: &ArrRef, i: usize) -> OpResult<Value> {
    let a = gc.borrow();
    if i >= a.len() { return Err(OpError::index_out_of_range(i as i64, a.len())); }
    super::array_bulk::elem_get_boxed(ctx, gc, i)
}

/// 经 `ref` 写元素：与 `ArraySet` 同一条写入 + 写屏障规则，并支持把帧内 `StructRef` / `StructRefHeap`
/// 直接写入 `ArrayMode::Struct`（零装箱）或按需装箱写入 `Ref`/`Mixed` 数组。
pub(crate) fn elem_store(ctx: &VmContext, gc: &ArrRef, i: usize, v: &Value) -> OpResult<()> {
    let (len, is_struct) = {
        let a = gc.borrow();
        (a.len(), a.mode() == ArrayMode::Struct)
    };
    if i >= len { return Err(OpError::index_out_of_range(i as i64, len)); }
    if is_struct && matches!(v, Value::StructRef { .. } | Value::StructRefHeap { .. }) {
        let mut stored_refs = smallvec::SmallVec::<[Value; 4]>::new();
        {
            let a = gc.borrow();
            if let Some(layout) = a.inline_union_layout() {
                write_inline_union(ctx, a, i, v, layout)?;
                if layout.ref_count() != 0 {
                    crate::object::barrier_array_range(ctx.heap(), gc, i, 1);
                }
                return Ok(());
            }
            let (bytes, refs) = match v {
                Value::StructRef { idx, frame_id } => ctx.exec().with_struct_slot(*idx, *frame_id, |slot| {
                    (slot.bytes.to_vec(), slot.refs.to_vec())
                })?,
                Value::StructRefHeap { idx, frame_id } => {
                    let (b, r, _, _) = crate::exec::ops::structs::snapshot_struct_view(ctx, *idx, *frame_id)?;
                    (b, r)
                }
                _ => unreachable!(),
            };
            a.write_struct_elem(i, &bytes, &refs, &mut |r| {
                if r.is_heap_ref() { stored_refs.push(*r); }
            })?;
        }
        let owner = Value::Array(*gc);
        for r in &stored_refs {
            ctx.heap().write_barrier_array_elem(&owner, i, r);
        }
        return Ok(());
    }
    let stored = match v {
        Value::StructRef { idx, frame_id } => crate::exec::ops::box_struct_slot(ctx, *idx, *frame_id)?,
        Value::StructRefHeap { idx, frame_id } => {
            let (bytes, refs, _, name) = crate::exec::ops::structs::snapshot_struct_view(ctx, *idx, *frame_id)?;
            super::struct_leaf::box_struct_blob(ctx, &name, &bytes, &refs)?
        }
        _ => *v,
    };
    crate::object::store_array_element(ctx.heap(), gc, i, &stored);
    Ok(())
}

// ── 分配 ─────────────────────────────────────────────────────────────────────

/// `ArrayNew` 的长度：非负 `I64`；负数 → `OverflowException`；非整数 → 内部错误。
#[inline]
pub(crate) fn array_size(len: &Value) -> OpResult<usize> {
    match len {
        Value::I64(n) if *n >= 0 => Ok(*n as usize),
        Value::I64(n) => Err(OpError::negative_array_size(*n)),
        other => Err(OpError::internal(format!("ArrayNew: array size must be an integer, got {other:?}"))),
    }
}

/// Maximum element count routed to `StackArena`'s 16 B/elem `Value` slab for reference/mixed arrays.
pub(crate) const MAX_STACK_ARRAY_LEN: usize = 64;

/// Maximum byte size routed to `StackArena`'s packed primitive byte slab (`prim_slab`).
/// Covers up to `byte[4096]`, `int[1024]`, `long[512]`, `double[512]` with 1–8 B/elem density.
pub(crate) const MAX_STACK_PRIM_ARRAY_BYTES: usize = 4096;

#[inline]
pub(crate) fn stack_array_fits(kind: ElemKind, len: usize) -> bool {
    let mode = ArrayMode::of_kind(kind);
    if mode.is_prim() {
        let width = crate::exec::call::stack_alloc::StackArena::prim_mode_width(mode);
        len.checked_mul(width).is_some_and(|bytes| bytes <= MAX_STACK_PRIM_ARRAY_BYTES)
    } else {
        len <= MAX_STACK_ARRAY_LEN
    }
}

/// `ArrayNew`：`len` 个元素的数组。
///
/// - 元素是有布局的值 struct → STRUCT 堆数组（不走栈分配）。
/// - `tp_prim`：泛型型参在运行期解析成**基元**实参时的（打包种类, 零值）——数组按该宽度打包
///   （M13，`List<int>` 的 backing 每元素 4 B）。方法级型参从当前激活解析。
/// - `bound`：`new T[n]` 在运行期绑定的实参。已绑定的值 struct 使用连续布局；
///   引用和未绑定的型参使用擦除存储。反射报告实际绑定的元素类型。
/// - `stack`：编译器证明不逃逸且运行期允许时给出栈帧号；基元数组 ≤ [`MAX_STACK_PRIM_ARRAY_BYTES`]
///   或引用/混合数组 ≤ [`MAX_STACK_ARRAY_LEN`] 时进栈 arena。
#[allow(clippy::too_many_arguments)]
pub fn array_new<F: FnOnce() -> u32>(
    ctx: &VmContext, len: &Value, elem_tag: u8, element_type: ElemType,
    type_param: bool, tp_prim: Option<TypeParamElem>, bound: Option<ElemType>, stack: Option<F>,
) -> OpResult<Value> {
    let n = array_size(len)?;
    let mut resolved_bound_kind = None;
    if type_param && tp_prim.is_none() {
        if let Some(elem) = bound {
            match elem_mode(ctx, elem, false) {
                ElemMode::Struct(layout) =>
                    return alloc(ArrayObject::alloc_struct(ctx.heap(), elem, n, layout), || format!("struct array[{n}]")),
                ElemMode::Kind(ElemKind::Ref) => resolved_bound_kind = Some(ElemKind::Ref),
                ElemMode::Kind(_) => {}
            }
        }
    }
    let kind = match tp_prim {
        Some(p) => p.kind, // M13+: 基元实参按宽度打包，引用实参按 8B REF 打包
        None => match resolved_bound_kind {
            Some(k) => k,
            None => match elem_mode(ctx, element_type, type_param) {
                ElemMode::Struct(layout) =>
                    return alloc(ArrayObject::alloc_struct(ctx.heap(), element_type, n, layout), || format!("struct array[{n}]")),
                ElemMode::Kind(k) => k,
            },
        },
    };
    let default = tp_prim
        .map(|p| p.zero)
        .unwrap_or_else(|| {
            if matches!(resolved_bound_kind, Some(ElemKind::Ref)) {
                Value::Null
            } else {
                default_value_for_tag(elem_tag)
            }
        });
    if stack_array_fits(kind, n) {
        if let Some(frame_id) = stack {
            return Ok(ctx.exec().alloc_typed_stack_array_filled(
                frame_id(),
                bound.unwrap_or(element_type),
                kind,
                n,
                default,
            ));
        }
    }
    // 默认值直接填进 GC 块，不经 `vec![default; n]` 中转。
    alloc(ArrayObject::alloc_filled(ctx.heap(), bound.unwrap_or(element_type), kind, n, default), || format!("array[{n}]"))
}

/// Bind parameters inside a constructed element name using the current activation.
#[inline]
pub fn array_elem_for_activation<'a>(
    ctx: &VmContext, element: ElemType, method_args: &[std::sync::Arc<str>],
    receiver: impl FnOnce() -> Option<&'a Value>,
) -> ElemType {
    if !element.has_type_param_markers() {
        return element;
    }
    let receiver = receiver();
    // Class-level markers on a heap receiver: the element is a fact of (element, receiver
    // type, receiver arguments), memoised by ids. A method-level marker reads `method_args`,
    // which has no identity, and is substituted every time.
    if !element.has_method_markers() {
        if let Some((id, args)) = match receiver {
            Some(Value::Object(rc)) => Some((rc.type_desc().id, rc.type_args_handle())),
            _ => None,
        } {
            if id.is_resolved() && args.is_concrete() {
                return ctx.type_queries().cached_array_elem(element.as_raw() as usize, id.0, args.id(), || {
                    substituted_elem(ctx, element, method_args, receiver)
                });
            }
        }
    }
    substituted_elem(ctx, element, method_args, receiver)
}

fn substituted_elem(ctx: &VmContext, element: ElemType, method_args: &[std::sync::Arc<str>], receiver: Option<&Value>) -> ElemType {
    let env = crate::exec::type_param_env::TypeParamEnv::new(method_args, receiver);
    ElemType::intern(&env.substituted(ctx, &element))
}

/// `new T[n]`'s element type as bound at run time: the argument's name, interned. `None` when
/// the parameter is not bound here (the array keeps reporting `T`).
pub(crate) fn type_param_bound_elem(arg: Option<&str>) -> Option<ElemType> {
    arg.filter(|a| !a.is_empty() && !crate::zpkg::index::type_param_markers::has_markers(a)).map(ElemType::intern)
}

/// Resolve a class-level array element on a heap or stack receiver.
pub fn class_type_param_array_args(
    ctx: &VmContext, receiver: Option<&Value>, index: usize, owner: Option<&str>,
) -> (Option<TypeParamElem>, Option<ElemType>) {
    let Some(receiver) = receiver else { return (None, None) };
    let own = |object: &crate::object::ScriptObject| (object.type_desc.id, object.type_args_handle());
    let (id, args) = match receiver {
        Value::Object(rc) => own(&rc.borrow()),
        Value::StackObject { idx, frame_id } => match ctx.exec().with_stack_object(*idx, *frame_id, own) {
            Ok(own) => own,
            Err(_) => return (None, None),
        },
        _ => return (None, None),
    };
    // For concrete arguments the bound element is a fact of (receiver type, arguments,
    // owner, index): memoised by ids, leaving the name walk to the first time. The owner
    // rides beside the answer and is compared on a hit, so the key holds no string.
    if id.is_resolved() && args.is_concrete() {
        return ctx.type_queries().cached_type_param_elem(id.0, args.id(), owner, index as u32, || {
            class_type_param_array_args_slow(ctx, receiver, &args, index, owner)
        });
    }
    class_type_param_array_args_slow(ctx, receiver, &args, index, owner)
}

fn class_type_param_array_args_slow(
    ctx: &VmContext, receiver: &Value, args: &crate::object::TypeArgs, index: usize, owner: Option<&str>,
) -> (Option<TypeParamElem>, Option<ElemType>) {
    // The owner's own code issued the ArrayNew: its parameter is one of the receiver's arguments.
    let is_owner = |name: &str| {
        let definition = crate::object::TypeDesc::erased_definition_name(name).unwrap_or(name);
        owner.is_none_or(|owner| definition == owner)
    };
    let own = match receiver {
        Value::Object(rc) => is_owner(&rc.type_desc().name),
        Value::StackObject { idx, frame_id } => {
            ctx.exec().with_stack_object(*idx, *frame_id, |o| is_owner(&o.type_desc.name)).unwrap_or(false)
        }
        _ => false,
    };
    let (tp, bound) = if own {
        type_param_array_args(args.get(index).map(String::as_str), args.elem_kind(index))
    } else {
        // A derived receiver carries its own arguments. Resolve the parameter at the
        // base level whose code issued ArrayNew.
        let arg = crate::exec::type_param_env::class_type_arg(ctx, receiver, index, owner);
        let kind = arg.as_deref().map(ElemKind::of_type_param).unwrap_or(ElemKind::Mixed);
        type_param_array_args(arg.as_deref(), kind)
    };
    if tp.is_some() {
        return (tp, bound);
    }
    if let Some(elem) = bound {
        if matches!(elem_mode(ctx, elem, false), ElemMode::Kind(ElemKind::Ref)) {
            return (Some(TypeParamElem { kind: ElemKind::Ref, zero: Value::Null }), bound);
        }
    }
    (None, bound)
}

/// Resolve a method-level array element from the current activation's arguments.
pub fn method_type_param_array_args(
    args: &[std::sync::Arc<str>], index: usize,
) -> (Option<TypeParamElem>, Option<ElemType>) {
    let Some(name) = args.get(index) else { return (None, None) };
    type_param_array_args(Some(name), ElemKind::of_type_param(name))
}

pub(crate) fn type_param_array_args(arg: Option<&str>, kind: ElemKind) -> (Option<TypeParamElem>, Option<ElemType>) {
    let bound = type_param_bound_elem(arg);
    let elem = if kind == ElemKind::Ref {
        Some(TypeParamElem { kind: ElemKind::Ref, zero: Value::Null })
    } else if kind.is_prim() {
        arg.map(crate::object::default_value_for)
            .filter(|zero| !matches!(zero, Value::Null))
            .map(|zero| TypeParamElem { kind, zero })
    } else {
        None
    };
    (elem, bound)
}

/// `ArrayNewLit`：由 `elems` 构成的数组（blob 值 struct 字面量逐个打包进 STRUCT 数组）。
/// 元素按需从迭代器取，堆数组直接打包进 GC 块，不经中转 `Vec`。
pub fn array_new_lit<F: FnOnce() -> u32>(
    ctx: &VmContext, elems: impl ExactSizeIterator<Item = Value>, element_type: ElemType, stack: Option<F>,
) -> OpResult<Value> {
    let n = elems.len();
    let kind = match elem_mode(ctx, element_type, false) {
        ElemMode::Struct(layout) => {
            let arr = alloc(ArrayObject::alloc_struct(ctx.heap(), element_type, n, layout), || format!("struct array literal[{n}]"))?;
            if let Value::Array(a) = &arr {
                let can_box_union = a.borrow().inline_union_layout().is_some_and(|l| l.ref_count() != 0);
                let mut roots = crate::exec::ops::union_heap::PinnedValues::new(ctx.heap());
                if can_box_union { roots.pin(arr); }
                for (i, v) in elems.enumerate() {
                    pack_struct_elem(ctx, a.borrow(), i, &v)?;
                    if can_box_union { crate::object::barrier_array_range(ctx.heap(), a, i, 1); }
                }
            }
            return Ok(arr);
        }
        ElemMode::Kind(k) => k,
    };
    if stack_array_fits(kind, n) {
        if let Some(frame_id) = stack {
            return Ok(ctx.exec().alloc_typed_stack_array_iter(frame_id(), element_type, kind, elems));
        }
    }
    alloc(ArrayObject::alloc_from_iter(ctx.heap(), element_type, kind, n, elems), || format!("array literal[{n}]"))
}

/// A type parameter resolved to a primitive argument; defined beside the element kinds.
pub use crate::object::TypeParamElem;

/// An allocation's result: `Null` (the heap refused — strict OOM, or a payload past the block
/// limit) → `OutOfMemoryException` naming `what`.
fn alloc(arr: Value, what: impl FnOnce() -> String) -> OpResult<Value> {
    if matches!(arr, Value::Null) { return Err(OpError::oom(what())); }
    Ok(arr)
}

/// 数组的模式：STRUCT（元素布局），或交给构造器的 [`ElemKind`]。
pub(crate) enum ElemMode {
    Struct(std::sync::Arc<StructTypeLayout>),
    Kind(ElemKind),
}

/// Allocation and boxing must agree on the layout of a specialized element.
pub(super) fn element_descriptor(
    ctx: &VmContext, name: &str,
) -> Option<std::sync::Arc<crate::object::TypeDesc>> {
    let loader = ctx.loader();
    loader.resolve_type(name).or_else(|| {
        loader.resolve_type(crate::object::TypeDesc::erased_definition_name(name)?)
    })
}

/// 按元素类型定数组模式——分配时一次定下，之后不变：
///
/// - 名字就能定的（[`ElemKind::of`]）：基元 → PRIM；`string` / `object` / 数组类型 → REF。
/// - 型参元素（`new T[n]`，`type_param`）→ MIXED（擦除的 `T[]`）。**例外（M13）**：分配点已把
///   型参解析成基元实参时（[`TypeParamElem`]），[`array_new`] 跳过这里直接按解析宽度打包，
///   不进本函数。
/// - 其余查类型表：**有有效布局的值 struct** → STRUCT；类 / 接口 / 委托 → REF；enum（值是裸整数）、
///   无有效布局的 struct、查不到的名字 → MIXED（什么都装得下）。
///
/// 泛型类型先按完整实例名查（编译器为特化实例交付的合成描述符），再按擦除基名查；`element_type`
/// 原样传给 backing，反射拿到的是实例化后的元素类型。这次查表本来就在建数组的路上（判 struct）。
pub(crate) fn elem_mode(ctx: &VmContext, element_type: ElemType, type_param: bool) -> ElemMode {
    let kind = element_type.kind();
    if kind != ElemKind::Mixed || type_param {
        return ElemMode::Kind(kind);
    }
    let raw = element_type.as_raw() as usize;
    let queries = ctx.type_queries();
    if let Some(cached) = queries.elem_kind_get(raw) {
        return ElemMode::Kind(cached);
    }
    match queries.cached_elem_mode(raw, || {
        let td = element_descriptor(ctx, &element_type)?;
        if td.is_struct() {
            if let Some(layout) = td.struct_layout() {
                // Zero-width structs still need typed slots and a logical array length.
                if layout.size != 0 || td.is_zero_payload_struct() {
                    return Some(crate::metadata::CachedElemMode::Struct(layout));
                }
            }
            return Some(crate::metadata::CachedElemMode::Kind(ElemKind::Mixed));
        }
        if td.is_enum() {
            return Some(crate::metadata::CachedElemMode::Kind(ElemKind::Mixed));
        }
        Some(crate::metadata::CachedElemMode::Kind(ElemKind::Ref))
    }) {
        Some(crate::metadata::CachedElemMode::Struct(layout)) => ElemMode::Struct(layout),
        Some(crate::metadata::CachedElemMode::Kind(k)) => ElemMode::Kind(k),
        None => ElemMode::Kind(ElemKind::Mixed),
    }
}

/// 把一个 struct 值打包进刚分配的 `struct[]` 的第 `i` 个元素（`new P[]{ p1, p2 }`）。
/// 源是 arena `StructRef` 或装箱 `BoxedStruct`；`Null` = 默认值（元素保持零初始化）。
pub(crate) fn pack_struct_elem(ctx: &VmContext, arr: &ArrayObject, i: usize, v: &Value) -> OpResult<()> {
    if let Some(layout) = arr.inline_union_layout() {
        return write_inline_union(ctx, arr, i, v, layout);
    }
    if arr.struct_layout_ref().is_some_and(|layout| layout.size == 0) && arr.accepts_empty_struct(v) {
        return Ok(());
    }
    let (src_bytes, src_refs): (Vec<u8>, Vec<Value>) = match v {
        Value::BoxedStruct(b) => b.borrow().boxed_blob(),
        Value::StructRef { idx, frame_id } =>
            ctx.exec().with_struct_slot(*idx, *frame_id, |slot| (slot.bytes.to_vec(), slot.refs.to_vec()))?,
        Value::StructRefHeap { idx, frame_id } => {
            let (bytes, refs, _, _) = crate::exec::ops::structs::snapshot_struct_view(ctx, *idx, *frame_id)?;
            (bytes, refs)
        }
        Value::Null => return Ok(()),
        other => return Err(OpError::internal(format!(
            "struct array literal element must be a struct value, got {other:?}"))),
    };
    // A fresh, young array not yet reachable from any register: no barrier owed.
    arr.write_struct_elem(i, &src_bytes, &src_refs, &mut |_| {})?;
    Ok(())
}

fn write_inline_union(ctx: &VmContext, arr: &ArrayObject, index: usize, value: &Value, layout: &StructTypeLayout) -> OpResult<()> {
    crate::exec::ops::union_heap::with_encoded(ctx, value, &arr.element_type(), layout.size,
        layout.union_layout.as_deref(),
        |bytes| arr.write_inline_union_encoded(index, bytes))?;
    Ok(())
}

/// Copy an array element into an existing frame slot.
pub(crate) fn read_union_into(ctx: &VmContext, target: &Value, array: &Value, index: i64) -> OpResult<()> {
    let Value::Array(array) = array else {
        return Err(not_an_array(ArrayOp::Get, array));
    };
    let arr = array.borrow();
    let index = checked_index(ArrayOp::Get, &Value::I64(index), arr.len())?;
    let (slot, frame) = super::struct_leaf::as_struct_ref(target, "inline union array destination")?;
    ctx.exec().with_struct_slot_mut(slot, frame, |target| {
        anyhow::ensure!(target.type_name == arr.element_type().as_str(), "inline union element type mismatch");
        arr.read_inline_union(index, target.bytes, target.refs)
    })??;
    Ok(())
}
