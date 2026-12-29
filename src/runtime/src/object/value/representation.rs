//! The runtime value representation and value operations.

#![allow(unused_imports)]
use crate::object::*;
use std::sync::Arc;
use crate::object::ArrRef;
use crate::object::header::{BlockType, VarGcRef};

#[derive(Debug, Clone, Copy)]
#[repr(C, u8)]
pub enum Value {
    I64(i64)        = 0,
    F64(f64)        = 1,
    Bool(bool)      = 2,
    Char(char)      = 3,
    /// Immutable string primitive.  `s.Length` → virtual field dispatch in FieldGet.
    ///
    /// review.md C1+C3 : `Arc<str>` instead of `String`. Saves
    /// 8 B/instance (Arc<str> = 16 B vs String = 24 B; no `cap` word) AND
    /// turns clone from O(n) byte copy into O(1) atomic refcount — the
    /// hot-path win for string-heavy interp / format / concat loops.
    /// Arc not Rc because `Value: Send + Sync` (see
    /// `gc/heap_tests/send_sync.rs::assert_send_sync::<Value>()`).
    Str(Str)                    = 4,
    Null                        = 5,
    /// Heap-allocated fixed-length array with reference semantics. Object model R9: an
    /// [`ArrRef`](crate::object::ArrRef) — one variable-length GC block holding the 16 B header (its
    /// kind word the array's descriptor: element type, mode) and the elements.
    Array(ArrRef)      = 6,
    /// Heap-allocated managed class instance with reference semantics.
    /// Object model R6: an [`ObjRef`](crate::object::ObjRef) — one variable-length GC block holding
    /// the object header and its field cells.
    Object(crate::object::ObjRef) = 7,
    /// Spec C4 — borrowed view of a `String` / `Array<u8>` for native FFI.
    /// Created by `PinPtr`, released by `UnpinPtr`. The `ptr` is an
    /// untyped raw address — consumers must know the source `kind` to
    /// interpret it. Field access (`.ptr` / `.len`) goes through the
    /// regular `FieldGet` instruction.
    ///
    /// review.md C1 step 1 : payload boxed to shrink the
    /// inline `Value` size — `PinnedView` is created on the rare
    /// `PinPtr` opcode and immediately consumed by the next native
    /// call, so the heap-alloc cost is dominated by the FFI it enables.
    /// make-value-copy: 8B handle into `VmContext.exec.transient_arena` (payload `PinnedViewData`).
    PinnedView { idx: u32, frame_id: u32 } = 8,
    /// Function reference value: a no-capture lambda or a method group bound to a free
    /// function (`LoadFn`). `CallIndirect` dispatches to the function it names.
    ///
    /// P1-2 PR 8 : the payload is the target's [`FnId`](crate::object::tokens::FnId),
    /// bound once when the value is created (`LoadFn` — the per-site token makes later
    /// executions of the same site a single load), instead of the function's name as a GC
    /// string resolved again by every `CallIndirect`. The id lives in the space `Call`
    /// tokens use (`metadata::dispatch::functions::fn_by_id`): in every production run the VM's
    /// `FuncTable` id (entry functions `0..n`, lazily loaded ones after); against a module
    /// that is not the `FuncTable`'s entry module (unit tests on a bare `VmContext`), only
    /// that module's indices. Not a heap reference — no GC edge, no write barrier. Equal
    /// ids ⇔ the same function, so delegate equality is id equality; the name for
    /// reflection / display comes from the `Function` the id names.
    FuncRef(crate::object::tokens::FnId) = 9,
    /// L3 capturing closure value: pairs a heap-allocated env (Vec<Value>)
    /// with the lifted function's id (P1-2 PR 8: [`ClosureData::fn_id`], bound at `MkClos`;
    /// previously its qualified name). CallIndirect on a Closure
    /// passes `env` as the callee's first implicit parameter and copies user
    /// args after it. See docs/internals/src/runtime/escape-analysis.md + impl-closure-l3-core.
    ///
    /// review.md C1 chunk 5 : payload boxed (the last and
    /// biggest cold-path variant — 40 B inline = ArrRef(16 B) + String(24 B)).
    /// Boxing drops Value enum to ~24 B; capturing closures pay one heap
    /// alloc per `MkClos` but that's dwarfed by the env's own GC alloc.
    ///
    /// unify-gc-heap PR-2 : `VarGcRef` (8B) instead of `Box<ClosureData>`. The
    /// `ClosureData` now lives in the GC variable-length region (`region_var`) — a single GC
    /// heap instead of a `Box` outside GC. `ClosureData` is immutable after creation, so the
    /// block needs no per-entry lock; access is a lock-free `&ClosureData` (kept alive by
    /// reachability, like `ArrRef`). Cloning a closure `Value` now shares the same heap closure
    /// (handle copy) instead of deep-cloning the box. See `Value::closure_data`.
    Closure(VarGcRef) = 10,
    // discriminant 11 retired (runtime-audit D6): `StackClosure` — the
    // frame-arena closure form for `MkClos` with its stack-alloc byte set — is gone.
    // z42c never set that byte (its escape analysis covers objects / arrays only), so
    // every closure is a heap `Closure`. 11 stays unused (no renumbering of 12+).
    /// Spec impl-ref-out-in-runtime: `ref` / `out` / `in` 参数运行时表达。
    /// 持有该 Value 的寄存器在 frame.get/set 时被透明 deref（单点 dispatch，
    /// 见 `interp/frame/mod.rs::Frame::get`）。引用永远不离开调用栈帧（前置 spec
    /// design Decision 9 + R1），因此 Stack kind 的 frame_idx 不会 stale。
    ///
    /// review.md C1 chunk 4 : payload boxed because RefKind
    /// is 32 B (Field variant) — biggest cold-path payload after
    /// Closure. Refs only live in registers for a single call's
    /// duration, so the box alloc is a tiny fraction of the call cost.
    /// make-value-copy: 8B handle into `VmContext.exec.transient_arena` (payload `RefKind`).
    Ref { idx: u32, frame_id: u32 } = 12,
    // discriminant 13 retired by unify Phase 2 R3（装箱统一）：基元装箱不再走
    // `Value::Boxed(Box<BoxedPrim>)`——整数标量装进堆 `ScriptObject` 的 `struct_bytes` 并以
    // `Value::BoxedStruct` 承载（与 struct 装箱同一模型 + 引用身份）。判别号 13 留空（14-18 号不
    // 重编，`#[repr(C,u8)]` 显式判别 + JIT 原始布局不受影响）。
    /// add-escape-analysis-stack-alloc: 逃逸分析证明不逃逸的对象，interp 在**每线程
    /// context 的栈 arena**（`VmContext::stack_obj_arena`）里分配，绕过 GC、随创建帧
    /// 退出 LIFO 截断释放。句柄（非堆指针）：
    ///   * `idx` — arena 内条目下标（`ctx.stack_obj_arena[idx]`，任何帧都能直取——ctor
    ///     子帧因此天然可解 `this`，无需跨帧机制）。
    ///   * `frame_id` — 创建帧的单调 id（诊断）：解引用时校验 arena 槽的 frame_id 与之
    ///     相符 + idx 在界内，不符/越界 = 逃逸分析误判、栈句柄活过创建帧 → 明确报错
    ///     （而非静默 use-after-free）。帧退出 truncate 后槽被后续帧复用 → frame_id 不符即抓。
    /// JIT 从不产生本变体（D2：JIT 忽略 stack_alloc、照常堆分配），故 JIT 值路径永不遇到。
    StackObject { idx: u32, frame_id: u32 } = 14,
    /// add-escape-analysis-stack-alloc: 不逃逸数组的栈 arena 句柄（`VmContext::stack_arr_arena`）。
    /// 语义同 `StackObject`。
    StackArray { idx: u32, frame_id: u32 } = 15,
    /// add-struct-value-semantics Phase A: blob 值类型（多字段 struct）句柄。`idx` 索引 per-context
    /// 执行层字节 arena 里的 blob 条目；`frame_id` = 创建帧单调 id（staleness
    /// guard，同 `StackObject`）。未装箱 struct 值以此句柄在寄存器间流转；字节 blob 存 arena。
    /// blob 内引用叶子由 arena 的 root scanner 按 TypeDesc 引用位图扫描（trace_children 视为叶子，
    /// 避免双计）。
    StructRef { idx: u32, frame_id: u32 } = 16,
    /// add-struct-object-boxing (PR2a): 装箱的 blob 值 struct。`object o = someStruct` 擦除到
    /// `object`/接口时，把帧作用域 arena blob **拷进堆稳定表示**（脱离帧生命周期，修裸拷 `StructRef`
    /// 句柄逃逸帧的 use-after-free）。载荷拥有 `bytes`（基元叶子字节快照）+ `refs`（引用叶子作真 Value
    /// → GC 扫描 + 内存安全，镜像 `struct_arena::StructSlot` 去掉 `frame_id`）+ `type_name`（供
    /// `GetType`/`is`/`as`）。装箱经 `__box_struct` builtin（复用 Builtin opcode，无格式 bump）；`(P)o`
    /// 拆箱把 blob 拷回当前帧 arena `StructRef`。unboxed struct 仍无 vtable——对象协议由本变体的 VM 分支
    /// （身份）+ 编译器合成值方法（Equals 等，PR2b）承载。
    ///
    /// **add-boxed-struct-identity (P4b, 路 B2)**: 装箱 = 一个 struct 类型的共享 `ScriptObject`
    /// （`type_desc.is_struct()`，struct blob 存进对象的 `struct_bytes`/`struct_refs`，`slots` 空）。
    /// 载荷从值语义 `Box<BoxedStructData>` 改为**共享堆句柄** `crate::object::ObjRef` → 对齐 C# 引用身份
    /// （`object b = a` 别名同盒、反射 `SetValue` 写穿、传参改盒可见）。复用对象块 + 全部 GC 机制
    /// （GC 里与 `Value::Object` 同路标记/追踪；仅 is/as/GetType/vcall/Equals 保持 boxed 值类型特判）。
    BoxedStruct(crate::object::ObjRef) = 17,
    /// A frame-scoped view of a struct array element or inline class field.
    /// The transient arena keeps the backing storage reachable.
    StructRefHeap { idx: u32, frame_id: u32 } = 18,
    /// Receiver and exact source interface for an interface conversion.
    InterfaceRef(InterfaceRef) = 19,
}

