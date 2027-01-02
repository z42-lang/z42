use super::*;
use std::collections::HashSet;
use crate::zpkg::ir::{BasicBlock, Terminator};
use crate::exec::{current_tier, frames::VmFrame, refresh_tier};
use std::sync::{Arc, Barrier, atomic::{AtomicUsize, Ordering}};

fn module(throws: bool) -> Module {
    let f = Function::new(crate::zpkg::ir::Function {
        name: "Echo".into(), param_count: 1, ret_type: "long".into(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock { label: "entry".into(), instructions: vec![],
            terminator: if throws { Terminator::Throw { reg: 0 } } else { Terminator::Ret { reg: Some(0) } } }],
        is_static: true, visibility: 0, method_flags: 0, min_arg: 0, params_from: 0xFF,
        max_reg: 2, cold: None, reg_types: Box::new([]), block_index: Default::default(),
        branch_targets: vec![], frame_meta: std::sync::OnceLock::new(),
    });
    Module::new(crate::zpkg::image::ModuleData { name: "Engine".into(),
        string_pool: vec![], classes: vec![], func_index: [("Echo".into(), 0)].into_iter().collect() },
        vec![f], Default::default())
}

#[cfg(feature = "interp")]
fn sample_plans(engines: &EngineRegistry) -> Arc<AssemblyPlans> {
    Arc::new(AssemblyPlans {
        jit: OnceLock::new(),
        tier: OnceLock::from(Ok(engines.baseline().unwrap().private_tier().unwrap())),
        module: Arc::new(module(false)),
    })
}

#[cfg(feature = "interp")]
#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_private_initialization() {
    let engines = EngineRegistry::with_test_baseline();
    let module = Arc::new(module(false));
    let lookup = |id| {
        let id = AssemblyId(id);
        let plans = engines.private_plans(id, &module).unwrap();
        plans.baseline_tier(&engines, id).unwrap();
        std::hint::black_box(plans)
    };
    lookup(1);
    let start = std::time::Instant::now();
    for _ in 0..100000 { lookup(1); }
    println!("hot {}", start.elapsed().as_nanos() / 100000);
    for (name, workers, shared) in [("cold", 1, false), ("parallel", 4, false), ("shared", 4, true)] {
        let gate = Barrier::new(workers + 1);
        let count = 256;
        let elapsed = std::thread::scope(|scope| {
            for worker in 0..workers {
                let gate = &gate;
                scope.spawn(move || {
                    gate.wait();
                    let offset = if shared { 0 } else { worker * count };
                    for i in 0..count { lookup((offset + i + 2) as u32); }
                    gate.wait();
                });
            }
            let start = std::time::Instant::now();
            gate.wait();
            gate.wait();
            start.elapsed()
        });
        println!("{name} {}", elapsed.as_nanos() / (workers * count) as u128);
        assert_eq!(engines.private_plan_count(), 1 + count * if shared { 1 } else { workers });
        engines.reclaim_assembly_plans(&(2..=(count * workers + 1) as u32).map(AssemblyId).collect::<Vec<_>>());
    }
}

#[cfg(feature = "interp")]
#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_private_plan_table() {
    // Share one plan to isolate indexing from backend construction and teardown.
    let engines = EngineRegistry::with_test_baseline();
    let plan = sample_plans(&engines);
    for (total, keep, rounds) in [(1, 0, 10000), (4096, 0, 12), (4096, 1, 12), (4096, 2048, 12)] {
        *engines.private.lock() = Default::default();
        let dead: HashSet<_> = (keep + 1..=total).map(AssemblyId).collect();
        let mut cleanup = std::time::Duration::ZERO;
        let start = std::time::Instant::now();
        for _ in 0..rounds {
            {
                let mut table = engines.private.lock();
                for id in 1..=total {
                    table.entry(AssemblyId(id)).or_insert_with(|| plan.clone());
                }
            }
            let before = std::time::Instant::now();
            engines.reclaim_assembly_plans(&dead);
            cleanup += before.elapsed();
            assert_eq!(engines.private_plan_count(), keep as usize);
        }
        println!("cycle_{total}_{keep} {}", start.elapsed().as_nanos() / rounds);
        println!("cleanup_{total}_{keep} {}", cleanup.as_nanos() / rounds);
        println!("capacity_{total}_{keep} {}", engines.private.lock().capacity());
    }
    for total in [1, 4096] {
        *engines.private.lock() = Default::default();
        let ids: Vec<_> = (1..=total).map(AssemblyId).collect();
        let rounds = if total == 1 { 10000 } else { 12 };
        let start = std::time::Instant::now();
        for _ in 0..rounds {
            {
                let mut table = engines.private.lock();
                for &id in &ids {
                    table.entry(id).or_insert_with(|| plan.clone());
                }
            }
            engines.reclaim_assembly_plans(&ids);
        }
        println!("clear_{total} {}", start.elapsed().as_nanos() / rounds);
    }
}

