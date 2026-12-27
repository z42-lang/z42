//! Compare first and warm baseline calls with a fixed register footprint.
use criterion::{criterion_group, criterion_main, BatchSize, Criterion};
use std::{hint::black_box, pin::Pin};
use z42::components::bridge::test_bind_baseline;
use z42::exec::{invoke_mode, outcome::ExecOutcome};
use z42::metadata::{Function, Module};
use z42::object::Value;
use z42::vm::VmContext;
use z42::zpkg::{image::ModuleData, ir, ExecMode, IrType};

fn setup(adds: usize) -> Pin<Box<VmContext>> {
    let name = "Bench.Accumulate";
    let instructions = (0..adds)
        .map(|_| ir::Instruction::Add { dst: 0, a: 0, b: 1 })
        .collect();
    let function = Function::new(ir::Function {
        name: name.into(),
        param_count: 2,
        ret_type: "long".into(),
        param_types: Box::new([]),
        param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![ir::BasicBlock {
            label: "entry".into(),
            instructions,
            terminator: ir::Terminator::Ret { reg: Some(0) },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 2,
        params_from: 0xff,
        max_reg: 2,
        cold: None,
        reg_types: Box::new([IrType::I64; 2]),
        block_index: Default::default(),
        branch_targets: vec![],
        frame_meta: Default::default(),
    });
    let data = ModuleData {
        name: "Bench".into(),
        string_pool: vec![],
        classes: vec![],
        func_index: [(name.to_owned(), 0)].into_iter().collect(),
    };
    let vm = VmContext::with_module(Module::new(data, vec![function], Default::default()));
    // SAFETY: this binary statically links the workspace baseline component.
    unsafe { test_bind_baseline(&vm, z42_interp::z42_interp_init).unwrap() };
    vm
}

fn call(vm: &VmContext) -> ExecOutcome {
    let module = vm.module().unwrap();
    let args = [Value::I64(7), Value::I64(3)];
    invoke_mode(
        vm,
        ExecMode::Interp,
        module,
        &module.functions[0],
        black_box(&args),
    )
    .unwrap()
}

fn bench_interp(c: &mut Criterion) {
    let mut group = c.benchmark_group("interp");
    for adds in [0, 16, 256] {
        let warm = setup(adds);
        for _ in 0..2 {
            assert!(
                matches!(call(&warm), ExecOutcome::Returned(Some(Value::I64(n))) if n == 7 + 3 * adds as i64)
            );
        }
        group.bench_function(format!("warm_adds_{adds}"), |b| b.iter(|| call(&warm)));
        group.bench_function(format!("first_adds_{adds}"), |b| {
            b.iter_batched_ref(|| setup(adds), |vm| call(vm), BatchSize::PerIteration);
        });
    }
    group.finish();
}

criterion_group!(benches, bench_interp);
criterion_main!(benches);