// unify-object-byte-layout PR-5 : `Value` is the interpreter's
// register-file cell and the JIT strides its register file by
// `size_of::<Value>()` (`jit/translate.rs` `VALUE_STRIDE`/`STRIDE`), so its
// size is an ABI contract, not an incidental detail. After PR-3 (ArrRef 8 B) +
// PR-4 (Str 8 B) + this PR (FuncRef → Str 8 B; P1-2 PR 8: FnId 4 B), every payload is ≤ 8 B, so
// `#[repr(C, u8)]` gives tag(1 B, padded to 8) + 8 B payload = 16 B. This
// assert fails to compile the moment a payload grows past 8 B (e.g. a new
// fat-pointer / two-word variant), forcing it to be boxed before it can
// silently grow the register file / JIT stride back to 24 B.
const _: () = assert!(std::mem::size_of::<Value>() == 16);
impl Value {
    /// Recover the receiver for operations that do not use the projected interface slot.
    pub(crate) fn unproject_interface(self) -> Self {
        match self {
            Self::InterfaceRef(view) => view.receiver(),
            value => value,
        }
    }

    /// interp-typed-superinstr : read the `I64` payload **without**
    /// a discriminant check. The interpreter's typed super-instructions call
    /// this only when the compiler-emitted `reg_types[r] == IrType::I64` — the
    /// **same invariant** the JIT's raw-slot arithmetic already trusts
    /// (`jit::translate::is_i64_typed`). `debug_assert` catches an invariant
    /// violation in debug builds; in release the `unreachable_unchecked` lets
    /// LLVM drop the tag branch entirely.
    ///
    /// # Safety
    /// Undefined behavior if `self` is not `Value::I64`. Callers must have
    /// verified the register's static type is `I64` (via `reg_types`).
    #[inline(always)]
    pub unsafe fn as_i64_unchecked(&self) -> i64 {
        match self {
            Value::I64(x) => *x,
            // reg_types guaranteed I64; any other variant is a compiler bug.
            _ => {
                debug_assert!(false, "as_i64_unchecked on non-I64: {self:?}");
                std::hint::unreachable_unchecked()
            }
        }
    }