#[test]
fn failed_private_creation_allows_retry_without_evicting_a_replacement() {
    let engines = EngineRegistry::new();
    let id = AssemblyId(7);
    let code = Arc::new(module(false));
    let failed = engines.private_plans(id, &code).unwrap();
    assert!(failed.baseline_tier(&engines, id).is_err());
    assert_eq!(engines.private_plan_count(), 0);
    let old = engines.private_plans(id, &code).unwrap();
    assert!(!Arc::ptr_eq(&failed, &old));
    engines.reclaim_assembly_plans(&[id]);
    let replacement = engines.private_plans(id, &code).unwrap();
    assert!(old.baseline_tier(&engines, id).is_err());
    assert!(Arc::ptr_eq(&replacement, &engines.private_plans(id, &code).unwrap()));
}

#[cfg(feature = "interp")]
#[test]
fn private_creation_shares_one_tier_and_never_republishes_a_detached_slot() {
    let engines = EngineRegistry::with_test_baseline();
    let code = Arc::new(module(false));
    let id = AssemblyId(9);
    let old = engines.private_plans(id, &code).unwrap();
    assert!(engines.private_plans(id, &Arc::new(module(false))).is_err());
    engines.reclaim_assembly_plans(&[id]);
    old.baseline_tier(&engines, id).unwrap();
    assert_eq!(engines.private_plan_count(), 0);

    let gate = Barrier::new(4);
    std::thread::scope(|scope| {
        let calls: Vec<_> = (0..4).map(|_| scope.spawn(|| {
            gate.wait();
            let plans = engines.private_plans(id, &code).unwrap();
            plans.baseline_tier(&engines, id).unwrap();
            plans
        })).collect();
        let current = engines.private_plans(id, &code).unwrap();
        for call in calls {
            assert!(Arc::ptr_eq(&call.join().unwrap(), &current));
        }
        assert!(!Arc::ptr_eq(&current, &old));
        assert!(current.tier.get().is_some_and(Result::is_ok));
    });
}

#[cfg(feature = "interp")]
#[test]
fn private_plan_cleanup_shrinks_sparse_tables_and_keeps_active_calls_alive() {
    let engines = EngineRegistry::with_test_baseline();
    let keep = sample_plans(&engines);
    let running = sample_plans(&engines);
    let weak = Arc::downgrade(&running);
    let ids: Vec<_> = (2..=4096).map(AssemblyId).collect();
    {
        let mut table = engines.private.lock();
        table.insert(AssemblyId(1), keep.clone());
        for &id in &ids {
            table.insert(id, running.clone());
        }
        assert!(table.capacity() >= 4096);
    }
    engines.reclaim_assembly_plans(&ids);
    {
        let table = engines.private.lock();
        assert_eq!(table.len(), 1);
        assert!(table.capacity() < 1024);
        assert!(Arc::ptr_eq(&keep, &table[&AssemblyId(1)]));
    }
    assert_eq!(Arc::strong_count(&running), 1);
    drop(running);
    assert!(weak.upgrade().is_none());
    engines.reclaim_assembly_plans(&[AssemblyId(1), AssemblyId(1), AssemblyId(99)]);
    assert_eq!(engines.private_plan_count(), 0);
    engines.private.lock().extend(ids.iter().map(|&id| (id, keep.clone())));
    engines.reclaim_assembly_plans(&ids);
    assert_eq!(engines.private.lock().capacity(), 0);
}

