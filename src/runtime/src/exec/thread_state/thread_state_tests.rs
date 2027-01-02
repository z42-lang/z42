use crate::{exec::{engine::EngineRegistry, ThreadExecState}, metadata::statics::CctorRegistry, object::Value};
use std::sync::Arc;

#[test]
fn exception_handoff_needs_only_thread_execution_state() {
    let cctors = Arc::new(CctorRegistry::default());
    let engines = EngineRegistry::new();
    let first = ThreadExecState::new(&cctors, &engines);
    let second = ThreadExecState::new(&cctors, &engines);

    first.set_exception(Value::I64(11));
    assert_eq!(first.peek_exception(), Some(Value::I64(11)));
    assert_eq!(first.peek_exception(), Some(Value::I64(11)));
    assert_eq!(second.take_exception(), None);
    assert_eq!(first.take_exception(), Some(Value::I64(11)));
    assert_eq!(first.peek_exception(), None);
    assert_eq!(first.take_exception(), None);
}

#[test]
fn neutral_tier_pointer_preserves_compiled_context_head_layout() {
    use super::JitHead;
    #[repr(C)]
    struct ExpectedHead {
        stack_limit: std::sync::atomic::AtomicUsize,
        cctors: *const crate::metadata::statics::CctorRegistry,
        async_pending: std::sync::atomic::AtomicU8,
        optimizing_engine: std::sync::atomic::AtomicPtr<core::ffi::c_void>,
        aot_engine: std::sync::atomic::AtomicPtr<core::ffi::c_void>,
        reg_slab: std::cell::UnsafeCell<z42_rs::engine::services::AbiRegBuffer>,
        jit: std::sync::atomic::AtomicPtr<()>,
    }
    assert_eq!(std::mem::size_of::<JitHead>(), std::mem::size_of::<ExpectedHead>());
    assert_eq!(std::mem::align_of::<JitHead>(), std::mem::align_of::<ExpectedHead>());
    assert_eq!(std::mem::offset_of!(JitHead, stack_limit), std::mem::offset_of!(ExpectedHead, stack_limit));
    assert_eq!(std::mem::offset_of!(JitHead, cctors), std::mem::offset_of!(ExpectedHead, cctors));
    assert_eq!(std::mem::offset_of!(JitHead, async_pending), std::mem::offset_of!(ExpectedHead, async_pending));
    assert_eq!(std::mem::offset_of!(JitHead, jit), std::mem::offset_of!(ExpectedHead, jit));
    assert_eq!(
        std::mem::offset_of!(JitHead, optimizing_engine),
        std::mem::offset_of!(ExpectedHead, optimizing_engine),
    );
    assert_eq!(
        std::mem::offset_of!(JitHead, aot_engine),
        std::mem::offset_of!(ExpectedHead, aot_engine),
    );
    assert_eq!(
        std::mem::offset_of!(JitHead, reg_slab),
        std::mem::offset_of!(ExpectedHead, reg_slab),
    );
}

#[test]
fn frame_ids_are_never_zero() {
    let cctors = Arc::new(CctorRegistry::default());
    let engines = EngineRegistry::new();
    let exec = ThreadExecState::new(&cctors, &engines);
    exec.next_frame_id.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(exec.next_frame_id(), u32::MAX);
    assert_eq!(exec.next_frame_id(), 1, "wraps past 0, the \"not taken\" marker");
}

#[test]
fn compiled_context_offsets_address_the_live_thread_fields() {
    use crate::vm::{
        VmContext, VM_CONTEXT_AOT_ENGINE_OFFSET, VM_CONTEXT_ASYNC_PENDING_OFFSET,
        VM_CONTEXT_CCTORS_OFFSET, VM_CONTEXT_OPTIMIZING_ENGINE_OFFSET,
        VM_CONTEXT_STACK_LIMIT_OFFSET,
    };
    let ctx = VmContext::new();
    let base = std::ptr::from_ref(&*ctx).addr();
    let head = &ctx.exec().jit_head;
    assert_eq!(base + VM_CONTEXT_STACK_LIMIT_OFFSET, std::ptr::from_ref(&head.stack_limit).addr());
    assert_eq!(base + VM_CONTEXT_CCTORS_OFFSET, std::ptr::from_ref(&head.cctors).addr());
    assert_eq!(base + VM_CONTEXT_ASYNC_PENDING_OFFSET, std::ptr::from_ref(&head.async_pending).addr());
    assert_eq!(
        base + VM_CONTEXT_OPTIMIZING_ENGINE_OFFSET,
        std::ptr::from_ref(&head.optimizing_engine).addr(),
    );
    assert_eq!(
        base + VM_CONTEXT_AOT_ENGINE_OFFSET,
        std::ptr::from_ref(&head.aot_engine).addr(),
    );
}

fn scoped_roots(exec: &ThreadExecState) -> Vec<Value> {
    let mut seen = Vec::new();
    // SAFETY: the test thread owns `exec`.
    unsafe { exec.visit_exception_roots(&mut |v| seen.push(*v)) };
    seen
}

#[test]
fn scoped_roots_are_scanned_until_their_guard_drops() {
    let cctors = Arc::new(CctorRegistry::default());
    let engines = EngineRegistry::new();
    let exec = ThreadExecState::new(&cctors, &engines);

    let outer = exec.scoped_root(Value::I64(1));
    {
        let _inner = exec.scoped_root(Value::I64(2));
        assert_eq!(scoped_roots(&exec), vec![Value::I64(1), Value::I64(2)]);
    }
    assert_eq!(scoped_roots(&exec), vec![Value::I64(1)]);
    drop(outer);
    assert!(scoped_roots(&exec).is_empty());
}

#[test]
fn dropping_an_outer_scoped_root_releases_leftover_inner_roots() {
    let cctors = Arc::new(CctorRegistry::default());
    let engines = EngineRegistry::new();
    let exec = ThreadExecState::new(&cctors, &engines);

    let outer = exec.scoped_root(Value::I64(1));
    std::mem::forget(exec.scoped_root(Value::I64(2)));
    drop(outer);
    assert!(scoped_roots(&exec).is_empty());
}

#[test]
fn scoped_roots_batch_pins_heap_refs_and_skips_primitives() {
    let cctors = Arc::new(CctorRegistry::default());
    let engines = EngineRegistry::new();
    let exec = ThreadExecState::new(&cctors, &engines);
    let heap = crate::gc::Heap::new(crate::gc::GcConfig::default());
    let s1 = Value::Str(heap.alloc_str("a"));
    let s2 = Value::Str(heap.alloc_str("b"));

    {
        let mut batch = exec.scoped_roots();
        batch.pin(Value::I64(42));
        batch.pin(Value::Null);
        batch.pin(s1);
        batch.extend([Value::Bool(true), s2, Value::F64(3.5)]);
        let seen = scoped_roots(&exec);
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0], s1);
        assert_eq!(seen[1], s2);
    }
    assert!(scoped_roots(&exec).is_empty());
}