    /// interp-typed-superinstr : read the `Bool` payload without a
    /// discriminant check. See [`Value::as_i64_unchecked`] for the safety
    /// contract (here the invariant is `reg_types[r] == IrType::Bool`).
    ///
    /// # Safety
    /// Undefined behavior if `self` is not `Value::Bool`.
    #[inline(always)]
    pub unsafe fn as_bool_unchecked(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            _ => {
                debug_assert!(false, "as_bool_unchecked on non-Bool: {self:?}");
                std::hint::unreachable_unchecked()
            }
        }
    }

    /// **add-write-barriers **: returns `true` iff writing
    /// this value into a heap slot must dispatch a GC write barrier.
    /// Heap-ref variants: `Object` / `Array` / `Closure` (Closure.env is a
    /// `ArrRef`) / `Ref` with `RefKind::Array` or `RefKind::Field`
    /// (the inner `gc_ref` is a real heap edge). All primitives, plus
    /// `FuncRef` (a `FnId`, P1-2 PR 8) / `PinnedView` (raw ptr) /
    /// `Ref::Stack` (stack location)
    /// return `false` — none of them create a strong heap → heap edge
    /// that card-marking or SATB collectors would care about.
    ///
    /// Mirrors the variant selection of [`Value::trace_children`] —
    /// `is_heap_ref` is the predicate, `trace_children` is the traversal.
    /// unify-gc-heap PR-2: access the [`ClosureData`] behind a `Value::Closure`. Returns
    /// `None` for non-closures. The `ClosureData` lives in the GC `region_var`; the block is
    /// alive as long as this closure `Value` is reachable, so the borrow is sound (same
    /// reachability model as `ArrRef`). `ClosureData` is immutable after creation → no lock.
    #[inline]
    pub fn closure_data(&self) -> Option<&ClosureData> {
        match self {
            // SAFETY: a live `Value::Closure` names an alive `Closure` block (reachability);
            // the payload is exactly one immutable `ClosureData`, valid for `&self`'s borrow.
            Value::Closure(vref) => Some(unsafe { &*vref.payload_as_ptr::<ClosureData>() }),
            _ => None,
        }
    }

    /// P1-2 PR 8: the bound target of a callable value — a `FuncRef`'s id or a closure's
    /// `fn_id` (same id space, see [`Value::FuncRef`]); `None` for anything else.
    #[inline]
    pub fn callable_id(&self) -> Option<crate::object::tokens::FnId> {
        match self {
            Value::FuncRef(id) => Some(*id),
            Value::Closure(_) => self.closure_data().map(|d| d.fn_id),
            _ => None,
        }
    }

    /// The GC block this value owns, if any: an object's or a boxed struct's, an array's, the
    /// backing array of an interface reference, a closure's own block, a string's. `None` for
    /// primitives and for handles into frame arenas (`Ref`, `StructRef`, stack objects): those
    /// are roots by themselves and mark nothing. Every mark, age and barrier decision in the GC
    /// goes through here, so the set of block-owning values is spelled out once.
    #[inline]
    pub fn gc_block(&self) -> Option<crate::object::VarGcRef> {
        match self {
            Value::Object(gc) | Value::BoxedStruct(gc) => Some(gc.var_ref()),
            Value::Array(gc) => Some(gc.var_ref()),
            Value::InterfaceRef(view) => Some(view.backing().var_ref()),
            Value::Closure(block) => Some(*block),
            Value::Str(s) => Some(s.var_ref()),
            _ => None,
        }
    }

    #[inline]
    pub fn is_heap_ref(&self) -> bool {
        match self {
            Value::Object(_) | Value::Array(_) | Value::Closure(_) | Value::InterfaceRef(_) => true,
            // unify-gc-heap PR-4: strings are GC blocks now — storing one into a heap
            // slot (object ref field / array element / struct ref leaf) is a heap edge
            // that needs a write barrier (generational card),
            // so the string block is found + kept marked. (`FuncRef` holds a `FnId` since
            // P1-2 PR 8 — not a heap edge.)
            Value::Str(_) => true,
            // add-boxed-struct-identity (P4b, 路 B2): 装箱 struct 现是共享 `ScriptObject` 句柄 →
            // 与 `Value::Object` 同为强堆边（存进堆槽需写屏障）。
            Value::BoxedStruct(_) => true,
            // make-value-copy: `Ref` / `StructRefHeap` are now transient-arena handles
            // (like `StructRef` / `StackObject`) — their payload's GcRefs are kept marked
            // by the arena root scan, and the handles never escape the creating frame into
            // a heap slot, so no write barrier is needed here → fall through to `false`.
            _ => false,
        }
    }

    /// **add-mark-sweep-collector P1 ** / **unify-gc-heap PR-5**: visit every
    /// direct GC-reference child `Value` reachable from `self`. **Single source** for both
    /// the GC mark phase and read-only graph enumeration (heapsnapshot / retention query) —
    /// they differ in one place, gated by `marking`:
    ///
    /// - **`marking = Some(_)`** (mark phase, from `heap`'s mark loop): surfaces a closure's
    ///   env array (`Value::Array`) as a child so the mark loop marks it too.
    /// - **`marking = None`** (enumeration, via `Heap::scan_object_refs`, and the
    ///   generational inspections): descends **directly** into a closure's captured refs (the
    ///   env is internal, not surfaced as a graph node).
    ///
    /// Primitives / stack-arena handles / struct-blob refs yield no children (their storage
    /// is scanned directly by the external root scanner, so walking here would double-count).
    /// [`Value::is_heap_ref`] is the matching predicate; this is the traversal.
    #[inline]
    pub(crate) fn visit_gc_children(&self, marking: Option<crate::object::header::marks::MarkKind>, visit: &mut dyn FnMut(&Value)) {
        match self {
            Value::Object(rc) => {
                // Every 8 B reference word plus the type-parameter cells' tag words.
                rc.borrow().visit_refs(visit);
            }
            // Object model R9: an array is one block — its elements are its children (every
            // mode: REF words, MIXED cells, struct[] leaves, FROZEN values).
            Value::Array(rc) => rc.borrow().visit_refs(visit),
            Value::InterfaceRef(view) => view.backing().borrow().visit_refs(visit),
            Value::Closure(vref) => {
                // unify-gc-heap PR-2/PR-5: the closure's `ClosureData` is a GC block in region_var.
                // SAFETY: a reachable closure names an alive block; payload is one ClosureData.
                let data = unsafe { &*vref.payload_as_ptr::<ClosureData>() };
                if marking.is_some() {
                    // Push the env array (so the mark loop marks its block and traces its
                    // elements). The target is a `FnId` (P1-2 PR 8), not a GC edge.
                    visit(&Value::Array(data.env));
                } else {
                    // Enumeration: descend into the captured refs directly — the env is the
                    // closure's internal, not a distinct graph node.
                    data.env.borrow().visit_refs(visit);
                }
            }
            // add-boxed-struct-identity (P4b, 路 B2): 装箱 struct 是共享 `ScriptObject` → 与 Object
            // 同路追踪其 blob 的引用叶子（按 struct 布局）。对象本身由 mark 循环的 BoxedStruct 臂标记。
            Value::BoxedStruct(gc) => gc.borrow().visit_refs(visit),
            // make-value-copy: `Ref` / `StructRefHeap` are transient-arena handles — leaves
            // here, exactly like `StructRef` / `StackObject`. Their payload's GcRefs (a
            // Ref's Array/Field target, a StructRefHeap's backing array) are scanned
            // *directly* by `TransientArena::scan_roots` (a GC root), so tracing through
            // the handle here would double-count.
            // Primitives — no children.
            // add-escape-analysis-stack-alloc: StackObject / StackArray are
            // leaves for the child-traversal — their slots/elems live in the
            // frame arena and are scanned directly as GC roots by the external
            // root scanner, so walking them here would double-count. A stack handle appearing in
            // a heap object's slot would be an escape-analysis bug; the debug
            // asserts in the store paths (FieldSet/ArraySet/StaticSet) catch it.
            // add-struct-value-semantics: StructRef is a leaf here — its blob's
            // reference leaves are scanned directly by the struct-arena root
            // scanner (mirrors StackObject), so walking here would double-count.
            Value::I64(_) | Value::F64(_) | Value::Bool(_) | Value::Char(_)
            | Value::Str(_) | Value::Null | Value::FuncRef(_)
            | Value::PinnedView { .. }
            | Value::Ref { .. } | Value::StructRefHeap { .. }
            | Value::StackObject { .. } | Value::StackArray { .. }
            | Value::StructRef { .. } => {}
        }
    }

    /// GC mark-phase traversal — thin wrapper over [`Value::visit_gc_children`] for a mark of
    /// `kind` (array backings are marked with the same kind). `#[inline]` so the constant
    /// folds away on the hot mark loop.
    #[inline]
    pub(crate) fn trace_children(&self, kind: crate::object::header::marks::MarkKind, visit: &mut dyn FnMut(&Value)) {
        self.visit_gc_children(Some(kind), visit);
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::InterfaceRef(view), value) => view.receiver().eq(value),
            (value, Value::InterfaceRef(view)) => value.eq(&view.receiver()),
            (Value::I64(a),  Value::I64(b))  => a == b,
            (Value::F64(a),  Value::F64(b))  => a == b,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Char(a), Value::Char(b)) => a == b,
            (Value::Str(a),  Value::Str(b))  => a == b,
            (Value::Null,    Value::Null)    => true,
            // Array/Object equality is reference equality (same as C# reference semantics)
            (Value::Array(a),  Value::Array(b))  => ArrRef::ptr_eq(a, b),
            (Value::Object(a), Value::Object(b)) => crate::object::ObjRef::ptr_eq(a, b),
            // fix-delegate-equality-operator: function values are reference-ish too, and
            // these two arms were simply MISSING — so `==` fell through to `_ => false`
            // and `f == f` answered **false** (a silently wrong answer, not an error).
            // Identity semantics are the ones `Delegate.ReferenceEquals` already
            // defines: a FuncRef is its function; a closure is its function plus its
            // captured env. P1-2 PR 8: "its function" = the bound `FnId` (one id per
            // function, so equal ids ⇔ the same function — what equal names meant before). That builtin defers here for these two variants, so the
            // rule has one spelling.
            (Value::FuncRef(a), Value::FuncRef(b)) => a == b,
            (Value::Closure(a), Value::Closure(b)) => {
                if a.ptr_eq(b) {
                    true
                } else {
                    let (da, db) = (crate::object::closure_data_of(a), crate::object::closure_data_of(b));
                    da.fn_id == db.fn_id && ArrRef::ptr_eq(&da.env, &db.env)
                }
            }
            // make-value-copy: `PinnedView` / `Ref` (and `StructRefHeap`)
            // are now transient-arena handles — compare by `{idx, frame_id}` handle
            // identity (same as `StackObject`). These are internal transient values; user
            // code has no by-value-equality dependency on them (they never reach a
            // user-visible `==` — an escape sink would have materialized the heap form).
            (Value::PinnedView { idx: i1, frame_id: g1 },
             Value::PinnedView { idx: i2, frame_id: g2 }) => i1 == i2 && g1 == g2,
            (Value::Ref { idx: i1, frame_id: g1 },
             Value::Ref { idx: i2, frame_id: g2 }) => i1 == i2 && g1 == g2,
            (Value::StructRefHeap { idx: i1, frame_id: g1 },
             Value::StructRefHeap { idx: i2, frame_id: g2 }) => i1 == i2 && g1 == g2,
            // add-primitive-value-boxing → unify Phase 2 R3: 装箱整数 vs 裸整数 —— 透明拆箱按值比较
            // （保留 add-primitive-value-boxing 的混合相等语义）。装箱整数盒是 `BoxedStruct`（整数标量
            // 存 struct_bytes）；非整数盒（多字段 struct 装箱）`boxed_prim_i64` 返 None → 落 `_=>false`
            // （struct 盒 ≠ 裸基元，正确）。装箱整数 vs 装箱整数由下方 BoxedStruct/BoxedStruct 臂按
            // struct_bytes 比（同 wrapper + 同字节 → 值相等），无需单列。
            (Value::BoxedStruct(a), Value::I64(n)) | (Value::I64(n), Value::BoxedStruct(a)) => {
                a.borrow().boxed_prim_i64() == Some(*n)
            }
            // add-struct-object-boxing (PR2a, provisional，design D5)：装箱 struct 值相等——同类型 ∧
            // 字节相等 ∧ 引用叶子逐 Value 相等（refs 的 Value::eq 处理 string 内容 / object 引用）。
            // add-boxed-struct-identity (P4b): 载荷现是共享 `ScriptObject`——先 ptr_eq（同盒必等），
            // 否则比两盒的 blob（保持值相等语义）。
            (Value::BoxedStruct(a), Value::BoxedStruct(b)) => {
                if crate::object::ObjRef::ptr_eq(a, b) {
                    true
                } else {
                    // Reference leaves are reference words inside the blob: compare the bytes
                    // with those slots zeroed, and the decoded leaves by `Value` equality.
                    // boxed-eq-float-semantics：浮点叶改**语义**比（+0.0==-0.0 真、NaN!=NaN
                    // 假）——与非装箱 `==`（逐叶 EqInstr）和 `struct_value_eq`（tag 解码）对齐，
                    // 消除「同一对值因静态类型不同而答案不同」。本臂无 ctx：读布局的
                    // `float_field_ranges` 缓存（哈希路径填充）；缓存冷时从自家 TypeDesc 的
                    // 字段 tag 顶层推导（嵌套浮点在缓存冷时保持按位——文档标注的残余缺口，
                    // 该类型任一次哈希即闭合）。
                    let (ao, bo) = (a.borrow(), b.borrow());
                    if !ao.type_desc.same_type(&bo.type_desc)
                        || ao.type_args() != bo.type_args() { return false; }
                    let (ab, bb) = (ao.boxed_blob(), bo.boxed_blob());
                    if ab.1 != bb.1 { return false; }
                    let ranges = boxed_float_ranges(&ao.type_desc);
                    semantic_bytes_eq(&ab.0, &bb.0, ranges)
                }
            }
            // add-escape-analysis-stack-alloc: 栈句柄引用相等 —— 同 (frame_idx, idx,
            // frame_id) = 同一栈对象/数组（Eq 操作数在逃逸分析里是 neutral，故栈句柄
            // 可作 `p1==p2` / `p==null` 操作数；`==null` 落 `_ => false` = 正确「非 null」）。
            (Value::StackObject { idx: i1, frame_id: g1 },
             Value::StackObject { idx: i2, frame_id: g2 }) => i1 == i2 && g1 == g2,
            (Value::StackArray { idx: i1, frame_id: g1 },
             Value::StackArray { idx: i2, frame_id: g2 }) => i1 == i2 && g1 == g2,
            _ => false,
        }
    }
}