#[cfg(feature = "interp")]
fn private_echo(id: AssemblyId) -> Arc<Module> {
    let mut code = module(false);
    code.prepare_private_statics(id);
    Arc::new(code)
}

#[cfg(feature = "interp")]
#[test]
fn nested_private_call_stays_on_active_plans_after_cleanup() {
    let ctx = VmContext::new();
    let engines = &ctx.core().exec().engines;
    let id = AssemblyId(41);
    let code = private_echo(id);
    let active = engines.private_plans(id, &code).unwrap();
    active.baseline_tier(engines, id).unwrap();
    let echo = || returned(invoke(&ctx, &code, &code.functions[0], &[Value::I64(17)]));
    ctx.exec().with_execution_context(Some((id, &active)), None, || {
        assert_eq!(echo(), Value::I64(17));
        std::thread::scope(|scope| {
            scope.spawn(|| engines.reclaim_assembly_plans(&[id])).join().unwrap();
        });
        assert_eq!(echo(), Value::I64(17));
        assert_eq!(engines.private_plan_count(), 0);
        let next = std::thread::scope(|scope| {
            scope.spawn(|| engines.private_plans(id, &code).unwrap()).join().unwrap()
        });
        assert!(!Arc::ptr_eq(&active, &next));
        let host = module(false);
        assert_eq!(returned(invoke(&ctx, &host, &host.functions[0], &[Value::I64(9)])), Value::I64(9));
        let other = AssemblyId(42);
        let mut throwing = module(true);
        throwing.prepare_private_statics(other);
        let thrown = engines.invoke_private(&ctx, other, &Arc::new(throwing), 0, &[Value::I64(8)]).unwrap();
        assert!(matches!(thrown, ExecOutcome::Thrown(Value::I64(8))));
        assert_eq!(ctx.exec().private_assembly(), id);
        assert!(Arc::ptr_eq(&active, &ctx.exec().active_private_plans().unwrap()));
        assert_eq!(echo(), Value::I64(17));
        assert!(next.tier.get().is_none(), "nested call initialized the replacement tier");
    });
    assert_eq!(ctx.exec().private_assembly(), AssemblyId(0));
    assert!(ctx.exec().active_private_plans().is_none());
    assert_eq!(Arc::strong_count(&active), 1);
}

#[cfg(feature = "interp")]
#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_nested_private_call() {
    let ctx = VmContext::new();
    let engines = &ctx.core().exec().engines;
    let id = AssemblyId(41);
    let code = private_echo(id);
    let args = [Value::I64(17)];
    let enter = || returned(engines.invoke_private(&ctx, id, &code, 0, &args));
    let nested = || returned(invoke(&ctx, &code, &code.functions[0], &args));
    let measure = |name: &str, call: &dyn Fn() -> Value| {
        assert_eq!(call(), args[0]);
        let start = std::time::Instant::now();
        for _ in 0..20000 { std::hint::black_box(call()); }
        println!("{name} {}", start.elapsed().as_nanos() / 20000);
    };
    measure("entry", &enter);
    let active = engines.private_plans(id, &code).unwrap();
    ctx.exec().with_execution_context(Some((id, &active)), None, || measure("nested", &nested));
    drop(active);
}

fn returned(result: Result<ExecOutcome>) -> Value {
    match result.unwrap() { ExecOutcome::Returned(Some(v)) => v, other => panic!("{other:?}") }
}

#[test]
fn registered_engine_keeps_borrowed_argument_order_and_receiver() {
    let m = module(false); let ctx = VmContext::new(); let f = &m.functions[0];
    assert!(matches!(returned(invoke(&ctx, &m, f, &[Value::I64(17)])), Value::I64(17)));
    let regs = [Value::I64(11), Value::I64(22)];
    assert!(matches!(returned(invoke_args(&ctx, &m, f,
        CallArgs::Registers { regs: &regs, indices: &[1, 0] }, &[])), Value::I64(22)));
    assert!(matches!(returned(invoke_args(&ctx, &m, f,
        CallArgs::Receiver { receiver: Value::I64(33), regs: &regs, indices: &[1] }, &[])), Value::I64(33)));
    assert_eq!(ctx.exec().frame_stack_depth(), 0);
}

