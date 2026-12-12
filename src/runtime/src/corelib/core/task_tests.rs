use super::{typed, VmContext};

#[test]
fn owned_cancel_sources_retire_only_after_last_handle_dies() {
    let ctx = VmContext::new();
    let heap = ctx.heap();
    let nodes = &ctx.core().exec().task_runtime.cancel_nodes;
    let handle = typed::cancel_source_owned(&ctx);
    let first = heap.pin_persistent_root(handle);
    let copy = heap.pin_persistent_root(handle);
    for _ in 0..1024 {
        typed::cancel_source_owned(&ctx);
    }
    heap.unpin_root(first);
    heap.collect_full();
    assert_eq!(nodes.diagnostic_len(), Some(1));
    heap.unpin_root(copy);
    heap.collect_full();
    assert_eq!(nodes.diagnostic_len(), Some(0));
}
