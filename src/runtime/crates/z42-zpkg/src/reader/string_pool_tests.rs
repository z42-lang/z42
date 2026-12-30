use super::*;

#[test]
fn lazy_strings_preserve_entry_boundaries_and_indices() {
    let entries = ["", "Demo.字段", "β", "", "β", "a\0b", ""];
    let pool = LazyStrings::new(&entries);
    assert_eq!(pool.len(), entries.len());
    assert!(pool.iter().eq(entries));
    for (index, text) in entries.iter().enumerate() {
        assert_eq!(pool.lookup(index), Some(*text));
        assert!(pool.contains(text));
    }
    assert!(!pool.contains("字段"));
    assert!(!pool.contains("Demo.字段β"));
    assert_eq!(pool.lookup(pool.len()), None);
    assert_eq!(pool.lookup(usize::MAX), None);

    let empty = LazyStrings::new(&[] as &[&str]);
    assert_eq!(empty.len(), 0);
    assert!(!empty.contains(""));
    assert_eq!(empty.lookup(0), None);
}

#[test]
fn only_lazy_bodies_above_the_dense_budget_switch_to_sparse_storage() {
    let limit = MAX_DENSE_BODY_SLOTS;
    assert!(matches!(SharedStrPool::for_body(limit).cache, StringCache::Dense(_)));
    assert!(matches!(SharedStrPool::for_body(limit + 1).cache, StringCache::Sparse(_)));
    assert!(matches!(SharedStrPool::for_body(usize::MAX).cache, StringCache::Sparse(_)));
    assert!(matches!(SharedStrPool::new(limit + 1).cache, StringCache::Dense(_)));
}

#[test]
fn sparse_body_cache_only_interns_referenced_indices() {
    let mut pool = vec![""; MAX_DENSE_BODY_SLOTS + 1];
    let last = (pool.len() - 1) as u32;
    pool[last as usize] = "Demo.字段";
    let pool = LazyStrings::new(&pool);
    let mut cache = SharedStrPool::for_body(pool.len());
    let StringCache::Sparse(slots) = &cache.cache else { panic!("expected sparse body cache") };
    assert_eq!(slots.capacity(), 0);
    let first = cache.get(&pool, last).unwrap();
    assert_eq!(first.as_ref(), "Demo.字段");
    assert_eq!(cache.get(&pool, 0).unwrap().as_ref(), "");
    assert!(Arc::ptr_eq(&first, &cache.get(&pool, last).unwrap()));
    let StringCache::Sparse(slots) = &cache.cache else { panic!("expected sparse body cache") };
    assert_eq!(slots.len(), 2);
}

#[test]
fn dense_and_sparse_caches_preserve_import_diagnostics_and_identity() {
    for len in [1, MAX_DENSE_BODY_SLOTS + 1] {
        let mut pool = vec![""; len];
        pool[0] = "Demo.Remote";
        let pool = LazyStrings::new(&pool);
        let empty = LazyStrings::empty();
        let mut ids = IdMap::for_lazy(&pool, &empty, &empty);
        let mut cache = SharedStrPool::for_body(pool.len());
        let method = ids.resolve_method(IMPORT_BASE_TOKEN, &mut cache).unwrap();
        let ty = ids.resolve_type(IMPORT_BASE_TOKEN, &mut cache).unwrap();
        assert_eq!(method.as_ref(), "Demo.Remote");
        assert!(Arc::ptr_eq(&method, &ty));
        let unresolved = ids.resolve_type(UNRESOLVED_TOKEN, &mut cache).unwrap();
        assert_eq!(unresolved.as_ref(), "<unresolved>");
        let err = ids.resolve_method(IMPORT_BASE_TOKEN + len as u32, &mut cache).unwrap_err();
        assert_eq!(err.to_string(), format!("string pool index {len} out of range"));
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
