use super::Str;

// These tests run without a VM → `Str::new` takes the leaked-block fallback
// (no ambient heap). They validate content/identity semantics, not GC lifetime
// (that is covered by `gc::var_region` + e2e). The Miri gate is `gc::var_region`,
// so the intentional leaks here are not leak-checked.

#[test]
fn round_trips_content_and_len() {
    let s = Str::new("hello 世界");
    assert_eq!(s.as_str(), "hello 世界");
    assert_eq!(s.len(), "hello 世界".len());
    assert_eq!(&*s, "hello 世界");
    assert_eq!(s, Str::from("hello 世界"));
}

#[test]
fn empty_string_is_valid() {
    let s = Str::new("");
    assert!(s.is_empty());
    assert_eq!(s.len(), 0);
    assert_eq!(s.as_str(), "");
}

#[test]
fn clone_shares_same_block() {
    let a = Str::new("shared");
    let b = a.clone();
    // Clone copies the handle → same backing block (allocation identity).
    assert_eq!(a.as_ptr(), b.as_ptr());
    assert_eq!(a.as_str(), b.as_str());
}

#[test]
fn distinct_allocs_have_distinct_identity() {
    let a = Str::new("dup");
    let b = Str::new("dup");
    // Equal content, but separate allocations → distinct identity pointers.
    assert_eq!(a, b);
    assert_ne!(a.as_ptr(), b.as_ptr());
}

#[test]
fn equality_and_ordering_by_content() {
    assert_eq!(Str::new("abc"), Str::new("abc"));
    assert_ne!(Str::new("abc"), Str::new("abd"));
    assert!(Str::new("abc") < Str::new("abd"));
}

#[test]
fn hashes_like_str() {
    use std::collections::HashMap;
    let mut m: HashMap<Str, i32> = HashMap::new();
    m.insert(Str::new("key"), 42);
    // Borrow<str> lets `&str` look up a `Str` key.
    assert_eq!(m.get("key"), Some(&42));
}
