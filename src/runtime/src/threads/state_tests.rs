use super::*;

#[test]
fn vm_context_ptr_is_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<VmContextPtr>();
}

#[test]
fn nonblocking_context_walk_skips_a_contended_registry() {
    let ctx = VmContext::new();
    let threads = ctx.core().threads();
    let registry = threads.vm_contexts.lock();
    assert_eq!(threads.try_visit_contexts(|_, _| panic!("visited a locked registry")), None);
    drop(registry);

    assert_eq!(threads.try_visit_contexts(|index, live| {
        assert_eq!(index, 0);
        assert!(std::ptr::eq(live, &*ctx));
    }), Some(1));
}
