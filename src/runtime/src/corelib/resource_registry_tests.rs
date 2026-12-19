use super::{state, ResourceRegistry};
use crate::{exec::builtin_abi::BuiltinError, vm::VmContext};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[test]
fn resource_slots_are_monotonic_and_independent_per_registry() {
    let first = ResourceRegistry::new();
    let second = ResourceRegistry::new();
    assert_eq!(first.insert_new(11), 1);
    assert_eq!(second.insert_new(22), 1);
    assert!(first.contains(1));
    assert_eq!(first.take(1), Some(11));
    assert!(!first.contains(1));
    assert_eq!(first.take(1), None);
    assert_eq!(first.insert_new(33), 2);
    assert_eq!(first.alloc_id(), 3);
    first.insert(3, 44);
    assert_eq!(first.with(3, |v| *v), Some(44));
    assert_eq!(
        first.with_mut(3, |value| {
            *value += 1;
            *value
        }),
        Some(45)
    );
    assert_eq!(
        first.try_take_with(3, || "missing", |v| if *v == 40 { Ok(()) } else { Err("keep") }),
        Err("keep")
    );
    assert!(first.contains(3));
    assert_eq!(
        first.try_take_with(3, || "missing", |v| Ok(*v * 2)),
        Ok((45, 90))
    );
    assert_eq!(first.count(), 1);
}

#[test]
fn cloned_handle_survives_close_and_releases_the_table_lock() {
    let table = ResourceRegistry::new();
    let id = table.insert_new(Arc::new(AtomicUsize::new(0)));
    let handle = table.get_cloned(id).unwrap();
    // Taking the slot immediately would deadlock if the clone retained the shard lock.
    let removed = table.take(id).unwrap();
    handle.store(17, Ordering::Relaxed);
    assert_eq!(removed.load(Ordering::Relaxed), 17);
    assert_eq!(table.count(), 0);
    assert!(table.get_cloned(id).is_none());
}

#[test]
fn sharded_registry_handles_concurrent_insert_lookup_and_take() {
    let table = Arc::new(ResourceRegistry::new());
    std::thread::scope(|s| {
        for worker in 0..8usize {
            let reg = Arc::clone(&table);
            s.spawn(move || {
                let mut ids = Vec::with_capacity(256);
                for i in 0..256usize {
                    let id = reg.insert_new(worker * 1000 + i);
                    assert!(reg.contains(id));
                    assert_eq!(reg.get_cloned(id), Some(worker * 1000 + i));
                    ids.push(id);
                }
                for (i, id) in ids.into_iter().enumerate() {
                    assert_eq!(reg.take(id), Some(worker * 1000 + i));
                }
            });
        }
    });
    assert_eq!(table.count(), 0);
}

#[test]
fn missing_required_state_is_an_internal_error() {
    struct Unregistered;
    let ctx = VmContext::new();
    assert!(
        matches!(state::<Unregistered>(&ctx), Err(BuiltinError::Internal(message))
        if message.contains("Unregistered"))
    );
}
