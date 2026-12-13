use super::{typed, VmContext};

#[test]
fn owned_cancel_sources_retire_only_after_last_handle_dies() {
    let ctx = VmContext::new();
    let heap = ctx.heap();
    let rt = &ctx.core().exec().task_runtime;
    let handle = typed::cancel_source_owned(&ctx);
    let first = heap.pin_persistent_root(handle);
    let copy = heap.pin_persistent_root(handle);
    for _ in 0..1024 {
        typed::cancel_source_owned(&ctx);
    }
    heap.unpin_root(first);
    heap.collect_full();
    assert_eq!(rt.diagnostic_counts()[2], Some(1));
    heap.unpin_root(copy);
    heap.collect_full();
    assert_eq!(rt.diagnostic_counts()[2], Some(0));
}

#[test]
fn current_token_exports_release_independently_of_owner_and_copies() {
    let ctx = VmContext::new();
    let heap = ctx.heap();
    let rt = &ctx.core().exec().task_runtime;
    assert!(matches!(typed::cancel_current_handle(&ctx), super::Value::Null));
    let node = rt.new_cancel_node(0);
    ctx.exec().set_ambient_cancel_node(node);
    let first = heap.pin_persistent_root(typed::cancel_current_handle(&ctx));
    let second = typed::cancel_current_handle(&ctx);
    let copy = heap.pin_persistent_root(second);
    heap.unpin_root(first);
    heap.collect_full();
    assert_eq!(rt.cancellation().with_exports(node, |count| count), Some(1));
    ctx.exec().set_ambient_cancel_node(0);
    rt.cancellation().release_owner(node);
    rt.cancel_node_cascade(node);
    assert!(rt.cancellation().is_canceled(node));
    heap.unpin_root(copy);
    heap.collect_full();
    assert_eq!(rt.diagnostic_counts()[2], Some(0));
}

#[test]
fn collecting_last_export_does_not_retire_an_active_owner() {
    let ctx = VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let node = rt.new_cancel_node(0);
    ctx.exec().set_ambient_cancel_node(node);
    typed::cancel_current_handle(&ctx);
    ctx.heap().collect_full();
    assert_eq!(rt.cancellation().with_exports(node, |count| count), Some(0));
    ctx.exec().set_ambient_cancel_node(0);
    rt.cancellation().release_owner(node);
    assert_eq!(rt.diagnostic_counts()[2], Some(0));
}
