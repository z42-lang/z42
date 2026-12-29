//! Registration of decoded packages and symbol checks after an initializer failure.
use criterion::{criterion_group, criterion_main, BatchSize, Criterion};
use std::{hint::black_box, pin::Pin, sync::Arc};
use z42::loader::{decode_program_bytes, DecodedProgram};
use z42::metadata::Module;
use z42::object::{
    tokens::{alloc_type_id_block, TypeId},
    TypeDesc, TypeDescCold,
};
use z42::vm::VmContext;
use z42::zpkg::image::ModuleData;

const TYPES: u32 = 1024;
const INIT: &str = "Init.$Module";

fn program(initializer: bool) -> DecodedProgram {
    type_batch("Bench", 0, TYPES, initializer)
}

fn type_batch(name: &str, first: u32, count: u32, initializer: bool) -> DecodedProgram {
    let base = alloc_type_id_block(count);
    let types = (0..count)
        .map(|i| {
            let module = initializer && i == 0;
            let name = if module {
                INIT.to_owned()
            } else {
                format!("Other.Namespace.Type{}", first + i)
            };
            let desc = TypeDesc {
                name: name.clone(),
                id: TypeId(base + i),
                base_name: None,
                class_flags: 0,
                visibility: 0,
                fields: vec![],
                field_index: Default::default(),
                vtable: vec![],
                owner_assembly: Default::default(), vtable_index: Default::default(),
                cold: module.then(|| {
                    Box::new(TypeDescCold {
                        cctor_func: Some("Init.Run$0".into()),
                        ..Default::default()
                    })
                }),
            };
            (name, Arc::new(desc))
        })
        .collect();
    let data = ModuleData {
        name: name.into(),
        string_pool: vec![],
        classes: vec![],
        func_index: Default::default(),
    };
    DecodedProgram {
        module: Module::new(data, vec![], types),
        entry_hint: None,
        dependencies: vec![],
        import_namespaces: vec![],
        impl_pairs: vec![],
        package_name: None,
        package_version: None,
        content_id: None,
    }
}

fn context() -> Pin<Box<VmContext>> {
    let vm = VmContext::new();
    vm.loader().install_lazy_loader(None, 0);
    vm
}

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

#[cfg(feature = "dhat-heap")]
fn measure_heap(label: &str, load: impl FnOnce(&VmContext)) {
    let vm = context();
    let _profiler = dhat::Profiler::builder().testing().build();
    load(&vm);
    let stats = dhat::HeapStats::get();
    println!(
        "{label}: {} allocations, {} bytes, {} peak bytes, {} retained bytes in {} blocks",
        stats.total_blocks, stats.total_bytes, stats.max_bytes, stats.curr_bytes, stats.curr_blocks,
    );
}

fn bench_packed(c: &mut Criterion) {
    // Load the input once, outside all measurements.
    let external = std::env::var_os("Z42_BENCH_PACKAGE").map(|path| std::fs::read(path).unwrap());
    let bytes = external.as_deref().unwrap_or(include_bytes!(
        "../../compiler/z42.package/tests/fixtures/zpkg-format/packed-multi-module/source.zpkg"
    ));
    let decode = || decode_program_bytes(black_box(bytes)).unwrap();
    let register = |vm: &VmContext, input| vm.loader().register_eager_program(input).unwrap();
    let direct = |vm: &VmContext| vm.loader().load_module_bytes_into_vm(black_box(bytes)).unwrap();
    register(&context(), decode());
    direct(&context());

    #[cfg(feature = "dhat-heap")]
    {
        measure_heap("packed_load", |vm| register(vm, decode()));
        measure_heap("packed_direct", direct);
    }

    let mut group = c.benchmark_group("package_registration");
    group.bench_function("packed_register", |b| {
        b.iter_batched_ref(
            || (context(), Some(decode())),
            |(vm, input)| register(vm, input.take().unwrap()),
            BatchSize::PerIteration,
        );
    });
    group.bench_function("packed_load", |b| {
        b.iter_batched_ref(context, |vm| register(vm, decode()), BatchSize::PerIteration);
    });
    group.bench_function("packed_direct", |b| {
        b.iter_batched_ref(context, |vm| direct(vm), BatchSize::PerIteration);
    });
    group.bench_function("packed_load_and_drop", |b| {
        // Move the VM into the timed closure to include all deferred destruction.
        b.iter_batched(context, |vm| register(&vm, decode()), BatchSize::PerIteration);
    });
    group.finish();
}

fn bench_registration(c: &mut Criterion) {
    let mut group = c.benchmark_group("package_registration");
    for (case, init, repeat) in [
        ("dependency_plain_1024", false, false),
        ("dependency_init_1024", true, false),
        ("dependency_repeat_1024", true, true),
    ] {
        group.bench_function(case, |b| {
            b.iter_batched_ref(
                || {
                    let vm = context();
                    if repeat {
                        vm.loader().register_eager_program(program(true)).unwrap();
                    }
                    (vm, Some(program(init)))
                },
                |(vm, input)| {
                    vm.loader()
                        .register_eager_program(input.take().unwrap())
                        .unwrap();
                },
                BatchSize::PerIteration,
            );
        });
    }
    let entry = program(true);
    let names: Vec<_> = (0..1024).map(|i| format!("Free.Call{i}$0")).collect();
    let seed = |vm: &VmContext| {
        vm.loader()
            .seed_lazy_loader_types(&entry.module.type_registry, &names)
    };
    group.bench_function("entry_init_1024", |b| {
        b.iter_batched_ref(context, |vm| seed(vm), BatchSize::PerIteration);
    });
    let vm = context();
    seed(&vm);
    vm.core()
        .runtime()
        .cctors
        .finish(INIT, Some("expected failure".into()));
    let check = |name| vm.initialization().ensure_module_inits(Some(name));
    assert!(check("Free.Call0$0").is_err());
    assert!(check("Other.Namespace.Type42.Field").is_err());
    assert!(check("Unrelated.Call$0").is_ok());
    group.bench_function("failed_unrelated_1024", |b| {
        b.iter(|| check(black_box("Unrelated.Call$0")).unwrap());
    });
    group.finish();
}

fn bench_registration_scaling(c: &mut Criterion) {
    let mut group = c.benchmark_group("package_registration/types_1024");
    // Keep the type set fixed. Only the number of publication boundaries varies.
    for packages in [1, 8, 64] {
        let count = TYPES / packages;
        let setup = || {
            let inputs: Vec<_> = (0..packages)
                .map(|i| type_batch(&format!("Batch{i}"), i * count, count, false))
                .collect();
            (context(), inputs)
        };
        let register = |(vm, inputs): &mut (Pin<Box<VmContext>>, Vec<DecodedProgram>)| {
            for input in inputs.drain(..) {
                vm.loader().register_eager_program(input).unwrap();
            }
        };
        // A duplicate package or symbol must not turn the benchmark into a cache hit.
        {
            let mut trial = setup();
            register(&mut trial);
            let names = trial.0.loader().loaded_type_names();
            assert_eq!(
                names
                    .iter()
                    .filter(|n| n.starts_with("Other.Namespace.Type"))
                    .count(),
                TYPES as usize
            );
        }
        group.bench_function(format!("packages_{packages}"), |b| {
            b.iter_batched_ref(setup, register, BatchSize::PerIteration);
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_registration,
    bench_packed,
    bench_registration_scaling
);
criterion_main!(benches);
