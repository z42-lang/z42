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
    assert_eq!(unsafe { &*pool.free.get() }.small.len(), CAP);
}

/// Owner-thread observations of register payload capacity only. Neither the
/// free-list header nor allocator overhead is part of the idle byte budget.
fn idle(pool: &RegPool) -> (usize, usize) {
    // SAFETY: the test owns this pool and never mutates it during the walk.
    let idle = unsafe { &*pool.free.get() };
    let free = &idle.files;
    assert_eq!(idle.slots, free.iter().map(Vec::capacity).sum::<usize>());
    assert!(free.iter().all(Vec::is_empty));
    let bytes = free.iter().chain(&idle.small).map(|v| v.capacity() * size_of::<Value>()).sum();
    (bytes, free.last().or_else(|| idle.small.last()).map_or(0, Vec::capacity))
}

#[derive(Debug, Default)]
struct Phase {
    peak_active_bytes: usize,
    peak_idle_bytes: usize,
    end_idle_bytes: usize,
    hits: usize,
    fresh: usize,
    grows: usize,
    discarded: usize,
}

// Count register payload allocations separately from growth of reused files.
// Inspect the owner-only lists outside timed probes, without production counters.
fn exercise(pool: &RegPool, large_budget: usize, depth: usize, width: usize, rounds: usize) -> Phase {
    assert!(width > 0);
    let mut phase = Phase { peak_idle_bytes: idle(pool).0, ..Phase::default() };
    let mut stack = Vec::with_capacity(depth);
    for _ in 0..rounds {
        // Hold the entire recursion live, then return register files in LIFO order.
        let mut active = 0;
        for _ in 0..depth {
            // SAFETY: the test is the sole pool owner.
            let free = unsafe { &*pool.free.get() };
            let previous = match width {
                1..=SMALL => free.small.last(),
                _ if width <= MAX_FILE => free.files.last(),
                _ => None,
            }.map_or(0, Vec::capacity);
            let mut regs = pool.take(width);
            assert_eq!(regs.len(), width);
            assert!(regs.iter().all(|v| matches!(v, Value::Null)));
            phase.fresh += usize::from(previous == 0);
            phase.hits += usize::from(previous >= width);
            phase.grows += usize::from(previous != 0 && regs.capacity() > previous);
            active += regs.capacity() * size_of::<Value>();
            regs.fill(Value::I64(7));
            stack.push(regs);
        }
        phase.peak_active_bytes = phase.peak_active_bytes.max(active);
        while let Some(regs) = stack.pop() {
            let before = idle(pool).0;
            pool.give_with_large_budget(regs, large_budget);
            phase.end_idle_bytes = idle(pool).0;
            phase.discarded += usize::from(before == phase.end_idle_bytes);
            phase.peak_idle_bytes = phase.peak_idle_bytes.max(phase.end_idle_bytes);
        }
    }
    phase
}

// Hold both the small-file reservation and the single-file cap constant.
fn wide_slots(mib: usize) -> usize {
    mib * 1024 * 1024 / size_of::<Value>() - CAP * SMALL
}

#[test]
fn register_pool_capacity_after_wide_recursion_and_shallow_calls() {
    assert_eq!(wide_slots(2), LARGE_BUDGET);
    for mib in [1, 2, 4] {
        let pool = RegPool::default();
        let budget = wide_slots(mib);
        let first = exercise(&pool, budget, 64, 4096, 1);
        let shallow = exercise(&pool, budget, 1, 8, 128);
        let again = exercise(&pool, budget, 64, 4096, 1);
        assert_eq!(first.fresh, 64);
        assert_eq!(first.peak_idle_bytes, budget * size_of::<Value>());
        assert!(first.peak_idle_bytes < first.peak_active_bytes);
        assert_eq!((shallow.fresh, shallow.hits, shallow.grows), (1, 127, 0));
        assert_eq!(again.hits, budget / 4096);
        assert_eq!(again.fresh, first.discarded);
        assert_eq!(again.fresh + again.hits, 64);
        assert_eq!(again.grows, 0);
        assert_eq!(again.peak_active_bytes, first.peak_active_bytes);
        assert_eq!(again.end_idle_bytes, shallow.end_idle_bytes);

        let oversized = exercise(&pool, budget, 1, MAX_FILE + 1, 1);
        assert_eq!((oversized.fresh, oversized.hits, oversized.grows), (1, 0, 0));
        assert_eq!(oversized.end_idle_bytes, again.end_idle_bytes);
        let grown = exercise(&pool, budget, 1, 4097, 1);
        assert_eq!((grown.fresh, grown.hits, grown.grows), (0, 0, 1));
    }
}

