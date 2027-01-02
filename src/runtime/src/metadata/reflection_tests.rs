use super::*;
#[test]
fn handles_survive_wrapper_drop_and_expire_with_their_dependencies() {
    let members = ReflectionMembers::default();
    let declaration = || MemberKey::Method(MethodProjectionKey {
        declaration: MethodDeclarationKey::AssemblyFunction(0),
        declaring_type: None,
        arguments: Some(Arc::from([ReflectedTypeKey::Definition(TypeId(17))])),
        assembly: AssemblyId(1),
    });
    let handle = members.intern(declaration());
    assert!(members.get(handle).is_some());
    assert_eq!(handle, members.intern(declaration()));
    let parameter = members.intern(MemberKey::Parameter { owner: handle, position: 0 });
    members.reclaim(&HashSet::new(), &HashSet::from([TypeId(17)]));
    assert!(members.get(handle).is_none());
    assert!(members.get(parameter).is_none());
    assert_ne!(handle, members.intern(declaration()));
}

#[test]
fn parameters_follow_only_directly_retired_owners_across_compaction() {
    let members = ReflectionMembers::default();
    let ty = |id| MemberKey::Type(ReflectedTypeKey::Definition(TypeId(id)));
    let param = |owner| MemberKey::Parameter { owner, position: 0 };
    let stable = members.intern(ty(1));
    let keep = members.intern(param(stable));
    let positive = members.intern(param(17));
    let invalid = members.intern(param(i64::MIN));
    for round in 0..3 {
        let id = TypeId(20 + round);
        for index in 0..2048 {
            members.intern(MemberKey::Field {
                owner: ReflectedTypeKey::Definition(id), index, is_static: false,
            });
        }
        let owner = members.intern(MemberKey::Method(MethodProjectionKey {
            declaration: MethodDeclarationKey::AssemblyFunction(42),
            declaring_type: None,
            arguments: None,
            assembly: AssemblyId(8),
        }));
        let child = members.intern(param(owner));
        let indirect = members.intern(param(child));
        members.intern(ty(id.0));
        members.reclaim(&HashSet::new(), &HashSet::from([id]));
        assert!(members.get(owner).is_some() && members.get(child).is_some());
        members.reclaim(&HashSet::from([AssemblyId(8)]), &HashSet::new());
        assert!(members.get(owner).is_none() && members.get(child).is_none());
        for handle in [stable, keep, positive, invalid, indirect] {
            assert!(members.get(handle).is_some());
        }
    }
}

#[test]
fn unload_keeps_small_and_busy_indexes_and_leaves_room_for_growth() {
    assert_eq!(unload_index_target(1, 896), None);
    assert_eq!(unload_index_target(448, 1792), None);
    assert_eq!(unload_index_target(128, 1792), Some(256));
    assert_eq!(unload_index_target(0, 1792), Some(0));
}

#[test]
fn unload_releases_projection_capacity_without_recycling_survivors() {
    let heap = Heap::default();
    let types = ReflectionTypes::default();
    let members = ReflectionMembers::default();
    let value = heap.alloc_array(vec![]);
    let definition = ReflectedTypeKey::Definition(TypeId(1));
    let stable = members.intern(MemberKey::Type(definition.clone()));
    types.publish(&heap, definition.clone(), vec![], value.clone());
    let mut previous = stable;
    for round in 0..4 {
        let plugin = TypeId(2 + round);
        for i in 0..2048 {
            let key = ReflectedTypeKey::Constructed {
                definition: Arc::new(definition.clone()),
                arguments: Arc::from([
                    ReflectedTypeKey::Array(Some(Arc::new(ReflectedTypeKey::Definition(plugin)))),
                    ReflectedTypeKey::Definition(TypeId(100 + i)),
                ]),
            };
            types.publish(&heap, key.clone(), vec![], value.clone());
            let handle = members.intern(MemberKey::Type(key));
            assert!(handle < previous);
            previous = handle;
        }
        let ids = HashSet::from([plugin]);
        types.reclaim(&ids);
        members.reclaim(&HashSet::new(), &ids);
        assert_eq!(members.intern(MemberKey::Type(definition.clone())), stable);
        assert!(members.get(previous).is_none());
        assert!(types.get(&heap, &definition, &[]).is_some());
        let cache = types.types.lock();
        let index = members.0.lock();
        assert_eq!((cache.len(), index.by_key.len(), index.live_count, index.slots.len()), (1, 1, 1, 1));
        let sizes = [cache.capacity(), index.by_key.capacity(), index.slots.capacity()];
        assert!(sizes.iter().all(|&n| n < 1024), "retained capacities: {sizes:?}");
    }
}

#[test]
fn compacted_handles_keep_a_dense_tail_and_expire_after_a_second_unload() {
    let members = ReflectionMembers::default();
    let key = |id| MemberKey::Type(ReflectedTypeKey::Definition(TypeId(id)));
    let mut held = Vec::new();
    for id in 0..4096 {
        held.push(members.intern(key(id)));
    }
    let expire = |range: std::ops::Range<u32>| {
        members.reclaim(&HashSet::new(), &range.map(TypeId).collect());
    };
    expire(32..4000);
    for (i, &handle) in held.iter().enumerate() {
        let expected = (!(32..4000).contains(&i)).then(|| key(i as u32));
        assert_eq!(members.get(handle).as_deref(), expected.as_ref());
    }
    let fresh = members.intern(key(4096));
    assert_eq!(fresh, held[4095] - 1);
    expire(0..4097);
    assert!(held.iter().chain([&fresh]).all(|&handle| members.get(handle).is_none()));
    assert!(members.intern(key(0)) < fresh);
}

