use super::{SegPtrTable, SparseSegTable};
use core::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn sparse_seg_table_get_and_init_across_segments() {
    let table: SparseSegTable<AtomicUsize> = SparseSegTable::new();
    let limit = SparseSegTable::<AtomicUsize>::LIMIT;
    assert_eq!(limit, 4_194_304);
    assert!(table.get(0).is_none());
    assert!(table.get(64).is_none());
    assert!(table.get(262_144).is_none());
    assert!(table.get(limit).is_none());
    assert!(table.get_or_init(limit).is_none());

    let s0 = table.get_or_init(0).unwrap();
    s0.store(11, Ordering::Relaxed);
    let s64 = table.get_or_init(64).unwrap();
    s64.store(22, Ordering::Relaxed);
    let s_mid = table.get_or_init(262_144).unwrap();
    s_mid.store(33, Ordering::Relaxed);
    let last = table.get_or_init(limit - 1).unwrap();
    last.store(44, Ordering::Relaxed);

    assert_eq!(table.get(0).unwrap().load(Ordering::Relaxed), 11);
    assert_eq!(table.get(64).unwrap().load(Ordering::Relaxed), 22);
    assert_eq!(table.get(262_144).unwrap().load(Ordering::Relaxed), 33);
    assert_eq!(table.get(limit - 1).unwrap().load(Ordering::Relaxed), 44);
    assert_eq!(table.get(1).unwrap().load(Ordering::Relaxed), 0);
}

#[test]
fn seg_ptr_table_low_high_and_oob() {
    let table: SegPtrTable<u32> = SegPtrTable::new();
    let limit = SegPtrTable::<u32>::LIMIT;
    assert_eq!(limit, 16_777_216);
    let v0: u32 = 100;
    let v256: u32 = 200;
    let v_beyond_old_cap: u32 = 250;
    let v_last: u32 = 300;

    assert!(table.get(0).is_none());
    assert!(table.get(256).is_none());
    assert!(table.get(65_536).is_none());
    assert!(table.get(limit).is_none());

    table.insert(0, &v0 as *const u32);
    table.insert(256, &v256 as *const u32);
    table.insert(65_536, &v_beyond_old_cap as *const u32);
    table.insert(limit - 1, &v_last as *const u32);
    // Out-of-bounds inserts are ignored cleanly.
    table.insert(limit, &v0 as *const u32);

    assert_eq!(table.get(0), Some(&v0 as *const u32));
    assert_eq!(table.get(256), Some(&v256 as *const u32));
    assert_eq!(table.get(65_536), Some(&v_beyond_old_cap as *const u32));
    assert_eq!(table.get(limit - 1), Some(&v_last as *const u32));
    assert!(table.get(limit).is_none());
}