/// boxed-eq-float-semantics：装箱 struct 自家的浮点字节区间（无 ctx 版，零分配切片借用）。
/// 优先读布局的 `float_field_ranges` 缓存（哈希路径填充，含嵌套递归）；缓存冷时从
/// TypeDesc 字段 tag（`float`/`Std.Single`·4B、`double`/`Std.Double`·8B，与
/// `named_struct_layout::add_float_field` 同判据）+ zbc 字段表顶层推导一次并缓存在
/// `cold.top_float_field_ranges`——不递归嵌套（嵌套需 loader，哈希路径填充后自动接管）。
fn boxed_float_ranges(td: &crate::object::TypeDesc) -> &[std::ops::Range<usize>] {
    let Some(cold) = td.cold.as_deref() else { return &[]; };
    let Some(layout) = cold.struct_layout.as_deref() else { return &[]; };
    if let Some(ranges) = layout.float_field_ranges.get() {
        return ranges;
    }
    cold.top_float_field_ranges.get_or_init(|| {
        let mut ranges = Vec::new();
        if td.fields.len() == layout.fields.len() {
            for (slot, field) in td.fields.iter().zip(layout.fields.iter()) {
                let len = field.size as usize;
                if matches!(
                    (&*slot.type_tag, len),
                    ("float" | "Std.Single", 4) | ("double" | "Std.Double", 8)
                ) {
                    ranges.push(field.offset as usize..field.offset as usize + len);
                }
            }
            ranges.sort_by_key(|range| range.start);
        }
        ranges.into_boxed_slice()
    })
}

