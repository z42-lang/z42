//! Managed `Continuation` heap representation on TLAB / `VarRegion`.
//!
//! A suspended activation frame is stored as a `BlockType::Object` (`ScriptObject`)
//! carrying two GC-traced reference slots (`slot 0 = next`, `slot 1 = values`
//! `ArrayValue`, mutable for pending local copy-out) plus cold non-GC resume metadata in [`NativeData::Continuation`].
//! Linking caller frames (`set_continuation_next`) goes through [`store_field_slot`],
//! preserving generational `REMEMBERED_BIT` and incremental Major SATB barriers.

use crate::gc::Heap;
use crate::object::{
    store_field_slot, synthesize_object_layout, tokens::FnId, ArrayObject, FieldSlot, NativeData,
    ObjRef, TypeDesc, TypeDescCold, Value,
};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc, OnceLock,
};

pub const CONTINUATION_SLOT_NEXT: usize = 0;
pub const CONTINUATION_SLOT_VALUES: usize = 1;

/// Heap-backed struct view captured across an `await` suspension point.
///
/// The backing GC handle (`Value::Array` for `Element`, or the owning object
/// `Value` for `Inline`) lives in the continuation's traced `values` array slot
/// at the same index, keeping it rooted across GC without storing `Value` inside
/// `ContinuationInfo`.
#[derive(Debug, Clone)]
pub enum ResumedStructView {
    Element { index: u32 },
    Inline { offset: u32, descriptor: Arc<TypeDesc> },
}

/// Suspended copy-out destinations. Array/field owners are rooted in the traced
/// values array, never in native metadata. Local slots belong to the direct caller.
#[derive(Debug)]
pub(crate) enum RefTarget {
    Local(u32),
    Element(usize),
    Field(String),
}

/// Non-GC metadata attached to a managed `Continuation` object.
///
/// Holds no [`Value`]s; all GC-managed references live in the object's traced
/// field slots (`next` and `values`).
#[derive(Debug)]
pub struct ContinuationInfo {
    /// True for a leaf yield/park sentinel that has no z42 activation frame to
    /// reconstruct (e.g. `__async_yield` or `WaitSlot` park sentinel).
    pub is_yield_sentinel: bool,
    /// Non-zero when this leaf sentinel parks the unwinding task on `WaitSlot` #`wait_slot_id`.
    pub wait_slot_id: u64,
    /// A live frame retains the defining collectible context even when its
    /// last receiver and all its arguments are dead.
    pub(crate) assembly: crate::object::identity::AssemblyId,
    pub func_id: Option<FnId>,
    pub func_name: Arc<str>,
    pub display_name: Arc<str>,
    pub file: Arc<str>,
    pub line: u32,
    pub column: u32,
    pub resume_block: u32,
    pub resume_instr: u32,
    pub dst_reg: u32,
    pub call_site_offset: u32,
    /// True when the awaited callee returned via `sret`, so the incoming
    /// `BoxedStruct` value must be unboxed into a fresh `struct_arena` slot at
    /// `dst_reg` upon resume.
    pub expects_sret: bool,
    /// `u32::MAX` = `None`; otherwise the `SretReg` index in this frame whose
    /// `StructRef` must be boxed and handed to the waiting caller on `Ret void`.
    return_sret_reg: AtomicU32,
    pub live_regs: Arc<[u16]>,
    pub(crate) writebacks: Box<[(u32, RefTarget)]>,
    pub(crate) writable_locals: bool,
    struct_bits: u64,
    struct_flags_overflow: Option<Box<[bool]>>,
    pub struct_views: Option<Box<[Option<ResumedStructView>]>>,
    method_type_args: Option<Arc<[Arc<str>]>>,
    /// Deferred `.zsym` sidecar handle + function slot, resolved only if a stack trace is captured.
    pub(crate) lazy_debug: Option<(Arc<crate::zpkg::reader::LazySidecar>, u32)>,
}

// Only immutable type names are cached. Bound retention to one ordinary instantiation
// per carrier, and never pay a TLS lookup or reference count on non-generic calls.
fn shared_method_args(args: &[Arc<str>]) -> Option<Arc<[Arc<str>]>> {
    if args.is_empty() { return None; }
    if args.len() > 16 || args.iter().any(|s| s.len() > 256) {
        return Some(Arc::from(args));
    }
    thread_local! {
        static LAST: std::cell::RefCell<Option<Arc<[Arc<str>]>>> = const { std::cell::RefCell::new(None) };
    }
    LAST.with_borrow_mut(|last| {
        if last.as_deref() != Some(args) {
            *last = Some(Arc::from(args));
        }
        last.clone()
    })
}

fn static_yield_name() -> Arc<str> {
    static NAME: OnceLock<Arc<str>> = OnceLock::new();
    Arc::clone(NAME.get_or_init(|| Arc::from("$async_yield")))
}

