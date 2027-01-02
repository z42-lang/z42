//! Payloads for references, pinned native views and closures.

use crate::object::{ArrRef, header::VarGcRef};

/// Identity of a value-struct array element (`arr[index]`). The reachable
/// [`crate::object::Value::StructRefHeap`] payload traces the array and its leaves.
#[derive(Debug, Clone)]
pub struct StructArrayElem {
    pub arr: ArrRef,
    pub index: u32,
}

/// Underlying storage owner of an inline element or sub-struct addressed by [`RefKind::InlineElem`].
#[derive(Debug, Clone)]
pub enum InlineRefOwner {
    /// Frame-arena `Value::StructRef { idx, frame_id }`.
    FrameStruct { idx: u32, frame_id: u32 },
    /// Heap object or boxed struct (`Value::Object` / `Value::BoxedStruct`).
    HeapObject { gc_ref: crate::object::ObjRef, is_boxed_struct: bool },
    /// Stack-allocated object (`Value::StackObject { idx, frame_id }`).
    StackObject { idx: u32, frame_id: u32 },
    /// Element `index` of a `struct[]` (`ArrayMode::Struct`) heap array.
    StructArray { gc_ref: ArrRef, index: u32 },
}

/// The underlying location named by a [`crate::object::Value::Ref`].
#[derive(Debug, Clone)]
pub enum RefKind {
    /// 指向 caller 调用栈第 `frame_idx` 层 frame 的 reg[`slot`]。
    /// `frame_idx` 是 `VmContext.frame_state_at` 列表索引。
    Stack { frame_idx: u32, slot: u32 },
    /// 指向 caller 数组对象的 `idx` 元素。ArrRef 持有数组，让 GC 跟随。
    Array { gc_ref: ArrRef, idx: usize },
    /// 指向 caller 对象的命名字段。
    Field { gc_ref: crate::object::ObjRef, field_name: String },
    /// 指向 `[InlineArray(N)]` 或内联值类型切片的精确字节偏移位置。
    InlineElem {
        owner: InlineRefOwner,
        byte_offset: u32,
        struct_type: Option<std::sync::Arc<str>>,
        leaf_tag: u8,
    },
}

/// Origin of a [`crate::object::Value::PinnedView`]. Recorded for diagnostics; both kinds
/// share the same wire form (raw bytes + length).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinSourceKind {
    Str,
    ArrayU8,
}

/// Out-of-line native view payload: raw pointer, byte length and source kind.
/// `PinPtr` creates it; consumers borrow it through the pinned view value.
#[derive(Debug, Clone)]
pub struct PinnedViewData {
    pub ptr:  u64,
    pub len:  u64,
    pub kind: PinSourceKind,
}

/// Closure payload in the GC variable-length region. It owns no external heap
/// memory and needs no drop glue; [`crate::object::Value::trace_children`] traces
/// its environment array. The target uses the same bound function ID space as
/// [`crate::object::Value::FuncRef`]; reflection resolves the name from that ID.
#[derive(Debug, Clone)]
pub struct ClosureData {
    pub env: ArrRef,
    pub fn_id: crate::object::tokens::FnId,
}

/// Read immutable closure data from a live closure handle. The caller must obtain
/// `vref` from a reachable [`crate::object::Value::Closure`], so the shared borrow
/// remains valid without a lock.
#[inline]
pub fn closure_data_of(vref: &VarGcRef) -> &ClosureData {
    // SAFETY: `vref` names an alive `Closure` block (caller invariant); the payload is exactly
    // one immutable `ClosureData`, valid for the returned borrow.
    unsafe { &*vref.payload_as_ptr::<ClosureData>() }
}

mod interface_ref {
    //! A managed reference to an object through a particular closed interface slot table.

    use crate::gc::Heap;
    use crate::object::{ArrRef, ArrayObject, ElemKind, ElemType, ObjRef, Str, Value};

    /// A source interface and its receiver share an immutable compact `ArrayMode::Ref` GC
    /// allocation: 2 words (`[receiver, source]`, 32 B total) for direct views and 5 words
    /// (`[receiver, source, legacy, target, previous]`, 56 B payload) for projected chains.
    #[derive(Debug, Clone, Copy)]
    pub struct InterfaceRef(ArrRef);

    impl InterfaceRef {
        /// Create a reference with the source interface's exact slot prefix, e.g.
        /// `Demo.ISink<@Demo.Animal>`. The caller owns the interface type check,
        /// keeps both inputs rooted, and publishes the result before the next
        /// safepoint. The allocation must run with collection deferred to that
        /// safepoint. Returns `None` if the backing array cannot be allocated.
        pub fn new(heap: &Heap, receiver: ObjRef, source: Str) -> Option<Self> {
            Self::allocate(heap, &[Value::Object(receiver), Value::Str(source)])
        }

        /// Capture the first source interface even when converting a projected reference again.
        pub(crate) fn project(heap: &Heap, receiver: Value, source: Str, legacy: Str, target: Str)
            -> Option<Self>
        {
            let (receiver, source, legacy, previous) = match receiver {
                Value::InterfaceRef(view) => (view.receiver(), view.source(), view.legacy(), receiver),
                value => (value, source, Value::Str(legacy), Value::Null),
            };
            Self::allocate(heap, &[receiver, Value::Str(source), legacy, Value::Str(target), previous])
        }

        fn allocate(heap: &Heap, values: &[Value]) -> Option<Self> {
            match ArrayObject::alloc_from_iter(
                heap,
                ElemType::empty(),
                ElemKind::Ref,
                values.len(),
                values.iter().copied(),
            ) {
                Value::Array(backing) => Some(Self(backing)),
                _ => None,
            }
        }

        #[inline]
        pub(crate) fn from_backing(backing: ArrRef) -> Self {
            Self(backing)
        }

        pub fn receiver(self) -> Value {
            self.0.borrow().get(0).unwrap_or(Value::Null)
        }

        pub(crate) fn legacy(self) -> Value {
            self.0.borrow().get(2).unwrap_or(Value::Null)
        }

        pub fn matches_target(self, name: &str) -> bool {
            let mut view = self;
            loop {
                let backing = view.0.borrow();
                if matches!(backing.get(3), Some(Value::Str(target)) if target.as_str() == name) {
                    return true;
                }
                match backing.get(4) {
                    Some(Value::InterfaceRef(previous)) => view = previous,
                    _ => return false,
                }
            }
        }

        pub(crate) fn source(self) -> Str {
            let Some(Value::Str(source)) = self.0.borrow().get(1) else {
                unreachable!("interface reference has a source interface")
            };
            source
        }

        pub(crate) fn backing(self) -> ArrRef {
            self.0
        }
    }
}

mod kind {
    use super::super::Value;

    /// 值的用户可读种类名（诊断消息用；**不是** Rust Debug 格式）。
    pub(crate) fn value_kind_name(v: &Value) -> &'static str {
        match v {
            Value::I64(_) => "整数",
            Value::F64(_) => "浮点数",
            Value::Bool(_) => "bool",
            Value::Char(_) => "char",
            Value::Str(_) => "string",
            Value::Null => "null",
            Value::Array(_) => "数组",
            Value::Object(_) | Value::InterfaceRef(_) => "对象",
            Value::BoxedStruct(_) => "装箱值类型",
            _ => "值",
        }
    }
}

pub use interface_ref::InterfaceRef;
pub(crate) use kind::value_kind_name;
