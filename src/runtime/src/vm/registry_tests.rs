use std::sync::{Arc, Weak};

use crate::vm::{self, VmContext};

#[test]
fn snapshot_holds_living_cores_and_forgets_retired_ones_on_registration() {
    let ctx = VmContext::new();
    let core = Arc::downgrade(ctx.core());
    assert!(vm::vm_cores_snapshot().iter().any(|live| Arc::ptr_eq(live, ctx.core())));
    drop(ctx);

    // The next registration removes the previous Core's weak entry.
    let _replacement = VmContext::new();
    let registry = super::hold_for_test();
    assert!(core.upgrade().is_none());
    assert!(!registry.iter().any(|entry| Weak::ptr_eq(entry, &core)));
}

#[test]
fn entries_are_unavailable_while_the_registry_is_held() {
    let _held = super::hold_for_test();
    assert!(super::try_with_entries(|_| ()).is_none());
}

#[test]
fn entries_are_the_registered_cores() {
    let ctx = VmContext::new();
    let seen = super::try_with_entries(|entries| {
        entries.iter().filter_map(Weak::upgrade).filter(|core| Arc::ptr_eq(core, ctx.core())).count()
    });
    assert_eq!(seen, Some(1));
}