/// boxed-eq-float-semantics：字节相等 + 浮点区间语义比。区间外逐位相等；区间内两侧
/// 解码后 IEEE `==`（+0.0==-0.0 真、NaN!=NaN 假）。区间空 = 按位即语义（绝大多数
/// struct 零开销）。镜像 `struct_leaf::equal_scalar_fields` 的 tag 解码语义，无 ctx 形态。
fn semantic_bytes_eq(a: &[u8], b: &[u8], float_ranges: &[std::ops::Range<usize>]) -> bool {
    if float_ranges.is_empty() { return a == b; }
    let mut start = 0usize;
    for range in float_ranges {
        if range.end > a.len() || range.end > b.len() { return false; }
        if a[start..range.start] != b[start..range.start] { return false; }
        let (fa, fb) = (&a[range.clone()], &b[range.clone()]);
        let equal = match (fa, fb) {
            (&[a0, a1, a2, a3], &[b0, b1, b2, b3]) => {
                f32::from_le_bytes([a0, a1, a2, a3]) == f32::from_le_bytes([b0, b1, b2, b3])
            }
            (&[a0, a1, a2, a3, a4, a5, a6, a7], &[b0, b1, b2, b3, b4, b5, b6, b7]) => {
                f64::from_le_bytes([a0, a1, a2, a3, a4, a5, a6, a7])
                    == f64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7])
            }
            _ => fa == fb,
        };
        if !equal { return false; }
        start = range.end;
    }
    a[start..] == b[start..]
}