fn static_empty_str() -> Arc<str> {
    static EMPTY: OnceLock<Arc<str>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from("")))
}

fn static_empty_u16s() -> Arc<[u16]> {
    static EMPTY: OnceLock<Arc<[u16]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

#[cfg_attr(not(feature = "interp"), allow(dead_code))]
impl ContinuationInfo {
    #[allow(clippy::too_many_arguments)]
    pub fn new_frame(
        func_id: Option<FnId>,
        func_name: Arc<str>,
        resume_block: u32,
        resume_instr: u32,
        dst_reg: u32,
        call_site_offset: u32,
        expects_sret: bool,
        return_sret_reg: Option<u32>,
        live_regs: Arc<[u16]>,
        struct_bits: u64,
        struct_flags_overflow: Option<Box<[bool]>>,
        method_type_args: &[Arc<str>],
    ) -> Self {
        let display_name = Arc::clone(&func_name);
        Self {
            is_yield_sentinel: false,
            assembly: crate::object::identity::AssemblyId::ROOT,
            wait_slot_id: 0,
            func_id,
            func_name,
            display_name,
            file: static_empty_str(),
            line: 0,
            column: 0,
            resume_block,
            resume_instr,
            dst_reg,
            call_site_offset,
            expects_sret,
            return_sret_reg: AtomicU32::new(return_sret_reg.unwrap_or(u32::MAX)),
            live_regs,
            struct_bits,
            struct_flags_overflow,
            struct_views: None,
            writebacks: Box::default(),
            writable_locals: false,
            method_type_args: shared_method_args(method_type_args),
            lazy_debug: None,
        }
    }

    #[inline]
    pub fn method_type_args(&self) -> &[Arc<str>] {
        self.method_type_args.as_deref().unwrap_or_default()
    }

    #[inline]
    pub fn with_struct_views(
        mut self,
        views: Option<Box<[Option<ResumedStructView>]>>,
    ) -> Self {
        self.struct_views = views;
        self
    }

    #[inline]
    pub fn has_struct_regs(&self) -> bool {
        self.struct_bits != 0 || self.struct_flags_overflow.is_some()
    }

    #[inline]
    pub fn is_struct_reg(&self, idx: usize) -> bool {
        if idx < 64 {
            (self.struct_bits & (1u64 << idx)) != 0
        } else {
            self.struct_flags_overflow
                .as_ref()
                .and_then(|s| s.get(idx - 64).copied())
                .unwrap_or(false)
        }
    }

    #[inline]
    pub fn struct_view(&self, idx: usize) -> Option<&ResumedStructView> {
        self.struct_views.as_deref()?.get(idx)?.as_ref()
    }

    pub fn yield_sentinel() -> Self {
        Self::park_sentinel(0)
    }

    /// Shared immutable `Arc<ContinuationMeta>` for plain cooperative `Task.Yield()` (`wait_slot_id == 0`).
    #[inline]
    pub fn yield_sentinel_arc() -> Arc<Self> {
        static YIELD: OnceLock<Arc<ContinuationInfo>> = OnceLock::new();
        Arc::clone(YIELD.get_or_init(|| Arc::new(Self::park_sentinel(0))))
    }

    pub fn park_sentinel(wait_slot_id: u64) -> Self {
        let name = static_yield_name();
        Self {
            is_yield_sentinel: true,
            assembly: crate::object::identity::AssemblyId::ROOT,
            wait_slot_id,
            func_id: None,
            func_name: Arc::clone(&name),
            display_name: name,
            file: static_empty_str(),
            line: 0,
            column: 0,
            resume_block: 0,
            resume_instr: 0,
            dst_reg: u32::MAX,
            call_site_offset: u32::MAX,
            expects_sret: false,
            return_sret_reg: AtomicU32::new(u32::MAX),
            live_regs: static_empty_u16s(),
            struct_bits: 0,
            struct_flags_overflow: None,
            struct_views: None,
            writebacks: Box::default(),
            writable_locals: false,
            method_type_args: None,
            lazy_debug: None,
        }
    }

    #[inline]
    pub fn with_location(
        mut self,
        display_name: Arc<str>,
        file: Arc<str>,
        line: u32,
        column: u32,
    ) -> Self {
        self.display_name = display_name;
        self.file = file;
        self.line = line;
        self.column = column;
        self
    }

    #[inline]
    pub fn return_sret_reg(&self) -> Option<u32> {
        let r = self.return_sret_reg.load(Ordering::Relaxed);
        (r != u32::MAX).then_some(r)
    }

    #[inline]
    pub fn set_return_sret_reg(&self, reg: u32) {
        self.return_sret_reg.store(reg, Ordering::Relaxed);
    }
}

pub fn continuation_type_desc() -> Arc<TypeDesc> {
    static TD: OnceLock<Arc<TypeDesc>> = OnceLock::new();
    Arc::clone(TD.get_or_init(|| {
        let fields = vec![
            FieldSlot { name: "next".into(), type_tag: "object".into(), visibility: 1 },
            FieldSlot { name: "values".into(), type_tag: "object".into(), visibility: 1 },
        ];
        let layout = Arc::new(synthesize_object_layout(&fields));
        let field_index = fields
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.to_string(), i))
            .collect();
        Arc::new(TypeDesc {
            class_flags: 0,
            visibility: 1,
            name: "$Continuation".into(),
            base_name: None,
            fields,
            field_index,
            vtable: Vec::new(),
            owner_assembly: Default::default(), vtable_index: Default::default(),
            cold: Some(Box::new(TypeDescCold {
                composed_object_layout: Some(layout),
                ..Default::default()
            })),
            id: crate::object::tokens::TypeId::UNRESOLVED,
        })
    }))
}

