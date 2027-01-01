use crate::vm::VmContext;

#[test]
fn plan_reclaim_rebuilds_dedup_index_after_most_entries_leave() {
    let mut pending = super::PendingPlans::default();
    let live: Vec<_> = (1..=super::PendingPlans::LINEAR_LIMIT).collect();
    for id in 1..=live.len() * 4 {
        assert!(pending.insert(id, id as u64));
    }
    let mut ready = Vec::new();
    pending.collect(&live, None, &mut ready);
    assert_eq!(ready.len(), live.len() * 3);
    assert_eq!(pending.ids.capacity(), 0);
    assert!(!pending.insert(0, 1));
    assert!(pending.insert(0, ready[0]));
    assert_eq!(pending.ids.len(), live.len() + 1);
}

#[test]
fn plan_reclaim_keeps_first_address_and_defers_only_active_ids() {
    let vm = VmContext::new();
    let exec = vm.core().exec();
    assert!(!exec.has_pending_plan_reclaim());
    for id in 1..=4096 {
        exec.enqueue_plan_reclaim(id * 16, id as u64);
        exec.enqueue_plan_reclaim(0, id as u64);
    }
    assert_eq!(exec.pending_plan_reclaim_len(), 4096);
    let mut active: Vec<_> = (1..=4096).rev().step_by(2).map(|i| i * 16).collect();
    active.push(32);
    exec.reclaim_inactive_plans(&active);
    assert!(exec.has_pending_plan_reclaim());
    assert_eq!(exec.pending_plan_reclaim_len(), 2048);
    exec.enqueue_plan_reclaim(0, 2);
    exec.enqueue_plan_reclaim(32, 1);
    exec.reclaim_inactive_plans(&[32]);
    assert_eq!(exec.pending_plan_reclaim_len(), 2);
    {
        let pending = &exec.pending_plan_reclaim.lock().root;
        assert_eq!(pending.ids.capacity(), 0);
        assert!(pending.entries.capacity() <= super::PendingPlans::LINEAR_LIMIT);
    }
    exec.reclaim_inactive_plans(&[]);
    assert!(!exec.has_pending_plan_reclaim());
    assert_eq!(exec.pending_plan_reclaim_len(), 0);
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_plan_reclaim() {
    let vm = VmContext::new();
    let exec = vm.core().exec();
    // No backend programs are installed. Measure queue work per batch.
    for (count, live, rounds) in [
        (1, 0, 10000),
        (8, 4, 3000),
        (64, 32, 500),
        (4096, 0, 1),
        (4096, 1, 1),
        (4096, 2048, 1),
        (4096, 4096, 1),
    ] {
        let active: Vec<_> = (1..=live).rev().map(|i| i * 16).collect();
        let mut enqueue = 0;
        let mut scan = 0;
        for _ in 0..rounds {
            let start = std::time::Instant::now();
            for id in 1..=count {
                exec.enqueue_plan_reclaim(id * 16, id as u64);
                exec.enqueue_plan_reclaim(id * 16, id as u64);
            }
            enqueue += start.elapsed().as_nanos();
            let start = std::time::Instant::now();
            exec.reclaim_inactive_plans(&active);
            scan += start.elapsed().as_nanos();
            assert_eq!(exec.pending_plan_reclaim_len(), live);
            if live != 0 {
                exec.reclaim_inactive_plans(&[]);
            }
        }
        println!(
            "queue_{count}_{live} {} {}",
            enqueue / rounds,
            scan / rounds
        );
    }
}
