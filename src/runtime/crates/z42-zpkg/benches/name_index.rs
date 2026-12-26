//! Cost of building a member index and resolving names after an inline-cache miss.
use std::hint::black_box;
use std::time::Instant;
use z42_zpkg::NameIndex;

fn measure(count: usize, mut operation: impl FnMut()) -> f64 {
    let mut samples = [0.0; 9];
    for _ in 0..count / 10 {
        operation();
    }
    for sample in &mut samples {
        let start = Instant::now();
        for _ in 0..count {
            operation();
        }
        *sample = start.elapsed().as_secs_f64() * 1e9 / count as f64;
    }
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2]
}

fn measure_width(width: usize) {
    let keys: Vec<_> = (0..width).map(|i| format!("Member{i:04}")).collect();
    let build = || keys.iter().cloned().zip(0..).collect::<NameIndex>();
    let index = build();
    for (slot, key) in keys.iter().enumerate() {
        assert_eq!(index.get(key), Some(&slot));
    }
    assert_eq!(index.get("Member9999"), None);
    let construct = measure(65536 / width, || {
        black_box(build());
    });
    let grow = measure(65536 / width, || {
        let mut index = NameIndex::new();
        for (slot, key) in keys.iter().enumerate() {
            index.insert(key.clone(), slot);
        }
        black_box(index);
    });
    let hit = measure(262144 / width, || {
        for key in &keys {
            black_box(index.get(black_box(key)));
        }
    }) / width as f64;
    let miss = measure(131072, || {
        black_box(index.get(black_box("Member9999")));
    });
    println!("{width},{construct:.2},{grow:.2},{hit:.2},{miss:.2}");
}

fn main() {
    println!("members,collect_ns,grow_ns,hit_ns,miss_ns");
    for width in [4, 16, 32, 64, 128, 256] {
        measure_width(width);
    }
    // Package inputs are optional. Count declared fields outside the timed loop.
    for path in std::env::args().skip(1).filter(|arg| arg != "--bench") {
        let bytes = std::fs::read(&path).unwrap();
        let modules = z42_zpkg::reader::read_zpkg_modules(&bytes).unwrap();
        let mut counts: Vec<_> = modules
            .iter()
            .flat_map(|(module, _)| &module.classes)
            .map(|class| class.fields.len())
            .collect();
        counts.sort_unstable();
        println!(
            "{path}: {} classes, {} with >=32 fields, max {}",
            counts.len(),
            counts.iter().filter(|&&n| n >= 32).count(),
            counts.last().unwrap_or(&0)
        );
    }
}