// Run each case in a fresh process. RSS includes allocator retention and the
// test harness; the exact pool payload is reported separately by each phase.
#[cfg(target_os = "linux")]
fn measure_budget(mib: usize) {
    fn rss_kib() -> Option<usize> {
        std::fs::read_to_string("/proc/self/status").ok()?.lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))?
            .split_whitespace().next()?.parse().ok()
    }

    let pool = RegPool::default();
    let budget = wide_slots(mib);
    let before = rss_kib();
    let first = exercise(&pool, budget, 64, 4096, 1);
    let shallow = exercise(&pool, budget, 1, 8, 128);
    let after = rss_kib();
    let again = exercise(&pool, budget, 64, 4096, 1);
    println!("budget={mib} MiB rss_kib={before:?}->{after:?} first={first:?} shallow={shallow:?} repeat={again:?}");
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "run individually with --ignored --nocapture"]
fn vm_cost_register_budget_1mib() { measure_budget(1); }

#[cfg(target_os = "linux")]
#[test]
#[ignore = "run individually with --ignored --nocapture"]
fn vm_cost_register_budget_2mib() { measure_budget(2); }

#[cfg(target_os = "linux")]
#[test]
#[ignore = "run individually with --ignored --nocapture"]
fn vm_cost_register_budget_4mib() { measure_budget(4); }