#[cfg(test)]
mod boxed_eq_float_semantics_tests {
    use super::{boxed_float_ranges, semantic_bytes_eq};
    use crate::object::{StructFieldLayout, StructTypeLayout};
    use crate::object::{FieldSlot, TypeDesc};
    use std::sync::Arc;

    fn float_td(fields: &[(&str, u32, u32)]) -> Arc<TypeDesc> {
        // (type_tag, offset, size) → TypeDesc + 手搭布局（字段表与 fields 同序平行）。
        let td = TypeDesc {
            class_flags: 0, visibility: 0, name: "Demo.V".into(), base_name: None,
            fields: fields.iter().map(|(tag, _, _)| FieldSlot {
                name: "f".into(), type_tag: (*tag).into(), visibility: 0,
            }).collect(),
            field_index: crate::zpkg::NameIndex::new(),
            vtable: Vec::new(), owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
            cold: None, id: crate::object::tokens::TypeId::UNRESOLVED,
        };
        let mut cold = crate::object::TypeDescCold::default();
        cold.struct_layout = Some(Arc::new(StructTypeLayout {
            size: fields.iter().map(|(_, _, s)| *s as usize).sum(),
            ref_offsets: Box::new([]), ref_kinds: Box::new([]),
            union_layout: None, embedded_unions: Box::new([]),
            fields: fields.iter().map(|(_, off, size)| StructFieldLayout {
                offset: *off, size: *size, kind: 0,
            }).collect::<Vec<_>>().into_boxed_slice(),
            float_field_ranges: std::sync::OnceLock::new(),
        }));
        let mut td = td;
        td.cold = Some(Box::new(cold));
        Arc::new(td)
    }