#[test]
fn sparse_survivors_keep_their_handles_without_refilling_retired_slots() {
    let members = ReflectionMembers::default();
    let key = |id| MemberKey::Type(ReflectedTypeKey::Definition(TypeId(id)));
    let first = members.intern(key(1));
    let parameter = members.intern(MemberKey::Parameter { owner: first, position: 0 });
    assert_eq!(first, -1);
    for handle in [0, 1, i64::MAX, i64::MIN] {
        assert!(members.get(handle).is_none());
    }
    let mut previous = parameter;
    let mut survivors = Vec::new();
    for round in 0..8 {
        let plugin = TypeId(100 + round);
        let retired = members.intern(MemberKey::Type(ReflectedTypeKey::Definition(plugin)));
        assert!(retired < previous);
        for index in 0..2048 {
            members.intern(MemberKey::Field {
                owner: ReflectedTypeKey::Definition(plugin), index, is_static: false,
            });
        }
        let tail = members.intern(key(10 + round));
        survivors.push((10 + round, tail));
        {
            let index = members.0.lock();
            assert_eq!(index.slots.len(), index.live_count);
            assert!(index.slots.capacity() + index.layout.moved.capacity() < 8192);
        }
        members.reclaim(&HashSet::new(), &HashSet::from([plugin]));
        assert!(members.get(retired).is_none());
        assert!(members.get(tail + 1).is_none());
        assert_eq!(members.intern(key(1)), first);
        assert!(members.get(first).is_some() && members.get(parameter).is_some());
        for &(id, handle) in &survivors {
            assert_eq!(members.get(handle).as_deref(), Some(&key(id)));
        }
        previous = tail;
    }
    members.reclaim(&HashSet::new(), &HashSet::from([TypeId(1), TypeId(13)]));
    assert!(members.get(first).is_none() && members.get(parameter).is_none());
    assert!(members.get(survivors[3].1).is_none());
    assert!(members.get(previous).is_some());
    assert!(members.intern(key(1)) < previous);
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_member_slots() {
    use std::hint::black_box;
    use std::time::Instant;
    let members = ReflectionMembers::default();
    let stable = members.intern(MemberKey::Type(ReflectedTypeKey::Definition(TypeId(1))));
    let key = |i| MemberKey::Field { owner: ReflectedTypeKey::Definition(TypeId(2)), index: i, is_static: false };
    let ids = HashSet::from([TypeId(2)]);
    let mut peak = 0;
    let start = Instant::now();
    for i in 0..8192 {
        black_box(members.intern(key(i)));
    }
    println!("dense_insert {} ns", start.elapsed().as_nanos());
    let start = Instant::now();
    for i in 0..500_000 {
        black_box(members.get(black_box(stable - 1 - (i % 8192))).unwrap());
    }
    println!("dense_get {} ns", start.elapsed().as_nanos());
    members.reclaim(&HashSet::new(), &ids);
    let start = Instant::now();
    for _ in 0..64 {
        for i in 0..1024 {
            black_box(members.intern(key(i)));
        }
        peak = peak.max(members.0.lock().slots.capacity());
        members.reclaim(&HashSet::new(), &ids);
        assert!(members.get(stable).is_some());
    }
    println!("churn {} ns", start.elapsed().as_nanos());
    println!("peak_slots {peak}");
    let start = Instant::now();
    for _ in 0..500_000 {
        black_box(members.get(black_box(stable)).unwrap());
    }
    println!("survivor_get {} ns", start.elapsed().as_nanos());
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_member_parameters() {
    use std::time::Instant;
    let members = ReflectionMembers::default();
    let mut handles = Vec::new();
    for i in 0..2048 {
        let owner = members.intern(MemberKey::Method(MethodProjectionKey {
            declaration: MethodDeclarationKey::AssemblyFunction(i),
            declaring_type: None,
            arguments: None,
            assembly: AssemblyId(1 + (i % 2) as u32),
        }));
        handles.push(owner);
        for position in 0..4 {
            handles.push(members.intern(MemberKey::Parameter { owner, position }));
        }
    }
    let unrelated = HashSet::from([AssemblyId(3)]);
    let plugin = HashSet::from([AssemblyId(2)]);
    let types = HashSet::new();
    let start = Instant::now();
    for _ in 0..50 {
        members.reclaim(&unrelated, &types);
    }
    println!("unrelated {} ns", start.elapsed().as_nanos());
    let start = Instant::now();
    members.reclaim(&plugin, &types);
    println!("parameters {} ns", start.elapsed().as_nanos());
    for (i, handle) in handles.iter().enumerate() {
        assert_eq!(members.get(*handle).is_some(), (i / 5) % 2 == 0);
    }
}
