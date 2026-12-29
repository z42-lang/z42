#[test]
fn monotonic_us_never_goes_back() {
    let a = super::monotonic_us();
    let b = super::monotonic_us();
    assert!(b >= a);
    let (c, d) = (super::monotonic_ns(), super::monotonic_ns());
    assert!(d >= c);
}

#[test]
fn wall_clock_is_after_2020() {
    assert!(super::wall_unix_ms() > 1_577_836_800_000);
}

#[test]
fn process_cpu_accounts_for_worker_threads() {
    let start = super::process_cpu_ns().unwrap();
    assert!(start >= 0);
    // The calling thread waits. A thread-local CPU clock would miss the work.
    let worker = std::thread::spawn(|| {
        let before = super::process_cpu_ns().unwrap();
        let mut end = before;
        let timeout = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while end == before && std::time::Instant::now() < timeout {
            for n in 0..100_000 { std::hint::black_box(n); }
            end = super::process_cpu_ns().unwrap();
        }
        assert!(end > before);
        (before, end)
    });
    let (before, end) = worker.join().unwrap();
    assert!(before >= start && super::process_cpu_ns().unwrap() >= end);
}
