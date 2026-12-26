//! Measure shared virtual dispatch resolution without an inline cache or callee execution.

use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;
use z42::exec::ops::vcall::{VCallTarget, resolve_vcall};
use z42::metadata::{Function, Module};
use z42::object::Value;
use z42::vm::VmContext;
use z42::zpkg::{image::ModuleData, ir};

fn module_with_method(name: &str) -> Module {
    let method = Function::new(ir::Function {
        name: name.into(),
        param_count: 1,
        ret_type: "void".into(),
        param_types: Box::new([]),
        param_names: Box::new([]),
        exec_mode: ir::ExecMode::Interp,
        blocks: vec![ir::BasicBlock {
            label: "entry".into(),
            instructions: vec![],
            terminator: ir::Terminator::Ret { reg: None },
        }],
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xff,
        max_reg: 1,
        cold: None,
        reg_types: Box::new([]),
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
    Module::new(data, vec![method], Default::default())
}

fn bench_vcall(c: &mut Criterion) {
    let mut group = c.benchmark_group("vcall");
    for (case, operand, target) in [
        ("primitive_plain", "Run", "Std.Int32.Run"),
        ("primitive_arity", "Run", "Std.Int32.Run$0"),
        ("primitive_bare", "Run$0", "Std.Int32.Run"),
        ("object_fallback", "Run", "Std.Object.Run$0"),
    ] {
        let vm = VmContext::with_module(module_with_method(target));
        let module = vm.module().unwrap();
        let receiver = Value::I64(42);
        let resolve = || resolve_vcall(&vm, module, &receiver, black_box(operand), 0, None).unwrap();
        assert!(matches!(resolve().target, VCallTarget::Local { func, .. } if func.name == target));
        group.bench_function(case, |b| b.iter(resolve));
    }
    group.finish();
}

criterion_group!(benches, bench_vcall);
criterion_main!(benches);