#[test]
fn registered_engine_preserves_typed_throw_channel_and_frame_exit() {
    let m = module(true); let ctx = VmContext::new();
    assert!(matches!(invoke(&ctx, &m, &m.functions[0], &[Value::I64(41)]).unwrap(),
        ExecOutcome::Thrown(Value::I64(41))));
    assert_eq!(ctx.exec().frame_stack_depth(), 0);
}

#[test]
fn absent_registered_backend_is_an_explicit_error() {
    let m = module(false); let ctx = VmContext::new(); let registry = EngineRegistry::new();
    assert!(registry.invoke(&ctx, &m, &m.functions[0], CallArgs::Values(&[]), &[])
        .unwrap_err().to_string().contains("no baseline engine"));
    assert!(registry.invoke_mode(ExecMode::Interp, &ctx, &m, &m.functions[0], &[])
        .unwrap_err().to_string().contains("no baseline engine"));
    assert!(registry.invoke_mode(ExecMode::Jit, &ctx, &m, &m.functions[0], &[])
        .unwrap_err().to_string().contains("JIT backend unavailable"));
    assert!(registry.invoke_mode(ExecMode::Aot, &ctx, &m, &m.functions[0], &[])
        .unwrap_err().to_string().contains("AOT backend unavailable"));
}

struct ProbeTier { id: usize, dropped: Arc<AtomicUsize> }
impl Drop for ProbeTier { fn drop(&mut self) { self.dropped.fetch_add(1, Ordering::Relaxed); } }
impl TierBackend for ProbeTier {
    fn osr_threshold(&self) -> u32 { 77 }
    fn invoke(&self, _ctx: &VmContext, _target: TierTarget<'_>, _args: CallArgs<'_>, _method_type_args: &[Arc<str>])
        -> Option<Result<ExecOutcome>> { Some(Ok(ExecOutcome::Returned(Some(Value::I64(self.id as i64))))) }
    fn osr(&self, _ctx: &VmContext, _func: &Function, _header: usize, _state: OsrState<'_>)
        -> Option<Result<ExecOutcome>> { None }
}

#[test]
fn tier_registry_race_publishes_one_owner_and_reclaims_losers() {
    let registry = Arc::new(EngineRegistry::new());
    let barrier = Arc::new(Barrier::new(8)); let dropped = Arc::new(AtomicUsize::new(0));
    let threads: Vec<_> = (0..8).map(|id| {
        let registry = registry.clone(); let barrier = barrier.clone(); let dropped = dropped.clone();
        std::thread::spawn(move || {
            barrier.wait();
            let _ = registry.install_tier(ActiveTier::new(ProbeTier { id, dropped }));
            registry.tier().unwrap().backend::<ProbeTier>().unwrap().id
        })
    }).collect();
    let ids: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert!(ids.iter().all(|id| *id == ids[0]));
    assert_eq!(dropped.load(Ordering::Relaxed), 7);
    drop(registry); assert_eq!(dropped.load(Ordering::Relaxed), 8);
}

#[test]
fn worker_contexts_share_their_vm_tier_and_refresh_only_at_entry() {
    let a = VmContext::new(); let b = VmContext::new();
    let worker = VmContext::new_with_core(a.core_arc());
    assert!(current_tier(&a).is_none());
    assert!(current_tier(&b).is_none());
    assert!(current_tier(&worker).is_none());
    let backend = ProbeTier { id: 5, dropped: Arc::new(AtomicUsize::new(0)) };
    assert!(a.core().exec().engines.install_tier(ActiveTier::new(backend)).is_ok());
    assert!(b.core().exec().engines.tier().is_none());
    refresh_tier(&a);
    refresh_tier(&b);
    assert!(current_tier(&b).is_none());
    #[cfg(feature = "jit")]
    assert!(current_tier(&worker).is_none(), "pre-existing context refreshes at its bottom frame push");
    let core = a.core_arc();
    let id = std::thread::spawn(move || {
        let ctx = VmContext::new_with_core(core);
        current_tier(&ctx).unwrap().backend::<ProbeTier>().unwrap().id
    }).join().unwrap();
    assert_eq!(id, 5);
    crate::exec::push_frame(&worker, VmFrame::new(std::ptr::null(), std::ptr::null()));
    assert!(std::ptr::eq(current_tier(&a).unwrap(), current_tier(&worker).unwrap()));
    assert_eq!(current_tier(&worker).unwrap().osr_threshold, 77);
    worker.exec().pop_frame();
    assert!(current_tier(&b).is_none());
    drop(a);
    assert_eq!(current_tier(&worker).unwrap().backend::<ProbeTier>().unwrap().id, 5);
}

#[cfg(all(
    feature = "jit",
    feature = "interp",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
mod collectible_alc_jit_tests {
    use super::*;
    use crate::zpkg::ir::{BasicBlock, Instruction, Terminator};
    use z42_abi::component::Z42_COMPONENT_ID_JIT;