    #[test]
    fn top_level_float_ranges_derive_from_field_tags() {
        let td = float_td(&[("double", 0, 8), ("int", 8, 4), ("float", 12, 4), ("string", 16, 8)]);
        let ranges = boxed_float_ranges(&td);
        assert_eq!(ranges, &[0..8, 12..16]);   // 只认 float/double；string/int 不算
        // 后续比较直接复用缓存切片，零重复扫描与堆分配。
        assert!(std::ptr::eq(ranges, boxed_float_ranges(&td)));
    }

    #[test]
    fn semantic_eq_signed_zero_and_nan() {
        let ranges = vec![0usize..8];
        let pos = 0f64.to_le_bytes();
        let neg = (-0f64).to_le_bytes();
        let nan = f64::NAN.to_le_bytes();
        let mut a = pos.to_vec(); a.extend_from_slice(&[1u8; 4]);
        let mut b = neg.to_vec(); b.extend_from_slice(&[1u8; 4]);
        assert!(semantic_bytes_eq(&a, &b, &ranges));          // +0==-0 且尾字节相等
        b[8] = 2;
        assert!(!semantic_bytes_eq(&a, &b, &ranges));          // 区间外字节不同 → 不等
        let mut n1 = nan.to_vec(); n1.extend_from_slice(&[1u8; 4]);
        let mut n2 = nan.to_vec(); n2.extend_from_slice(&[1u8; 4]);
        assert!(!semantic_bytes_eq(&n1, &n2, &ranges));        // NaN!=NaN（语义，非按位）
        assert!(semantic_bytes_eq(&n1, &n2, &[]));             // 无区间 = 按位（旧行为）
    }
}
