use super::*;

#[test]
fn body_cache_only_interns_referenced_indices() {
    let mut pool = vec![""; 4096];
    pool[4095] = "Demo.字段";
    let mut cache = SharedStrPool::for_body();
    let StringCache::Sparse(slots) = &cache.cache else { panic!("expected sparse body cache") };
    assert_eq!(slots.capacity(), 0);
    let first = cache.get(&pool, 4095).unwrap();
    assert_eq!(first.as_ref(), "Demo.字段");
    assert_eq!(cache.get(&pool, 0).unwrap().as_ref(), "");
    assert!(Arc::ptr_eq(&first, &cache.get(&pool, 4095).unwrap()));
    let StringCache::Sparse(slots) = &cache.cache else { panic!("expected sparse body cache") };
    assert_eq!(slots.len(), 2);
}

#[test]
fn dense_and_sparse_caches_preserve_import_diagnostics_and_identity() {
    let pool = ["Demo.Remote"];
    let mut ids = IdMap::for_lazy(&pool, &[], &[]);
    for mut cache in [SharedStrPool::new(pool.len()), SharedStrPool::for_body()] {
        let method = ids.resolve_method(IMPORT_BASE_TOKEN, &mut cache).unwrap();
        let ty = ids.resolve_type(IMPORT_BASE_TOKEN, &mut cache).unwrap();
        assert_eq!(method.as_ref(), "Demo.Remote");
        assert!(Arc::ptr_eq(&method, &ty));
        let unresolved = ids.resolve_type(UNRESOLVED_TOKEN, &mut cache).unwrap();
        assert_eq!(unresolved.as_ref(), "<unresolved>");
        let err = ids.resolve_method(IMPORT_BASE_TOKEN + 1, &mut cache).unwrap_err();
        assert_eq!(err.to_string(), "string pool index 1 out of range");
        assert!(cache.get(&pool, u32::MAX).is_err());
    }
}

#[test]
fn single_segment_entries_point_into_input() {
    let bytes = [
        2, 0, 0, 0, 3, b'S', b't', b'd', 1, b'T',
        3, 0, 0, 0, 0, 1, 1, 2, 0, 1,
    ];
    let strings = read_strs(&bytes).unwrap();
    assert_eq!(strings.len(), 3);
    assert_eq!(strings[0], "");
    assert!(matches!(strings[1], Cow::Borrowed(value) if value.as_ptr() == bytes[9..].as_ptr()));
    assert!(matches!(&strings[2], Cow::Owned(value) if value == "Std.T"));
    assert_eq!(read_strs_at(&bytes, &[2, 1, 2], None).unwrap(), ["Std.T", "T", "Std.T"]);
}
