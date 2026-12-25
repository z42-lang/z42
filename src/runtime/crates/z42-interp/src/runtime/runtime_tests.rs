use super::*;

#[test]
fn fast_id_table_handles_inline_and_overflow_segments_and_module_guard() {
    let table = FastIdTable::new();
    let m1 = 0x1000usize as ModuleHandle;
    let m2 = 0x2000usize as ModuleHandle;
    let p0 = 0x1110usize as *const PreparedPlan;
    let p300 = 0x2220usize as *const PreparedPlan;
    let p65535 = 0x3330usize as *const PreparedPlan;

    assert_eq!(table.get(m1, 0), None);
    table.insert(m1, 0, p0);
    table.insert(m1, 300, p300);
    let limit = z42_rs::engine::seg_table::SegPtrTable::<PreparedPlan>::LIMIT;
    table.insert(m1, (limit - 1) as u32, p65535);
    // Out-of-range id is safely ignored.
    table.insert(m1, limit as u32, p0);
    // Secondary module never overwrites the primary module's slots.
    table.insert(m2, 0, p300);

    assert_eq!(table.get(m1, 0), Some(p0));
    assert_eq!(table.get(m1, 1), None);
    assert_eq!(table.get(m1, 300), Some(p300));
    assert_eq!(table.get(m1, (limit - 1) as u32), Some(p65535));
    assert_eq!(table.get(m1, limit as u32), None);
    assert_eq!(table.get(m2, 0), None);
}
