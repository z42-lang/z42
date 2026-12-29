//! Unit tests for lazy per-function JIT compilation and contention behavior.

use super::test_support::{
    default_config, engine_handle, install, install_with_threshold, install_with_thresholds,
    invoke_host, is_compiled, resolve_id, resolve_id_tiered, run_fn, slot_probe,
};
use crate::metadata::{Function, Module};
use crate::vm::VmContext;
use crate::zpkg::ir::ExecMode;
use crate::zpkg::ir::{BasicBlock, CallInsn, Instruction, Terminator};

/// A JIT-translatable function whose body is a bare `return;` (no `Call`, no
/// interp-only opcode → `jit_unsupported_reason` is `None`).
fn empty_fn(name: &str) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.into(),
        param_count: 0,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: Vec::new(),
            terminator: Terminator::Ret { reg: None },
        }],
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

/// A function containing an interp-only opcode (`LoadLocalAddr`) →
/// `jit_unsupported_reason` returns `Some`, so it must never be JIT-compiled.
fn interp_only_fn(name: &str) -> Function {
    let mut f = empty_fn(name);
    f.blocks[0].instructions = vec![Instruction::LoadLocalAddr { dst: 0, slot: 0 }];
    f
}

/// A JIT-translatable function whose body calls `callee` then returns.
fn caller_of(name: &str, callee: &str) -> Function {
    let mut f = empty_fn(name);
    f.blocks[0].instructions = vec![Instruction::Call(Box::new(CallInsn {
        dst: 0,
        func: callee.into(),
        args: Vec::new().into_boxed_slice(),
        method_type_args: Box::default(),
    }))];
    f
}

fn module_of(name: &str, functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: name.into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    )
}

/// VM-wide total (every thread's shard).
fn compiled_count(vm: &VmContext) -> u64 {
    vm.core().diagnostics().snapshot(vm.core().threads()).jit_methods_compiled
}

