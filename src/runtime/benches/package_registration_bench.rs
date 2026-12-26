//! Registration of decoded packages and symbol checks after an initializer failure.
use criterion::{criterion_group, criterion_main, BatchSize, Criterion};
use std::{hint::black_box, pin::Pin, sync::Arc};
use z42::loader::DecodedProgram;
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
    let base = alloc_type_id_block(TYPES);
    let types = (0..TYPES)
        .map(|i| {
            let module = initializer && i == 0;
            let name = if module {
                INIT.to_owned()
            } else {
                format!("Other.Namespace.Type{i}")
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
                vtable_index: Default::default(),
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
        name: "Bench".into(),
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

criterion_group!(benches, bench_registration);
criterion_main!(benches);
