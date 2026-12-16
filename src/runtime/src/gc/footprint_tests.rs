use super::*;

#[test]
fn malloc_size_follows_the_bins() {
    assert_eq!(malloc_size(0), 0);
    assert_eq!(malloc_size(1), 8);
    assert_eq!(malloc_size(17), 24);
    assert_eq!(malloc_size(64), 64);
    assert_eq!(malloc_size(65), 80);
    assert_eq!(malloc_size(80), 80);
    assert_eq!(malloc_size(129), 160);
    assert_eq!(malloc_size(18432), 20480);
    assert_eq!(malloc_size(65536), 65536);
}

#[test]
fn occupied_excludes_the_pool_and_never_underflows() {
    let f = Footprint::default();
    f.charge(1000);
    f.pool(300, true);
    assert_eq!(f.occupied(), 700);
    f.pool(300, false);
    f.credit(5000);
    assert_eq!(f.committed(), 0);
    f.apply(-1);
    f.apply(42);
    assert_eq!(f.committed(), 42);
}
