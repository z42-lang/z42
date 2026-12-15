//! add-struct-jit-value-path (P5): unit tests for the JIT struct helpers.
//!
//! These drive the `extern "C"` helpers with a bare `VmContext` as their context
//! (no JIT installed — struct helpers only touch `struct_arena` /
//! `try_lookup_type`, never the JIT's module), covering the JIT-specific surface:
//! reg-file read/write, lazy `frame_id` assignment, and the exception path.
//!
//! The base-polymorphic dispatch (heap `Object` inline field / `StructRefHeap`
//! array element), reference leaves, and unbox share the interp `*_val` cores
//! (interp-tested) and are exercised end-to-end by the `--mode jit` golden
//! `src/tests/types/struct_jit.z42`.

use super::*;
use crate::components::bindings::runtime::frame::JitFrame;
use crate::object::{Value, TAG_I32};
use crate::vm::VmContext;

/// symbolic-struct-field-access P2：字段访问改带 `(root 类型名, 字段序号路径)`，
/// 解析**必须**拿到该类型的布局 ⇒ 这些测试不能再用「没注册的 `"T"`」了。
///
/// 注册一个 `Demo.Pair { int a; int b; }`：两条 i32 叶子 @0/@4，字段表与 `fields` **同长**
/// （zbc 1.45 的平行性约定，载入期有断言守着）。
const PAIR: &str = "Demo.Pair";

fn register_pair(vm: &VmContext) {
    use crate::object::{FieldSlot, StructFieldLayout, StructTypeLayout, TypeDesc, TypeDescCold};
    use crate::object::tokens::TypeId;
    use crate::zpkg::index::name::NameIndex;
    let layout = StructTypeLayout { union_layout: None, embedded_unions: Box::new([]), float_field_ranges: Default::default(),
        size: 8,
        ref_offsets: Box::new([]),
        ref_kinds: Box::new([]),
        fields: Box::new([
            StructFieldLayout { offset: 0, size: 4, kind: 0 },
            StructFieldLayout { offset: 4, size: 4, kind: 0 },
        ]),
    };
    let td = std::sync::Arc::new(TypeDesc {
        name: PAIR.into(),
        class_flags: crate::zpkg::ir::CLASS_FLAG_STRUCT,
        fields: vec![
            FieldSlot { name: "a".into(), type_tag: "int".into(), visibility: 0 },
            FieldSlot { name: "b".into(), type_tag: "int".into(), visibility: 0 },
        ],
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        vtable_index: NameIndex::new(),
        base_name: None,
        visibility: 0,
        cold: Some(Box::new(TypeDescCold {
            struct_layout: Some(std::sync::Arc::new(layout)),
            ..Default::default()
        })),
        id: TypeId::UNRESOLVED,
    });
    vm.loader().install_lazy_loader(None, 0);
    if let Some(l) = vm.core().loader().lazy_loader.write().as_mut() {
        l.insert_type(PAIR.to_string(), td);
    }
}

/// Allocate the registered `Demo.Pair` (8 bytes, two i32 leaves) into `regs[dst]`.
unsafe fn alloc_pair(frame: *mut JitFrame, ctx: *const VmContext, dst: u32) {
    static SITE: crate::object::StructTypeCell = crate::object::StructTypeCell::new();
    jit_struct_alloc(frame, ctx, dst, PAIR.as_ptr(), PAIR.len(), 8, &SITE);
}

/// 驱动符号化 helper：`path` 是字段序号（`Demo.Pair` 的 a=0 / b=1）。
unsafe fn jit_set(frame: *mut JitFrame, ctx: *const VmContext, base: u32, path: &[u16], kind: u8, val: u32) -> u8 {
    jit_struct_field_set_prim(frame, ctx, base, PAIR.as_ptr(), PAIR.len() as u64,
                              path.as_ptr(), path.len() as u64, kind, val)
}
unsafe fn jit_get(frame: *mut JitFrame, ctx: *const VmContext, dst: u32, base: u32, path: &[u16], kind: u8) -> u8 {
    jit_struct_field_get_prim(frame, ctx, dst, base, PAIR.as_ptr(), PAIR.len() as u64,
                              path.as_ptr(), path.len() as u64, kind)
}

#[test]
fn alloc_stamps_nonzero_frame_id_and_struct_ref() {
    let vm = VmContext::new();
    register_pair(&vm);
    let ctx: &VmContext = &vm;
    let mut frame = JitFrame::new(&vm, 4, &[]);
    assert_eq!(frame.frame_id, 0, "fresh frame starts unassigned");
    unsafe { alloc_pair(&mut frame, ctx, 0) };
    assert_ne!(frame.frame_id, 0, "allocating a struct lazily assigns a real id");
    assert!(matches!(frame.regs[0], Value::StructRef { .. }), "dst holds a StructRef handle");
    // A second alloc in the same frame keeps the same id (stable within a frame).
    let fid = frame.frame_id;
    unsafe { alloc_pair(&mut frame, ctx, 1) };
    assert_eq!(frame.frame_id, fid, "frame id is stable across allocations");
}

