use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;
use z42_zpkg::reader::read_zpkg_modules;

struct DecodeAllocator;
static COUNTING: AtomicBool = AtomicBool::new(false);
static CALLS: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn record_allocation(size: usize) {
    CALLS.fetch_add(1, Relaxed);
    let previous = LIVE.fetch_add(size, Relaxed);
    PEAK.fetch_max(previous + size, Relaxed);
}

unsafe impl GlobalAlloc for DecodeAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if COUNTING.load(Relaxed) && !ptr.is_null() {
            record_allocation(layout.size());
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, size) };
        if COUNTING.load(Relaxed) && !new_ptr.is_null() {
            LIVE.fetch_sub(layout.size(), Relaxed);
            record_allocation(size);
        }
        new_ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if COUNTING.load(Relaxed) {
            LIVE.fetch_sub(layout.size(), Relaxed);
        }
        unsafe { System.dealloc(ptr, layout) };
    }
}

#[global_allocator]
static ALLOCATOR: DecodeAllocator = DecodeAllocator;

fn measure(label: &str, bytes: &[u8]) {
    let decode = || read_zpkg_modules(black_box(bytes)).unwrap();
    for _ in 0..8 {
        drop(black_box(decode()));
    }

    CALLS.store(0, Relaxed);
    PEAK.store(0, Relaxed);
    COUNTING.store(true, Relaxed);
    let decoded = decode();
    let retained = LIVE.load(Relaxed);
    drop(black_box(decoded));
    COUNTING.store(false, Relaxed);
    assert_eq!(LIVE.load(Relaxed), 0);

    let mut samples = [0.0; 9];
    for sample in &mut samples {
        let start = Instant::now();
        for _ in 0..64 {
            drop(black_box(decode()));
        }
        *sample = start.elapsed().as_secs_f64() * 1_000_000.0 / 64.0;
    }
    let mean = samples.iter().sum::<f64>() / samples.len() as f64;
    println!(
        "{label}: mean {mean:.2} us, {} allocation calls, {} peak bytes, {retained} retained bytes",
        CALLS.load(Relaxed),
        PEAK.load(Relaxed),
    );
}

fn main() {
    let mut paths = std::env::args().skip(1).filter(|arg| arg != "--bench").peekable();
    if paths.peek().is_none() {
        measure(
            "packed-multi-module",
            include_bytes!("../../../../compiler/z42.package/tests/fixtures/zpkg-format/packed-multi-module/source.zpkg"),
        );
    }
    for path in paths {
        let bytes = std::fs::read(&path).unwrap();
        measure(&path, &bytes);
    }
}