#[test]
fn setup_compiles_nothing() {
    let module = module_of("M", vec![empty_fn("entry"), empty_fn("a"), empty_fn("b")]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    assert_eq!(compiled_count(&vm), 0, "setup must not compile any function");
}

#[test]
fn run_entry_compiles_only_the_entry() {
    let module = module_of("M", vec![empty_fn("entry"), empty_fn("unused_a"), empty_fn("unused_b")]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    run_fn(&vm, "entry").expect("run entry");
    assert_eq!(
        compiled_count(&vm),
        1,
        "only the called entry compiles; the two unused functions stay uncompiled"
    );
}

#[test]
fn second_run_does_not_recompile() {
    let module = module_of("M", vec![empty_fn("entry")]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    run_fn(&vm, "entry").expect("run 1");
    run_fn(&vm, "entry").expect("run 2");
    assert_eq!(compiled_count(&vm), 1, "already-compiled entry is not recompiled on re-run");
}

#[test]
fn distinct_functions_each_compile_once() {
    let module = module_of("M", vec![empty_fn("a"), empty_fn("b")]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    run_fn(&vm, "a").expect("run a");
    run_fn(&vm, "b").expect("run b");
    assert_eq!(compiled_count(&vm), 2, "each distinct called function compiles exactly once");
}

#[test]
fn interp_only_function_is_not_compiled() {
    let module = module_of("M", vec![interp_only_fn("f")]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    assert!(!resolve_id(&vm, 0), "interp-only function must not resolve to a JIT entry");
    assert_eq!(compiled_count(&vm), 0, "interp-only function is never compiled");
}

#[test]
fn caller_lazily_compiles_callee_mid_execution() {
    let module = module_of("M", vec![caller_of("A", "B"), empty_fn("B")]);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    run_fn(&vm, "A").expect("run A, which calls (and lazily compiles) B");
    assert_eq!(
        compiled_count(&vm),
        2,
        "the caller A and its callee B — lazily compiled mid-call — are both compiled"
    );
}

#[test]
fn tiering_cold_jit_call_callee_stays_interp() {
    let module = module_of("M", vec![caller_of("A", "B"), empty_fn("B")]);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 2);
    run_fn(&vm, "A").expect("run A");
    assert_eq!(
        compiled_count(&vm),
        1,
        "only entry A compiles; B (1 jit_call < threshold 2) stays on the interpreter"
    );
}

#[test]
fn tiering_rejected_marker_is_negative_cache() {
    assert!(
        z42_jit::test_hooks::rejected_entry_is_null(),
        "null-ptr FnEntry is the Rejected marker"
    );
}

#[test]
fn concurrent_first_call_compiles_exactly_once() {
    let module = module_of("M", vec![empty_fn("f")]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    let first_call = || {
        let w = VmContext::new_with_core(vm.core_arc());
        resolve_id(&w, 0)
    };
    std::thread::scope(|s| {
        let h1 = s.spawn(first_call);
        let h2 = s.spawn(first_call);
        assert!(h1.join().expect("t1"), "thread 1 resolves a valid entry");
        assert!(h2.join().expect("t2"), "thread 2 resolves a valid entry");
    });
    assert_eq!(compiled_count(&vm), 1, "concurrent first-calls compile the function exactly once");
}

#[test]
fn first_touch_profiles_shared_and_distinct_slots() {
    use std::sync::Barrier;

    for width in [1, 2, 4, 8] {
        for shared in [true, false] {
            let slots = if shared { 1 } else { width };
            let module = module_of("M", (0..slots).map(|id| empty_fn(&format!("f{id}"))).collect());
            let vm = VmContext::new();
            install(&vm, &module, default_config()).expect("install");
            let start = Barrier::new(width);
            let samples = std::thread::scope(|s| {
                let mut workers = Vec::new();
                for worker in 0..width {
                    let core = vm.core_arc();
                    let gate = &start;
                    workers.push(s.spawn(move || {
                        let w = VmContext::new_with_core(core);
                        let id = worker % slots;
                        let _ = z42_jit::test_hooks::take_first_touch();
                        gate.wait();
                        assert!(resolve_id(&w, id));
                        let cold = z42_jit::test_hooks::take_first_touch();
                        assert!(resolve_id(&w, id));
                        assert!(
                            z42_jit::test_hooks::take_first_touch().is_none(),
                            "warm hit took the compiler lock"
                        );
                        cold
                    }));
                }
                workers.into_iter().filter_map(|h| h.join().expect("worker")).collect::<Vec<_>>()
            });
            let compiled = samples.iter().filter(|s| s.compile.is_some()).count();
            assert_eq!(compiled, slots);
            assert_eq!(compiled_count(&vm), slots as u64);
            for sample in &samples {
                eprintln!(
                    "workers={width} shared={shared} prepare_ns={} wait_ns={} compile_ns={:?}",
                    sample.prepare.as_nanos(),
                    sample.wait.as_nanos(),
                    sample.compile.map(|d| d.as_nanos())
                );
            }
            eprintln!(
                "compiled={compiled} recheck_hits={} fast_hits={}",
                samples.len() - compiled,
                width - samples.len()
            );
        }
    }
}

#[cfg(feature = "interp")]
#[test]
fn busy_tiered_call_interprets_then_retries() {
    use crate::exec::outcome::ExecOutcome;
    use crate::object::Value;

    let mut b = empty_fn("B");
    b.blocks[0].instructions = vec![Instruction::ConstI64 { dst: 0, val: 13 }];
    b.blocks[0].terminator = Terminator::Throw { reg: 0 };
    let module = module_of("M", vec![caller_of("A", "B"), b, interp_only_fn("C")]);
    let vm = VmContext::new();
    let default_osr = default_config().osr_threshold;
    install_with_thresholds(&vm, &module, 1, 0, default_osr);
    let eng = engine_handle(&vm);
    unsafe { z42_jit::test_hooks::enable_busy_deferrals(eng) };
    assert!(resolve_id(&vm, 0));
    let invoke = || {
        let outcome = invoke_host(&vm, &module, &module.functions[0], &[], default_config())
            .expect("execute A");
        assert!(matches!(outcome, ExecOutcome::Thrown(Value::I64(13))), "{outcome:?}");
        assert_eq!(vm.exec().frame_stack_depth(), 0);
    };
    let eng_addr = eng as usize;
    std::thread::scope(|s| {
        let (ready, acquired) = std::sync::mpsc::channel();
        let (release, done) = std::sync::mpsc::channel();
        s.spawn(move || unsafe {
            z42_jit::test_hooks::with_compiler_held(eng_addr as z42_abi::types::EngineHandle, || {
                ready.send(()).unwrap();
                done.recv_timeout(std::time::Duration::from_secs(10)).expect("callee blocked");
            });
        });
        acquired.recv().unwrap();
        invoke(); // B interpreted
        assert_eq!(slot_probe(&vm, 1), (1, false));
        assert!(!is_compiled(&vm, 1));
        assert!(!resolve_id_tiered(&vm, 2));
        assert_eq!(slot_probe(&vm, 2), (1, true));
        release.send(()).unwrap();
    });
    assert_eq!(unsafe { z42_jit::test_hooks::busy_deferrals(eng) }, 1);
    invoke(); // retry B
    invoke(); // reuse B
    assert!(is_compiled(&vm, 1));
    assert_eq!(slot_probe(&vm, 1), (2, false));
    assert_eq!(compiled_count(&vm), 2);
}

#[cfg(feature = "interp")]
#[test]
#[ignore = "manual paired measurement of tiered compiler contention"]
fn busy_tiered_call_profile() {
    use crate::exec::outcome::ExecOutcome;
    use crate::object::Value;
    use std::time::Instant;

    fn returning(mut f: Function) -> Function {
        f.ret_type = "long".to_string();
        f.blocks[0].terminator = Terminator::Ret { reg: Some(0) };
        f
    }

    fn check_score(vm: &VmContext, module: &Module, slot: usize) {
        let outcome = invoke_host(vm, module, &module.functions[slot], &[], default_config())
            .expect("execute caller");
        assert!(
            matches!(outcome, ExecOutcome::Returned(Some(Value::I64(n))) if n == 42 + slot as i64),
            "slot={slot} outcome={outcome:?}"
        );
    }

    const WORKERS: usize = 8;
    let default_osr = default_config().osr_threshold;
    for (width, slots) in [(1, 1), (WORKERS, 1), (WORKERS, WORKERS)] {
        for defer in [false, true, true, false] {
            let callers = (0..slots).map(|i| returning(caller_of(&format!("a{i}"), &format!("b{i}"))));
            let callees = (0..slots).map(|i| {
                let mut f = returning(empty_fn(&format!("b{i}")));
                f.max_reg = 1;
                f.blocks[0].instructions = vec![
                    Instruction::ConstI64 { dst: 0, val: 35 + i as i64 },
                    Instruction::ConstI64 { dst: 1, val: 7 },
                    Instruction::Add { dst: 0, a: 0, b: 1 },
                ];
                f
            });
            let module = module_of("M", callers.chain(callees).collect());
            let vm = VmContext::new();
            install_with_thresholds(&vm, &module, 1, 0, default_osr);
            let eng = engine_handle(&vm);
            if defer {
                unsafe { z42_jit::test_hooks::enable_busy_deferrals(eng) };
            }
            for id in 0..slots {
                assert!(resolve_id(&vm, id));
            }
            assert_eq!(compiled_count(&vm), slots as u64);
            let gate = std::sync::Barrier::new(width);
            let calls = std::thread::scope(|s| {
                let mut workers = Vec::new();
                for i in 0..width {
                    let core = vm.core_arc();
                    let gate = &gate;
                    let module = &module;
                    workers.push(s.spawn(move || {
                        let w = VmContext::new_with_core(core);
                        let _ = z42_jit::test_hooks::take_first_touch();
                        gate.wait();
                        let start = Instant::now();
                        check_score(&w, module, i % slots);
                        (start, Instant::now(), z42_jit::test_hooks::take_first_touch())
                    }));
                }
                workers.into_iter().map(|w| w.join().unwrap()).collect::<Vec<_>>()
            });
            let origin = calls.iter().map(|c| c.0).min().unwrap();
            let first = calls.iter().map(|c| c.1).min().unwrap() - origin;
            let batch = calls.iter().map(|c| c.1).max().unwrap() - origin;
            let pending = (slots..2 * slots).filter(|&id| !is_compiled(&vm, id)).count();
            let busy = unsafe { z42_jit::test_hooks::busy_deferrals(eng) };
            let compiled = calls.iter().filter_map(|c| c.2?.compile).count();
            assert_eq!(compiled + pending, slots);
            assert_eq!(compiled_count(&vm), (slots + compiled) as u64);
            if width == 1 || !defer {
                assert_eq!((busy, pending), (0, 0));
            }
            let start = Instant::now();
            for slot in 0..slots {
                check_score(&vm, &module, slot);
            }
            let retry = start.elapsed();
            assert!((slots..2 * slots).all(|id| is_compiled(&vm, id)));
            assert_eq!(compiled_count(&vm), (2 * slots) as u64);
            let start = Instant::now();
            for i in 0..1024 {
                check_score(&vm, &module, i % slots);
            }
            let warm = start.elapsed();
            assert_eq!(compiled_count(&vm), (2 * slots) as u64);
            eprintln!(
                "workers={width} slots={slots} defer={defer} busy={busy} pending={pending} first_ns={} batch_ns={} retry_ns={} warm_ns={}",
                first.as_nanos(),
                batch.as_nanos(),
                retry.as_nanos(),
                warm.as_nanos()
            );
            for (i, (start, end, sample)) in calls.into_iter().enumerate() {
                eprintln!(
                    "request={i} slot={} start_ns={} end_ns={} prepare_ns={:?} wait_ns={:?} compile_ns={:?}",
                    i % slots,
                    (start - origin).as_nanos(),
                    (end - origin).as_nanos(),
                    sample.map(|s| s.prepare.as_nanos()),
                    sample.map(|s| s.wait.as_nanos()),
                    sample.and_then(|s| s.compile).map(|d| d.as_nanos())
                );
            }
        }
    }
}

#[test]
fn busy_osr_defers_without_blocking_then_compiles_on_retry() {
    let mut loop_fn = empty_fn("LoopFn");
    loop_fn.ret_type = "long".to_string();
    loop_fn.blocks[0].instructions = vec![Instruction::ConstI64 { dst: 0, val: 7 }];
    loop_fn.blocks[0].terminator = Terminator::Ret { reg: Some(0) };

    let module = module_of("M", vec![loop_fn]);
    let vm = VmContext::new();
    let default_osr = default_config().osr_threshold;
    install_with_thresholds(&vm, &module, 1, 0, default_osr);
    let eng = engine_handle(&vm);
    unsafe { z42_jit::test_hooks::enable_busy_deferrals(eng) };

    let eng_addr = eng as usize;
    std::thread::scope(|s| {
        let (ready, acquired) = std::sync::mpsc::channel();
        let (release, done) = std::sync::mpsc::channel();
        s.spawn(move || unsafe {
            z42_jit::test_hooks::with_compiler_held(eng_addr as z42_abi::types::EngineHandle, || {
                ready.send(()).unwrap();
                done.recv_timeout(std::time::Duration::from_secs(10))
                    .expect("OSR blocked on compiler mutex");
            });
        });
        acquired.recv().unwrap();
        assert!(!super::test_support::resolve_osr(&vm, 0, 0));
        assert_eq!(unsafe { z42_jit::test_hooks::osr_entry_count(eng) }, 0);
        release.send(()).unwrap();
    });

    assert_eq!(unsafe { z42_jit::test_hooks::busy_deferrals(eng) }, 1);
    assert!(super::test_support::resolve_osr(&vm, 0, 0));
    assert_eq!(unsafe { z42_jit::test_hooks::osr_entry_count(eng) }, 1);
    assert_eq!(compiled_count(&vm), 1);
}
