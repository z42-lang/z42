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
