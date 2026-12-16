use super::*;

#[test]
fn empty_full_snapshot_starts_with_full_coverage() {
    let snap = HeapSnapshot::empty_full(1234);
    assert_eq!(snap.coverage, SnapshotCoverage::Full);
    assert_eq!(snap.timestamp_us, 1234);
    assert_eq!(snap.total_objects, 0);
    assert_eq!(snap.total_bytes, 0);
}

#[test]
fn record_aggregates_counts_and_bytes_by_type() {
    let mut snap = HeapSnapshot::empty_full(0);
    snap.record("Outer", 64);
    snap.record("Inner", 24);
    snap.record("Inner", 32);
    assert_eq!(snap.total_objects, 3);
    assert_eq!(snap.total_bytes, 120);
    assert_eq!(snap.objects_by_type.get("Outer").map(|s| (s.count, s.bytes)), Some((1, 64)));
    assert_eq!(snap.objects_by_type.get("Inner").map(|s| (s.count, s.bytes)), Some((2, 56)));
}