/// Allocate a managed `Continuation` object on `heap`, rooting intermediate
/// allocations (`ArrayValue`) across the object header allocation.
#[cfg(test)]
pub fn alloc_continuation(heap: &Heap, meta: Arc<ContinuationInfo>, live_values: &[Value]) -> Value {
    if live_values.is_empty() {
        return heap.alloc_native_object_with_slots(
            continuation_type_desc(),
            &[Value::Null, Value::Null],
            NativeData::Continuation(meta),
        );
    }
    // A child writing a ref local needs a barriered, mutable backing slot.
    let values_arr = if meta.writable_locals {
        ArrayObject::alloc_untyped(heap, live_values.to_vec())
    } else {
        ArrayObject::alloc_frozen(heap, live_values)
    };
    let pinned_arr = values_arr.is_heap_ref().then(|| heap.pin_root(values_arr));
    let cont = heap.alloc_native_object_with_slots(
        continuation_type_desc(),
        &[Value::Null, values_arr],
        NativeData::Continuation(meta),
    );
    if let Some(pin) = pinned_arr {
        heap.unpin_root(pin);
    }
    cont
}

/// Allocate a managed `Continuation` object on `heap`, invoking `root` to keep the
/// intermediate `values` array rooted across the object header allocation.
pub(crate) fn alloc_continuation_rooted<R>(
    heap: &Heap,
    meta: Arc<ContinuationInfo>,
    live_values: &[Value],
    root: impl FnOnce(Value) -> R,
) -> Value {
    if live_values.is_empty() {
        return heap.alloc_native_object_with_slots(
            continuation_type_desc(),
            &[Value::Null, Value::Null],
            NativeData::Continuation(meta),
        );
    }
    let values_arr = if meta.writable_locals {
        ArrayObject::alloc_untyped(heap, live_values.to_vec())
    } else {
        ArrayObject::alloc_frozen(heap, live_values)
    };
    let _guard = values_arr.is_heap_ref().then(|| root(values_arr));
    heap.alloc_native_object_with_slots(
        continuation_type_desc(),
        &[Value::Null, values_arr],
        NativeData::Continuation(meta),
    )
}

#[inline]
pub fn continuation_meta(obj: &ObjRef) -> Option<Arc<ContinuationInfo>> {
    match obj.borrow().native() {
        NativeData::Continuation(meta) => Some(Arc::clone(meta)),
        _ => None,
    }
}

#[inline]
pub(crate) fn continuation_values(obj: &ObjRef) -> Option<crate::object::ArrRef> {
    match obj.borrow().field_value(CONTINUATION_SLOT_VALUES) {
        Value::Array(arr) => Some(arr),
        _ => None,
    }
}

#[inline]
pub fn continuation_next(obj: &ObjRef) -> Option<ObjRef> {
    match obj.borrow().field_value(CONTINUATION_SLOT_NEXT) {
        Value::Object(next) => Some(next),
        _ => None,
    }
}

#[inline]
pub fn set_continuation_next(heap: &Heap, obj: &ObjRef, next: Option<ObjRef>) {
    let val = next.map_or(Value::Null, Value::Object);
    let _ = store_field_slot(heap, obj, CONTINUATION_SLOT_NEXT, &val);
}

#[inline]
pub fn for_each_continuation_live_value(
    obj: &ObjRef,
    mut f: impl FnMut(usize, Value) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if let Value::Array(arr) = obj.borrow().field_value(CONTINUATION_SLOT_VALUES) {
        for (i, val) in arr.borrow().iter_boxed().enumerate() {
            f(i, val)?;
        }
    }
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn continuation_live_values(obj: &ObjRef) -> Vec<Value> {
    match obj.borrow().field_value(CONTINUATION_SLOT_VALUES) {
        Value::Array(arr) => arr.borrow().iter_boxed().collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
#[path = "continuation_tests.rs"]
mod continuation_tests;