#[test]
fn field_set_get_prim_round_trips() {
    let vm = VmContext::new();
    register_pair(&vm);
    let ctx: &VmContext = &vm;
    let mut frame = JitFrame::new(&vm, 8, &[]);
    unsafe {
        alloc_pair(&mut frame, ctx, 0);
        // regs[5] = 42 → write leaf@0; regs[6] = -7 → write leaf@4.
        frame.regs[5] = Value::I64(42);
        assert_eq!(jit_set(&mut frame, ctx, 0, &[0], TAG_I32, 5), 0);
        frame.regs[6] = Value::I64(-7);
        assert_eq!(jit_set(&mut frame, ctx, 0, &[1], TAG_I32, 6), 0);
        // read both leaves back
        assert_eq!(jit_get(&mut frame, ctx, 7, 0, &[0], TAG_I32), 0);
        assert_eq!(jit_get(&mut frame, ctx, 8, 0, &[1], TAG_I32), 0);
    }
    assert_eq!(frame.regs[7], Value::I64(42));
    assert_eq!(frame.regs[8], Value::I64(-7));
}

#[test]
fn copy_is_value_independent() {
    let vm = VmContext::new();
    register_pair(&vm);
    let ctx: &VmContext = &vm;
    let mut frame = JitFrame::new(&vm, 8, &[]);
    unsafe {
        alloc_pair(&mut frame, ctx, 0); // src
        alloc_pair(&mut frame, ctx, 1); // dst
        frame.regs[5] = Value::I64(100);
        assert_eq!(jit_set(&mut frame, ctx, 0, &[0], TAG_I32, 5), 0);
        // dst = src (blob copy)
        assert_eq!(jit_struct_copy(&mut frame, ctx, 1, 0, 8), 0);
        // mutate src leaf@0 = 999
        frame.regs[5] = Value::I64(999);
        assert_eq!(jit_set(&mut frame, ctx, 0, &[0], TAG_I32, 5), 0);
        // dst still 100 (independent copy)
        assert_eq!(jit_get(&mut frame, ctx, 7, 1, &[0], TAG_I32), 0);
    }
    assert_eq!(frame.regs[7], Value::I64(100), "dst is an independent value copy");
}

#[test]
fn field_op_on_non_struct_base_raises() {
    let vm = VmContext::new();
    register_pair(&vm);
    let ctx: &VmContext = &vm;
    let mut frame = JitFrame::new(&vm, 4, &[]);
    frame.regs[0] = Value::I64(5); // not a struct handle
    frame.regs[1] = Value::I64(1);
    unsafe {
        // set/get on a non-struct base → return 1 (+ pending exception), no UB.
        assert_eq!(jit_set(&mut frame, ctx, 0, &[0], TAG_I32, 1), 1);
        assert_eq!(jit_get(&mut frame, ctx, 2, 0, &[0], TAG_I32), 1);
    }
}

#[test]
fn stale_struct_ref_is_an_internal_error() {
    let vm = VmContext::new();
    register_pair(&vm);
    let ctx: &VmContext = &vm;
    let mut frame = JitFrame::new(&vm, 4, &[]);
    // A handle into an arena slot that was never allocated for this id → the
    // staleness guard must reject it (return 1), not silently read garbage.
    frame.regs[0] = Value::StructRef { idx: 999, frame_id: 424242 };
    unsafe {
        assert_eq!(jit_get(&mut frame, ctx, 1, 0, &[0], TAG_I32), 1);
    }
    assert!(crate::exec::stack_guard::is_fatal(&vm));
    assert!(matches!(frame.regs[1], Value::Null));
}

#[test]
fn invalid_static_copy_is_an_internal_error() {
    let vm = VmContext::new();
    let mut frame = JitFrame::new(&vm, 2, &[]);
    assert_eq!(unsafe { jit_struct_copy(&mut frame, &*vm, 0, 1, 8) }, 1);
    assert!(crate::exec::stack_guard::is_fatal(&vm));
}

#[test]
fn invalid_struct_registers_do_not_unwind_or_commit() {
    for case in 0..6 {
        let vm = VmContext::new();
        register_pair(&vm);
        let mut frame = JitFrame::new(&vm, 2, &[]);
        frame.regs[1] = Value::I64(17);
        // SAFETY: frame and VM remain live. The helper must check register indices.
        unsafe {
            alloc_pair(&mut frame, &*vm, 0);
            let status = match case {
                0 => jit_struct_copy(&mut frame, &*vm, 0, 99, 8),
                1 => jit_struct_copy_dynamic(&mut frame, &*vm, 99, 0),
                2 => jit_get(&mut frame, &*vm, 1, 99, &[0], TAG_I32),
                3 => jit_get(&mut frame, &*vm, 99, 0, &[0], TAG_I32),
                4 => jit_set(&mut frame, &*vm, 99, &[0], TAG_I32, 1),
                _ => jit_set(&mut frame, &*vm, 0, &[0], TAG_I32, 99),
            };
            assert_eq!(status, 1);
        }
        assert_eq!(frame.regs[1], Value::I64(17));
        assert!(crate::exec::stack_guard::is_fatal(&vm));
        assert!(matches!(vm.exec().take_exception(), Some(Value::Str(s)) if s.contains("%99")));
    }
}
