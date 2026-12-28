//! add-pause-budget-nursery: the cost model is a pure function of what a minor reports, so these
//! drive it directly — no heap, no collection.

use super::*;

const MIB: u64 = 1024 * 1024;

/// One minor: `scanned` young entries cost `pause_us`, `survivors` stay listed, and `grown` bytes
/// were allocated since the previous one.
fn sample(pause_us: u64, scanned: u64, survivors: u64, grown: u64, used: &mut u64) -> MinorSample {
    let used_before = *used + grown;
    let s = MinorSample { pause_us, scanned, survivors, used_before, used_after: *used, mutators: 1 };
    s
}

#[test]
fn it_converges_on_the_nursery_the_budget_buys() {
    // 60 ns an entry (the measured shape), ~48 B of allocation per entry, no survivors:
    // a 10 ms budget buys ~166 k entries ≈ 8 MiB.
    let b = PauseBudget::new(10_000);
    let mut used = 8 * MIB;
    let mut nursery = 16 * MIB;
    for _ in 0..24 {
        let entries = nursery / 48;
        nursery = b.observe(sample(entries * 60 / 1000, entries, 0, nursery, &mut used), nursery, Bounds::BYTES).expect("adaptive");
    }
    assert!((7 * MIB..=9 * MIB).contains(&nursery), "expected ~8 MiB, got {nursery}");
}

#[test]
fn survivors_already_on_the_bill_shrink_the_headroom() {
    // Same cost per entry, but 150 k entries are already listed against a 166 k budget: only the
    // remaining ~16 k may be allocated, so the nursery must come down hard.
    let b = PauseBudget::new(10_000);
    let mut used = 0;
    let mut nursery = 16 * MIB;
    for _ in 0..10 {
        let entries = 150_000 + nursery / 48;
        nursery = b.observe(sample(entries * 60 / 1000, entries, 150_000, nursery, &mut used), nursery, Bounds::BYTES)
            .expect("adaptive");
    }
    assert_eq!(nursery, MIN_NURSERY, "a young list that big leaves no headroom");
}

#[test]
fn it_grows_slowly_and_shrinks_fast() {
    assert_eq!(PauseBudget::next_nursery(64 * MIB, 16 * MIB, Bounds::BYTES), 18 * MIB, "grow at most +1/8");
    assert_eq!(PauseBudget::next_nursery(MIN_NURSERY, 16 * MIB, Bounds::BYTES), 8 * MIB, "shrink at most -1/2");
}

#[test]
fn a_cheap_young_set_stops_at_the_ceiling_and_an_expensive_one_at_the_floor() {
    assert_eq!(PauseBudget::next_nursery(u64::MAX, MAX_NURSERY, Bounds::BYTES), MAX_NURSERY);
    assert_eq!(PauseBudget::next_nursery(0, MIN_NURSERY, Bounds::BYTES), MIN_NURSERY);
}

#[test]
fn a_zero_target_leaves_the_nursery_alone() {
    let b = PauseBudget::new(0);
    let mut used = 0;
    assert!(!b.enabled());
    assert_eq!(b.observe(sample(50_000, 500_000, 0, 16 * MIB, &mut used), 16 * MIB, Bounds::BYTES), None);
}

#[test]
fn a_collection_that_scanned_nothing_teaches_nothing() {
    let b = PauseBudget::new(10_000);
    let mut used = 0;
    assert_eq!(b.observe(sample(5_000, 0, 0, 16 * MIB, &mut used), 16 * MIB, Bounds::BYTES), None);
    assert_eq!(b.cost_ns_per_entry(), 0, "the model must not learn from it");
}

#[test]
fn low_survival_small_live_set_caps_nursery_footprint() {
    let b = PauseBudget::new(10_000);
    let mut used = 1 * MIB;
    let mut nursery = 4 * MIB;
    for _ in 0..32 {
        // Very cheap minor (5 ns/entry), 0 survivors, 64 B/entry.
        let entries = nursery / 64;
        nursery = b
            .observe(sample((entries * 5 / 1000).max(1), entries, 0, nursery, &mut used), nursery, Bounds::BYTES)
            .expect("adaptive");
    }
    assert_eq!(nursery, 4 * MIB, "low-survival small-object churn must cap at 4 MiB");
}