#[test]
fn prepared_files_cover_ref_arguments_osr_truncation_and_reuse() {
    let pool = RegPool::default();
    let reference = Value::Ref { idx: 1, frame_id: 17 };
    let values = [reference, Value::I64(42)];
    let regs = pool.prepare(4, CallArgs::Receiver {
        receiver: reference, regs: &values, indices: &[1, 0],
    }).unwrap();
    assert_eq!(regs, [reference, values[1], reference, Value::Null]);
    pool.give(regs);
    let regs = pool.prepare(4, CallArgs::Registers { regs: &values, indices: &[1] }).unwrap();
    assert_eq!(pool.prepare(2, CallArgs::Values(&[])).unwrap(), [Value::Null; 2]);
    assert_eq!(regs, [values[1], Value::Null, Value::Null, Value::Null]);
    assert_eq!(pool.prepare(1, CallArgs::Values(&values)).unwrap(), [reference]);
    assert!(pool.prepare(2, CallArgs::Registers { regs: &values, indices: &[1, 2] }).is_err());
    assert!(pool.take(2).iter().all(|v| matches!(v, Value::Null)));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_register_calls() {
    for widths in [[8, 8], [8, 512], [512, 8]] {
        let pool = RegPool::default();
        let start = std::time::Instant::now();
        for _ in 0..100_000 {
            let a = pool.take(widths[0]);
            let b = pool.take(widths[1]);
            pool.give(std::hint::black_box(b));
            pool.give(std::hint::black_box(a));
        }
        println!("registers {widths:?} {:?} idle={}", start.elapsed(), idle(&pool).0);
    }
}

#[test]
fn idle_budget_uses_capacity_and_is_restored_on_checkout() {
    let pool = RegPool::default();
    pool.give(Vec::with_capacity(MAX_FILE + 1));
    assert_eq!(idle(&pool).0, 0);
    for _ in 0..12 {
        pool.give(Vec::with_capacity(MAX_FILE));
    }
    let bytes = LARGE_BUDGET * size_of::<Value>();
    assert_eq!(idle(&pool).0, bytes);
    let regs = pool.take(SMALL + 1);
    assert_eq!(idle(&pool).0, bytes - MAX_FILE * size_of::<Value>());
    pool.give(regs);
    assert_eq!(idle(&pool).0, bytes);
}

/// A fixed-depth experiment only. Growing this Vec would invalidate addresses
/// held by GC and compiled frames, so it must never be published to either.
#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_contiguous_frames() {
    use std::hint::black_box;
    for (depth, width) in [(8, 32), (64, 32), (8, 512)] {
        let pool = RegPool::default();
        let mut files = Vec::with_capacity(depth);
        let mut stack = Vec::with_capacity(depth * width);
        for contiguous in [false, true] {
            let start = std::time::Instant::now();
            for _ in 0..(200_000 / depth) {
                for _ in 0..depth {
                    if contiguous {
                        let base = stack.len();
                        stack.resize(base + width, Value::Null);
                        black_box(&mut stack[base..]);
                    } else {
                        let mut file = pool.take(width);
                        black_box(&mut file[..]);
                        files.push(file);
                    }
                }
                for _ in 0..depth {
                    if contiguous {
                        stack.truncate(stack.len() - width);
                    } else {
                        pool.give(files.pop().unwrap());
                    }
                }
            }
            println!("depth={depth} width={width} contiguous={contiguous} {:?}", start.elapsed());
        }
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_class_growth() {
    for (start_width, end_width, rounds) in [(40, SMALL, 200_000), (MAX_FILE * 3 / 4, MAX_FILE, 2000)] {
        let start = std::time::Instant::now();
        let mut retained = 0;
        for _ in 0..rounds {
            let pool = RegPool::default();
            for width in [start_width, end_width, start_width] {
                pool.give(std::hint::black_box(pool.take(width)));
            }
            retained += idle(&pool).0;
        }
        println!("growth {start_width}..{end_width} {:?} idle={}", start.elapsed(), retained / rounds);
    }
}

#[test]
fn growing_pooled_files_respects_their_capacity_class() {
    for limit in [SMALL, MAX_FILE] {
        let pool = RegPool::default();
        let width = limit * 3 / 4;
        pool.give(pool.take(width));
        let regs = pool.prepare(width + 1, CallArgs::Values(&[Value::I64(7)])).unwrap();
        assert_eq!(regs[0], Value::I64(7));
        assert!(regs[1..].iter().all(|v| matches!(v, Value::Null)));
        assert!(regs.capacity() <= limit);
        let ptr = regs.as_ptr();
        pool.give(regs);
        let reused = pool.take(width);
        assert_eq!(reused.as_ptr(), ptr);
        assert!(reused.iter().all(|v| matches!(v, Value::Null)));
    }
}

#[test]
fn oversized_request_leaves_the_wide_pool_untouched() {
    let pool = RegPool::default();
    pool.give(pool.take(SMALL + 1));
    let before = idle(&pool);
    let oversized = pool.take(MAX_FILE + 1);
    assert_eq!(idle(&pool), before);
    pool.give(oversized);
    assert_eq!(idle(&pool), before);
}

#[test]
fn gather_respects_frame_width_and_recycles_on_invalid_index() {
    let pool = RegPool::default();
    let values = [Value::I64(9)];
    let args = CallArgs::Receiver { receiver: Value::Bool(true), regs: &values, indices: &[0, 0, 1] };
    for width in 0..=3 {
        let regs = pool.prepare(width, args).unwrap();
        assert_eq!(regs, [Value::Bool(true), values[0], values[0]][..width]);
        pool.give(regs);
    }
    for width in [4, SMALL + 1] {
        pool.give(pool.take(width));
        let before = idle(&pool);
        assert_eq!(pool.prepare(width, args).unwrap_err().to_string(), "undefined register %1");
        assert_eq!(idle(&pool), before);
        assert_eq!(pool.take(width), vec![Value::Null; width]);
    }
}
