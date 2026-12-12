use super::*;
use std::mem::size_of;

#[test]
fn take_is_all_null_even_after_a_used_file_was_returned() {
    let pool = RegPool::default();
    let mut regs = pool.take(4);
    regs[0] = Value::I64(7);
    regs[3] = Value::Bool(true);
    let cap = regs.capacity();
    pool.give(regs);

    let again = pool.take(6);
    assert!(again.capacity() >= cap);
    assert_eq!(again.len(), 6);
    assert!(again.iter().all(|v| matches!(v, Value::Null)));
}

#[test]
fn take_shrinks_to_the_requested_length() {
    let pool = RegPool::default();
    pool.give(pool.take(16));
    assert_eq!(pool.take(2).len(), 2);
}

#[test]
fn pool_is_bounded() {
    let pool = RegPool::default();
    for _ in 0..(CAP + 10) {
        pool.give(vec![Value::Null; 1]);
    }
    // SAFETY: single-threaded test.
    assert_eq!(unsafe { &*pool.free.get() }.len(), CAP);
}

/// Owner-thread observations of register payload capacity only. Neither the
/// free-list header nor allocator overhead is part of the idle byte budget.
fn idle(pool: &RegPool) -> (usize, usize) {
    // SAFETY: the test owns this pool and never mutates it during the walk.
    let free = unsafe { &*pool.free.get() };
    assert!(free.iter().all(Vec::is_empty));
    let bytes = free.iter().map(|v| v.capacity() * size_of::<Value>()).sum();
    (bytes, free.last().map_or(0, Vec::capacity))
}

#[derive(Debug, Default)]
struct Phase {
    peak_active_bytes: usize,
    peak_idle_bytes: usize,
    end_idle_bytes: usize,
    fresh: usize,
    grows: usize,
    discarded: usize,
}

fn exercise(pool: &RegPool, limit: usize, depth: usize, width: usize, rounds: usize) -> Phase {
    let mut phase = Phase { peak_idle_bytes: idle(pool).0, ..Phase::default() };
    let mut stack = Vec::with_capacity(depth);
    for _ in 0..rounds {
        // Hold the entire recursion live, then return register files in LIFO order.
        let mut active = 0;
        for _ in 0..depth {
            let (_, previous) = idle(pool);
            let mut regs = pool.take(width);
            assert_eq!(regs.len(), width);
            assert!(regs.iter().all(|v| matches!(v, Value::Null)));
            phase.fresh += usize::from(previous == 0 && width > 0);
            phase.grows += usize::from(previous != 0 && regs.capacity() > previous);
            active += regs.capacity() * size_of::<Value>();
            regs.fill(Value::I64(7));
            stack.push(regs);
        }
        phase.peak_active_bytes = phase.peak_active_bytes.max(active);
        while let Some(regs) = stack.pop() {
            // Replay a capacity budget only in this experiment. Never change the
            // production pool or reject a register file while its frame is live.
            let bytes = regs.capacity() * size_of::<Value>();
            if bytes <= limit.saturating_sub(idle(pool).0) {
                pool.give(regs);
            } else {
                phase.discarded += 1;
            }
            phase.end_idle_bytes = idle(pool).0;
            phase.peak_idle_bytes = phase.peak_idle_bytes.max(phase.end_idle_bytes);
        }
    }
    phase
}

#[test]
fn register_pool_capacity_after_wide_recursion_and_shallow_calls() {
    const DEPTH: usize = 32;
    const WIDTH: usize = 4096;
    for limit in [usize::MAX, 512 * 1024] {
        let pool = RegPool::default();
        let first = exercise(&pool, limit, DEPTH, WIDTH, 1);
        let shallow = exercise(&pool, limit, 1, 8, 128);
        let again = exercise(&pool, limit, DEPTH, WIDTH, 1);
        println!("limit={limit} first={first:?} shallow={shallow:?} again={again:?}");
        assert_eq!(first.fresh, DEPTH);
        assert_eq!(shallow.fresh + shallow.grows, 0);
        assert_eq!(first.end_idle_bytes, shallow.end_idle_bytes);
        assert_eq!(again.fresh, first.discarded);
        assert_eq!(again.grows, 0);
        assert_eq!(again.peak_active_bytes, first.peak_active_bytes);
        assert_eq!(again.end_idle_bytes, first.end_idle_bytes);
        if limit == usize::MAX {
            assert_eq!(first.peak_active_bytes, first.end_idle_bytes);
            assert_eq!(again.fresh, 0);
        } else {
            assert!(first.peak_idle_bytes <= limit);
            assert!(first.end_idle_bytes < first.peak_active_bytes);
            assert!(again.fresh > 0);
        }
    }
}