#[test]
fn first_minor_high_survival_jumps_to_default_nursery() {
    let b = PauseBudget::new(10_000);
    let mut used = 4 * MIB;
    let nursery = 4 * MIB;
    let entries = nursery / 64;
    let next = b
        .observe(sample((entries * 50 / 1000).max(1), entries, entries / 10, nursery, &mut used), nursery, Bounds::BYTES)
        .expect("adaptive");
    assert_eq!(next, 16 * MIB, "high-survival first minor must jump straight to 16 MiB");
}

#[test]
fn low_survival_oversize_allocations_scale_past_cap() {
    let b = PauseBudget::new(10_000);
    let mut used = 1 * MIB;
    let mut nursery = 16 * MIB;
    for _ in 0..32 {
        // Oversize buffers (128 KiB/entry, bpe > 64 KiB), 0 survivors.
        let entries = (nursery / (128 * 1024)).max(1);
        nursery = b
            .observe(sample((entries * 50 / 1000).max(1), entries, 0, nursery, &mut used), nursery, Bounds::BYTES)
            .expect("adaptive");
    }
    assert!(nursery > 16 * MIB, "oversize streaming allocations should scale past 16 MiB, got {nursery}");
}

#[test]
fn low_survival_large_live_set_scales_past_cap() {
    let b = PauseBudget::new(10_000);
    let mut used = 24 * MIB;
    let mut nursery = 16 * MIB;
    for _ in 0..32 {
        // Large live set (24 MiB > 8 MiB threshold), low survival, small objects.
        let entries = nursery / 64;
        nursery = b
            .observe(sample((entries * 5 / 1000).max(1), entries, 0, nursery, &mut used), nursery, Bounds::BYTES)
            .expect("adaptive");
    }
    assert!(nursery > 16 * MIB, "large live-set workload should scale past 16 MiB, got {nursery}");
}

#[test]
fn higher_survival_scales_past_low_survival_cap() {
    let b = PauseBudget::new(10_000);
    let mut used = 16 * MIB;
    let mut nursery = 16 * MIB;
    for _ in 0..32 {
        let entries = nursery / 64;
        // 10% survival (>5% threshold) should not be capped at 16 MiB.
        let survivors = entries / 10;
        nursery = b
            .observe(sample((entries * 5 / 1000).max(1), entries, survivors, nursery, &mut used), nursery, Bounds::BYTES)
            .expect("adaptive");
    }
    assert!(nursery > 16 * MIB, "higher-survival workload should scale past 16 MiB, got {nursery}");
}

#[test]
fn multi_mutator_low_survival_scales_past_cap() {
    let b = PauseBudget::new(10_000);
    let mut used = 1 * MIB;
    let mut nursery = 16 * MIB;
    for _ in 0..32 {
        let entries = nursery / 64;
        let mut s = sample((entries * 5 / 1000).max(1), entries, 0, nursery, &mut used);
        s.mutators = 4;
        nursery = b.observe(s, nursery, Bounds::BYTES).expect("adaptive");
    }
    assert!(
        nursery > 16 * MIB,
        "multi-mutator workload should scale past 16 MiB cap to amortize STW barriers, got {nursery}"
    );
}

#[test]
fn low_byte_survival_with_small_live_setup_graph_stays_compact() {
    let b = PauseBudget::new(10_000);
    // Mimics json.stringify / list_append: 250 small live setup objects (~75 KiB) in the
    // young list alongside 2,000 short-lived ~2 KiB buffers (4 MiB grown, 1.8% byte survival
    // but 11% entry survival). Must stay capped at 4 MiB rather than jumping to 16 MiB.
    let s = MinorSample {
        pause_us: 400,
        scanned: 2_250,
        survivors: 250,
        used_before: 4 * MIB + 75 * 1024,
        used_after: 75 * 1024,
        mutators: 1,
    };
    let next = b.observe(s, 4 * MIB, Bounds::BYTES).expect("adaptive");
    assert_eq!(next, 4 * MIB, "low byte-survival churn should stay capped at 4 MiB, got {next}");
}
