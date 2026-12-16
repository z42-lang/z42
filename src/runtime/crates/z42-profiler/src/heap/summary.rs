//! Type-count and byte summary aggregation (pure, zero Core dependency).
use super::types::{HeapSnapshot, SnapshotCoverage};

impl HeapSnapshot {
    /// Construct an empty full-coverage snapshot stamped with `timestamp_us`.
    pub fn empty_full(timestamp_us: u64) -> Self {
        Self {
            coverage: SnapshotCoverage::Full,
            timestamp_us,
            ..Default::default()
        }
    }

    /// Record one live object/array of `type_name` and `size` bytes.
    pub fn record(&mut self, type_name: &str, size: u64) {
        let entry = self.objects_by_type.entry(type_name.to_owned()).or_default();
        entry.count += 1;
        entry.bytes += size;
        self.total_objects += 1;
        self.total_bytes += size;
    }
}

#[cfg(test)]
#[path = "summary_tests.rs"]
mod summary_tests;