    fn private_add_module(name: &str, delta: i64) -> Arc<Module> {
        let f = Function::new(crate::zpkg::ir::Function {
            name: "Plugin.Compute".into(),
            param_count: 1,
            ret_type: "long".into(),
            param_types: Box::new(["long".into()]),
            param_names: Box::new(["x".into()]),
            exec_mode: ExecMode::Jit,
            blocks: vec![BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 1, val: delta },
                    Instruction::Add { dst: 2, a: 0, b: 1 },
                ],
                terminator: Terminator::Ret { reg: Some(2) },
            }],
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 1,
            params_from: 0xFF,
            max_reg: 3,
            cold: None,
            reg_types: Box::new([]),
            block_index: Default::default(),
            branch_targets: vec![],
            frame_meta: std::sync::OnceLock::new(),
        });
        Arc::new(Module::new(
            crate::zpkg::image::ModuleData {
                name: name.into(),
                string_pool: vec![],
                classes: vec![],
                func_index: [("Plugin.Compute".into(), 0)].into_iter().collect(),
            },
            vec![f],
            Default::default(),
        ))
    }

    fn jit_context(threshold: u32, interp_tierup: u32) -> std::pin::Pin<Box<VmContext>> {
        let mut config = crate::config::RuntimeConfig::from_getter(|_| None);
        config.jit_threshold = threshold;
        config.jit_interp_tierup = interp_tierup;
        let ctx = crate::vm::jit_test_context(config);
        // SAFETY: the JIT factory is linked into this test binary.
        unsafe {
            crate::components::bridge::test_bind_execution(
                &ctx,
                Some((Z42_COMPONENT_ID_JIT, z42_jit::z42_jit_init)),
            )
            .expect("bind test JIT");
        }
        assert_eq!(ctx.core().exec().engines.jit_config().unwrap().threshold, threshold);
        ctx
    }

    #[test]
    fn private_tier_never_dispatches_a_host_row_to_the_plugin() {
        for install_root in [false, true] {
            let host = private_add_module("Host", 7);
            let ctx = jit_context(1, 0);
            let engines = &ctx.core().exec().engines;
            if install_root {
                install_optimizing_tier(&ctx, &host, engines.jit_config().unwrap()).unwrap();
            }
            let root = current_tier(&ctx).map(std::ptr::from_ref);
            let id = AssemblyId(17);
            let mut plugin = private_add_module("Plugin", 37);
            Arc::get_mut(&mut plugin).unwrap().prepare_private_statics(id);
            let plans = engines.private_plans(id, &plugin).unwrap();
            let jit = plans.optimizing_tier(engines, &ctx).unwrap();
            let call = |module: &Module, args| returned(crate::exec::services::invoke_from_jit_or_baseline(
                &ctx, module, &module.functions[0], Some(0), args, &[],
            ));
            let args = [Value::I64(5)];
            ctx.exec().with_execution_context(Some((id, &plans)), Some(jit), || {
                assert_eq!(call(&plugin, CallArgs::Values(&args)), Value::I64(42));
                assert_eq!(call(&host, CallArgs::Values(&args)), Value::I64(12));
                let receiver = CallArgs::Receiver { receiver: args[0], regs: &[], indices: &[] };
                assert_eq!(call(&host, receiver), Value::I64(12));
                assert_eq!(ctx.counters().jit_methods_compiled.load(Ordering::Relaxed),
                    1 + u64::from(install_root));
                let foreign = private_add_module("Unrelated", 1);
                assert!(crate::exec::services::try_invoke_optimizing(
                    &ctx, &foreign, Some(0), &CallArgs::Values(&args), &[],
                ).is_none());
                assert_eq!(ctx.exec().private_assembly(), id);
                assert!(std::ptr::eq(current_tier(&ctx).unwrap(), jit));
                assert_eq!(call(&plugin, CallArgs::Values(&args)), Value::I64(42));
            });
            assert_eq!(current_tier(&ctx).map(std::ptr::from_ref), root);
            assert_eq!(ctx.exec().private_assembly(), AssemblyId(0));
        }
    }

    #[test]
    fn private_native_callbacks_resolve_the_active_module_before_the_host() {
        let ctx = VmContext::with_module(module(false));
        // SAFETY: the JIT factory is linked into this test binary.
        unsafe {
            crate::components::bridge::test_bind_execution(
                &ctx, Some((Z42_COMPONENT_ID_JIT, z42_jit::z42_jit_init)),
            ).unwrap();
        }
        let host = ctx.module().unwrap().as_ref();
        let engines = &ctx.core().exec().engines;
        let id = AssemblyId(42);
        let plugin = private_add_module("Plugin", 37);
        let plans = engines.private_plans(id, &plugin).unwrap();
        let jit = plans.optimizing_tier(engines, &ctx).unwrap();
        let active = || crate::exec::services::active_module(&ctx).unwrap() as *const Module;
        assert!(std::ptr::eq(active(), host));
        ctx.exec().with_execution_context(Some((id, &plans)), Some(jit), || {
            assert!(std::ptr::eq(active(), plugin.as_ref()));
            ctx.exec().with_execution_context(None, None, || assert!(std::ptr::eq(active(), host)));
            assert!(std::ptr::eq(active(), plugin.as_ref()));
        });
        assert!(std::ptr::eq(active(), host));
    }

    #[test]
    fn private_entry_obeys_jit_call_threshold() {
        for (threshold, interp_tierup, promote_at) in [(0, 0, 1), (1, 0, 1), (3, 0, 3), (5, 3, 3)] {
            let ctx = jit_context(threshold, interp_tierup);
            let exec = ctx.core().exec();
            let id = AssemblyId(41);
            let mut plugin = private_add_module("Plugin", 37);
            Arc::get_mut(&mut plugin).unwrap().prepare_private_statics(id);
            for call in 1..=5 {
                let result = exec.engines.invoke_private(&ctx, id, &plugin, 0, &[Value::I64(5)]);
                assert_eq!(returned(result), Value::I64(42));
                assert_eq!(
                    ctx.counters().jit_methods_compiled.load(Ordering::Relaxed),
                    u64::from(call >= promote_at),
                    "threshold {threshold}, interp_tierup {interp_tierup}, call {call}",
                );
            }
            if promote_at > 1 {
                assert_eq!(exec.pending_plan_reclaim_len(), 1);
                ctx.heap().force_collect();
                assert_eq!(exec.reclaimed_plan_count(), 1);
            }
        }
    }

    #[test]
    fn private_promotion_reclaims_the_owning_baseline_only() {
        let ctx = jit_context(0, 0);
        let exec = ctx.core().exec();
        let engines = &exec.engines;
        let id = AssemblyId(42);
        let mut plugin = private_add_module("Plugin", 37);
        Arc::get_mut(&mut plugin).unwrap().prepare_private_statics(id);
        let plans = engines.private_plans(id, &plugin).unwrap();
        let baseline = plans.baseline_tier(engines, id).unwrap();
        let func = &plugin.functions[0];
        let args = &[Value::I64(5)];
        let fallback = || ctx.exec().with_execution_context(Some((id, &plans)), None, || {
            returned(baseline.invoke(&ctx, &plugin, func, CallArgs::Values(args), &[]))
        });
        assert_eq!(fallback(), Value::I64(42));
        let jit = plans.optimizing_tier(engines, &ctx).unwrap();
        ctx.exec().with_execution_context(Some((id, &plans)), Some(jit), || {
            let opt = jit.backend::<OptimizingTier>().unwrap();
            assert_eq!(returned(opt.invoke_entry(&ctx, &plugin, func, args)), Value::I64(42));
        });
        assert_eq!(exec.pending_plan_reclaim_len(), 1);
        assert_eq!(exec.reclaim_inactive_plans(&[func as *const Function as usize]), 0);
        assert!(exec.has_pending_plan_reclaim());
        // ClearCaches may replace the slot while the original call still holds it.
        engines.reclaim_assembly_plans(&[id]);
        let replacement = engines.private_plans(id, &plugin).unwrap();
        let other = replacement.baseline_tier(engines, id).unwrap();
        ctx.exec().with_execution_context(Some((id, &replacement)), None, || {
            assert_eq!(returned(other.invoke(&ctx, &plugin, func, CallArgs::Values(args), &[])), Value::I64(42));
        });
        ctx.heap().force_collect();
        assert_eq!(exec.pending_plan_reclaim_len(), 0);
        assert_eq!(exec.reclaimed_plan_count(), 1);
        let ir_id = func.lowered_ir.get().unwrap().ir_id();
        assert_eq!(other.reclaim_plans(&[ir_id]), 1);
        assert_eq!(fallback(), Value::I64(42));
    }

    #[test]
    fn private_promotion_does_not_pin_unloaded_plans() {
        let ctx = VmContext::new();
        let exec = ctx.core().exec();
        let plans = sample_plans(&exec.engines);
        let weak = Arc::downgrade(&plans);
        exec.enqueue_private_reclaim(&plans, 1, 1);
        exec.enqueue_private_reclaim(&plans, 1, 1);
        exec.enqueue_plan_reclaim(2, 1);
        assert_eq!(exec.pending_plan_reclaim_len(), 2);
        drop(plans);
        assert!(weak.upgrade().is_none());
        assert_eq!(exec.reclaim_inactive_plans(&[1]), 0);
        assert!(!exec.has_pending_plan_reclaim());
    }

    #[test]
    fn collectible_alc_runs_with_per_assembly_jit_and_reclaims_cleanly() {
        let ctx = jit_context(0, 0);
        let root_mod = module(false);
        let root_cfg = ctx.core().exec().engines.jit_config().expect("jit config");
        let _ = install_optimizing_tier(&ctx, &root_mod, root_cfg).expect("install root tier");
        let root_tier_ptr = current_tier(&ctx).expect("root tier") as *const ActiveTier;

        let engines = &ctx.core().exec().engines;
        for cycle in 1..=20u32 {
            let aid = AssemblyId(100 + cycle);
            let plugin = private_add_module(&format!("Plugin_{cycle}"), cycle as i64 * 10);
            let out = engines
                .invoke_private(&ctx, aid, &plugin, 0, &[Value::I64(5)])
                .expect("invoke private JIT");
            assert_eq!(ctx.counters().jit_methods_compiled.load(Ordering::Relaxed), u64::from(cycle));
            assert!(
                matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == 5 + cycle as i64 * 10),
                "unexpected private JIT result in cycle {cycle}: {out:?}"
            );
            assert!(
                engines.private_has_jit_tier(aid),
                "Collectible ALC assembly {cycle} should have its own OptimizingTier"
            );
            assert!(
                std::ptr::eq(current_tier(&ctx).expect("root tier restored"), root_tier_ptr),
                "root ActiveTier must be restored after private invocation"
            );
            assert_eq!(ctx.exec().private_assembly(), AssemblyId(0));

            let mut dead = HashSet::new();
            dead.insert(aid);
            engines.reclaim_assembly_plans(&dead);
            assert_eq!(
                engines.private_plan_count(),
                0,
                "all private AssemblyPlans & OptimizingTier instances must be reclaimed on unload"
            );
        }
    }
}

