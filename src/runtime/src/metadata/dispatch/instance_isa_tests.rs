#[test]
fn strided_argument_groups_spread_across_slots() {
    for stride in [1, 32, 64, 128] {
        let mut seen = [false; super::FRONT_SLOTS];
        for i in 0..16 {
            let index = super::slot((3, 9 + i * stride, 7));
            assert!(!seen[index], "slot collision for stride {stride}");
            seen[index] = true;
        }
    }
}

#[test]
fn reentrant_reload_preserves_the_new_generation_front_entry() {
    let cache = super::InstanceIsa::new();
    let key = (3, 9, 7);
    let old = cache.query(key, || {
        drop(cache.detach());
        assert!(cache.query(key, || Some(true)));
        Some(false)
    });
    assert!(!old);
    // A normal lookup would silently repair a stale front from the shared memo.
    let entry = super::INSTANCE_FRONT.with(|slots| slots[super::slot(key)].get());
    assert_eq!(entry, (cache.generation(), key, true));
    assert_eq!(cache.len(), 1);
}

#[test]
fn busy_instance_cache_is_missing_not_empty() {
    let cache = super::InstanceIsa::new();
    let guard = cache.memo.lock();
    assert_eq!(cache.usage(), None);
    drop(guard);
    assert_eq!(cache.usage(), Some((0, 0)));
}

#[test]
fn closed_types_with_adjacent_arguments_keep_their_target_rows() {
    // Six closed receivers tested against six consecutive target keys.
    for first in [1, 29, 61, u32::MAX - 5] {
        let mut seen = std::collections::HashSet::new();
        for args in first..=first + 5 {
            for target in 100..106 {
                assert!(seen.insert(super::slot((18, args, target))));
            }
        }
    }
}
