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

/// A function containing an interp-only opcode (`CallNativeVtable`) →
/// `jit_unsupported_reason` returns `Some`, so it must never be JIT-compiled.
fn interp_only_fn(name: &str) -> Function {
    let mut f = empty_fn(name);
    f.blocks[0].instructions = vec![Instruction::CallNativeVtable {
        dst: 0,
        recv: 0,
        vtable_slot: 0,
        args: Box::new([]),
    }];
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

#[test]
fn tier2_background_worker_promotes_hot_callee_and_patches_direct_ic() {
    use super::test_support::{call_fn, compiled_code_addr};
    use crate::exec::outcome::ExecOutcome;
    use crate::object::Value;

    // callee(x: long) -> x * 3 + 7
    let mut callee = empty_fn("callee");
    callee.param_count = 1;
    callee.min_arg = 1;
    callee.max_reg = 3;
    callee.ret_type = "long".to_string();
    callee.param_types = Box::new(["long".into()]);
    callee.blocks[0].instructions = vec![
        Instruction::ConstI64 { dst: 1, val: 3 },
        Instruction::Mul { dst: 2, a: 0, b: 1 },
        Instruction::ConstI64 { dst: 1, val: 7 },
        Instruction::Add { dst: 3, a: 2, b: 1 },
    ];
    callee.blocks[0].terminator = Terminator::Ret { reg: Some(3) };

    // caller(x: long) -> callee(x) + 1 (exercises JitDirectCallIc binding + live Tier-2 patch)
    let mut caller = empty_fn("caller");
    caller.param_count = 1;
    caller.min_arg = 1;
    caller.max_reg = 3;
    caller.ret_type = "long".to_string();
    caller.param_types = Box::new(["long".into()]);
    caller.blocks[0].instructions = vec![
        Instruction::Call(Box::new(CallInsn {
            dst: 1,
            func: "callee".into(),
            args: vec![0].into_boxed_slice(),
            method_type_args: Box::default(),
        })),
        Instruction::ConstI64 { dst: 2, val: 1 },
        Instruction::Add { dst: 3, a: 1, b: 2 },
    ];
    caller.blocks[0].terminator = Terminator::Ret { reg: Some(3) };

    let module = module_of("M", vec![caller, callee]);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    let eng = engine_handle(&vm);
    unsafe { z42_jit::test_hooks::set_tier2_threshold(eng, 4) };

    // First invocation compiles both `caller` (id 0) and `callee` (id 1) at Tier 0 (x86_64 SysV)
    // or Tier 1 (other targets) and registers `caller`'s inline `JitDirectCallIc` for live patch.
    let out1 = call_fn(&vm, &module, &module.functions[0], &[Value::I64(10)]).expect("run 1");
    assert!(matches!(out1, ExecOutcome::Returned(Some(Value::I64(38)))), "{out1:?}");
    let initial_tier = unsafe { z42_jit::test_hooks::entry_tier(eng, 1) };
    assert!(initial_tier <= 1, "expected initial tier 0 or 1, got {initial_tier}");
    let initial_callee_addr = compiled_code_addr(&vm, 1);
    assert_ne!(initial_callee_addr, 0);

    // Drive `callee` past `tier2_threshold = 4`.
    for x in 1..=5i64 {
        let out = call_fn(&vm, &module, &module.functions[1], &[Value::I64(x)]).expect("callee");
        let expected = x * 3 + 7;
        assert!(
            matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == expected),
            "{out:?}"
        );
    }

    // Wait for the background `z42-jit-tier2` worker to finish upgrading `callee` to Tier 2.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while unsafe { z42_jit::test_hooks::entry_tier(eng, 1) } < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for background Tier-2 promotion"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(unsafe { z42_jit::test_hooks::tier2_compiled_count(eng) } >= 1);
    let tier2_callee_addr = compiled_code_addr(&vm, 1);
    assert_ne!(tier2_callee_addr, 0);
    assert_ne!(
        tier2_callee_addr, initial_callee_addr,
        "Tier-2 recompilation must publish a distinct opt_level=speed RX code address"
    );

    // Drive `caller` past `tier2_threshold = 4` as well; once both Tier-0 functions on the
    // slab have upgraded to Tier 2, the Tier-0 slab must be reclaimed (unmapped).
    for x in 20..=25i64 {
        let out_after =
            call_fn(&vm, &module, &module.functions[0], &[Value::I64(x)]).expect("post-tier2 caller");
        let expected = x * 3 + 8;
        assert!(
            matches!(out_after, ExecOutcome::Returned(Some(Value::I64(v))) if v == expected),
            "{out_after:?}"
        );
    }
    if initial_tier == 0 {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while unsafe { z42_jit::test_hooks::entry_tier(eng, 0) } < 2
            || unsafe { z42_jit::test_hooks::tier0_reclaimed_slabs(eng) } == 0
        {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for Tier-0 slab reclamation after Tier-2 upgrade"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            unsafe { z42_jit::test_hooks::tier0_reclaimed_slabs(eng) } >= 1,
            "Tier-0 slab must be unmapped once all functions on it upgrade to Tier 2"
        );
    }
}

#[test]
fn tier0_exception_table_catches_local_and_callee_throws_and_reclaims_slab() {
    use super::test_support::call_fn;
    use crate::exec::outcome::ExecOutcome;
    use crate::object::Value;
    use crate::zpkg::ir::{BasicBlock, ExceptionEntry, FunctionCold};

    let blk = |label: &str, instructions: Vec<Instruction>, terminator: Terminator| BasicBlock {
        label: label.to_owned().into(),
        instructions,
        terminator,
    };

    // `boom(x)`: throws `x` directly.
    let mut boom = empty_fn("boom");
    boom.param_count = 1;
    boom.min_arg = 1;
    boom.max_reg = 1;
    boom.blocks[0].terminator = Terminator::Throw { reg: 0 };

    // `runner(mode)`:
    // - entry (in try 0..handler): if mode == 0 -> local_throw, else call_throw
    // - local_throw (in try): local Throw(100)
    // - call_throw (in try): Call boom(200) -> Ret
    // - handler (catch wildcard -> reg 3): return reg 3 + 1
    let mut runner = empty_fn("runner");
    runner.param_count = 1;
    runner.min_arg = 1;
    runner.max_reg = 5;
    runner.blocks = vec![
        blk(
            "entry",
            vec![
                Instruction::ConstI64 { dst: 1, val: 0 },
                Instruction::Eq { dst: 2, a: 0, b: 1 },
            ],
            Terminator::BrCond {
                cond: 2,
                true_label: "local_throw".into(),
                false_label: "call_throw".into(),
            },
        ),
        blk(
            "local_throw",
            vec![Instruction::ConstI64 { dst: 4, val: 100 }],
            Terminator::Throw { reg: 4 },
        ),
        blk(
            "call_throw",
            vec![
                Instruction::ConstI64 { dst: 4, val: 200 },
                Instruction::Call(Box::new(CallInsn {
                    dst: 5,
                    func: "boom".into(),
                    args: vec![4].into_boxed_slice(),
                    method_type_args: Box::default(),
                })),
            ],
            Terminator::Ret { reg: Some(5) },
        ),
        blk(
            "handler",
            vec![
                Instruction::ConstI64 { dst: 4, val: 1 },
                Instruction::Add { dst: 5, a: 3, b: 4 },
            ],
            Terminator::Ret { reg: Some(5) },
        ),
    ];
    runner.cold = Some(Box::new(FunctionCold {
        exception_table: Box::new([ExceptionEntry {
            try_start: "entry".into(),
            try_end: "handler".into(),
            catch_label: "handler".into(),
            catch_type: None,
            catch_reg: 3,
        }]),
        ..Default::default()
    }));

    // `entry(mode)`: calls `runner(mode)` so `runner` compiles via `resolve_fn_by_id_tiered` (Tier 0).
    let mut entry = empty_fn("entry");
    entry.param_count = 1;
    entry.min_arg = 1;
    entry.max_reg = 2;
    entry.blocks[0].instructions = vec![Instruction::Call(Box::new(CallInsn {
        dst: 1,
        func: "runner".into(),
        args: vec![0].into_boxed_slice(),
        method_type_args: Box::default(),
    }))];
    entry.blocks[0].terminator = Terminator::Ret { reg: Some(1) };

    let mut module = module_of("M", vec![entry, runner, boom]);
    crate::loader::build_block_indices(&mut module);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    let eng = engine_handle(&vm);
    unsafe { z42_jit::test_hooks::set_tier2_threshold(eng, 4) };

    // Local throw inside try region -> caught via `install_local_catch` -> 100 + 1 = 101.
    let out_local = call_fn(&vm, &module, &module.functions[0], &[Value::I64(0)]).expect("local");
    assert!(
        matches!(out_local, ExecOutcome::Returned(Some(Value::I64(101)))),
        "{out_local:?}"
    );
    #[cfg(any(
        all(
            target_arch = "x86_64",
            any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                target_os = "windows"
            )
        ),
        all(
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos", target_os = "android")
        )
    ))]
    assert_eq!(
        unsafe { z42_jit::test_hooks::entry_tier(eng, 1) },
        0,
        "exception-bearing function must compile at Tier 0 on x86_64/aarch64"
    );

    // Callee throw inside try region -> caught via `install_catch` -> 200 + 1 = 201.
    let out_callee = call_fn(&vm, &module, &module.functions[0], &[Value::I64(1)]).expect("callee");
    assert!(
        matches!(out_callee, ExecOutcome::Returned(Some(Value::I64(201)))),
        "{out_callee:?}"
    );

    // Drive both `runner` (id 1) and `boom` (id 2) past `tier2_threshold = 4` and verify
    // the Tier 0 slab is reclaimed once both upgrade to Tier 2.
    for _ in 0..6 {
        let out = call_fn(&vm, &module, &module.functions[0], &[Value::I64(1)]).expect("hot");
        assert!(
            matches!(out, ExecOutcome::Returned(Some(Value::I64(201)))),
            "{out:?}"
        );
    }
    #[cfg(any(
        all(
            target_arch = "x86_64",
            any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                target_os = "windows"
            )
        ),
        all(
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos", target_os = "android")
        )
    ))]
    {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while unsafe { z42_jit::test_hooks::entry_tier(eng, 1) } < 2
            || unsafe { z42_jit::test_hooks::entry_tier(eng, 2) } < 2
            || unsafe { z42_jit::test_hooks::tier0_reclaimed_slabs(eng) } == 0
        {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for Tier-0 exception function slab reclamation"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            unsafe { z42_jit::test_hooks::tier0_reclaimed_slabs(eng) } >= 1,
            "Tier-0 slab must be unmapped once exception-bearing functions upgrade to Tier 2"
        );
    }
}

#[test]
fn tier0_invoke_entry_f64_nan_and_shift_semantics() {
    use super::test_support::call_fn;
    use crate::exec::outcome::ExecOutcome;
    use crate::object::Value;

    // f64_ops(a: double, b: double) -> -((a + b) * (a - b) / 2.0)
    let mut f64_ops = empty_fn("f64_ops");
    f64_ops.param_count = 2;
    f64_ops.min_arg = 2;
    f64_ops.max_reg = 7;
    f64_ops.ret_type = "double".to_string();
    f64_ops.param_types = Box::new(["double".into(), "double".into()]);
    f64_ops.blocks[0].instructions = vec![
        Instruction::Add { dst: 2, a: 0, b: 1 },
        Instruction::Sub { dst: 3, a: 0, b: 1 },
        Instruction::Mul { dst: 4, a: 2, b: 3 },
        Instruction::ConstF64 { dst: 5, val: 2.0 },
        Instruction::Div { dst: 6, a: 4, b: 5 },
        Instruction::Neg { dst: 7, src: 6 },
    ];
    f64_ops.blocks[0].terminator = Terminator::Ret { reg: Some(7) };

    // f64_cmp_mask(a: double, b: double) -> bitmask of (eq, ne, lt, le, gt, ge)
    let mut f64_cmp = empty_fn("f64_cmp");
    f64_cmp.param_count = 2;
    f64_cmp.min_arg = 2;
    f64_cmp.max_reg = 9;
    f64_cmp.ret_type = "bool".to_string();
    f64_cmp.param_types = Box::new(["double".into(), "double".into()]);
    f64_cmp.blocks[0].instructions = vec![
        Instruction::Eq { dst: 2, a: 0, b: 1 },
        Instruction::Ne { dst: 3, a: 0, b: 1 },
        Instruction::Lt { dst: 4, a: 0, b: 1 },
        Instruction::Le { dst: 5, a: 0, b: 1 },
        Instruction::Gt { dst: 6, a: 0, b: 1 },
        Instruction::Ge { dst: 7, a: 0, b: 1 },
        // For NaN: only `ne` (reg 3) must be true; all others false.
        // Combine: (eq || lt || le || gt || ge) == false && ne == true -> return `ne && !(eq || lt || le || gt || ge)`.
        Instruction::Or { dst: 8, a: 2, b: 4 },
        Instruction::Or { dst: 8, a: 8, b: 5 },
        Instruction::Or { dst: 8, a: 8, b: 6 },
        Instruction::Or { dst: 8, a: 8, b: 7 },
        Instruction::Not { dst: 8, src: 8 },
        Instruction::And { dst: 9, a: 3, b: 8 },
    ];
    f64_cmp.blocks[0].terminator = Terminator::Ret { reg: Some(9) };

    // shift_ops(x: long, s: long) -> ((x << s) >> 2)
    let mut shift_ops = empty_fn("shift_ops");
    shift_ops.param_count = 2;
    shift_ops.min_arg = 2;
    shift_ops.max_reg = 4;
    shift_ops.ret_type = "long".to_string();
    shift_ops.param_types = Box::new(["long".into(), "long".into()]);
    shift_ops.blocks[0].instructions = vec![
        Instruction::Shl { dst: 2, a: 0, b: 1 },
        Instruction::ConstI64 { dst: 3, val: 2 },
        Instruction::Shr { dst: 4, a: 2, b: 3 },
    ];
    shift_ops.blocks[0].terminator = Terminator::Ret { reg: Some(4) };

    let module = module_of("M", vec![f64_ops, f64_cmp, shift_ops]);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    let eng = engine_handle(&vm);

    // Direct `invoke_entry` on `f64_ops`: -((5+3)*(5-3)/2) = -8.0, compiled at Tier 0!
    let out_f = call_fn(
        &vm,
        &module,
        &module.functions[0],
        &[Value::F64(5.0), Value::F64(3.0)],
    )
    .expect("f64_ops");
    assert!(
        matches!(out_f, ExecOutcome::Returned(Some(Value::F64(v))) if (v - (-8.0)).abs() < 1e-12),
        "{out_f:?}"
    );
    #[cfg(any(
        all(
            target_arch = "x86_64",
            any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                target_os = "windows"
            )
        ),
        all(
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos", target_os = "android")
        )
    ))]
    assert_eq!(
        unsafe { z42_jit::test_hooks::entry_tier(eng, 0) },
        0,
        "invoke_entry must compile at Tier 0 when jit_threshold > 0"
    );

    // NaN comparisons: `ne` is true and `eq/lt/le/gt/ge` are all false.
    let out_nan = call_fn(
        &vm,
        &module,
        &module.functions[1],
        &[Value::F64(f64::NAN), Value::F64(1.0)],
    )
    .expect("f64_cmp nan");
    assert!(
        matches!(out_nan, ExecOutcome::Returned(Some(Value::Bool(true)))),
        "{out_nan:?}"
    );
    // Ordered unequal (1.0 vs 2.0): `lt` and `le` are true so combined mask is false.
    let out_ord = call_fn(
        &vm,
        &module,
        &module.functions[1],
        &[Value::F64(1.0), Value::F64(2.0)],
    )
    .expect("f64_cmp ord");
    assert!(
        matches!(out_ord, ExecOutcome::Returned(Some(Value::Bool(false)))),
        "{out_ord:?}"
    );

    // Signed shifts with negative value and shift count > 63 (masked by 63).
    let out_sh = call_fn(
        &vm,
        &module,
        &module.functions[2],
        &[Value::I64(-16), Value::I64(67)], // 67 & 63 == 3 -> (-16 << 3) >> 2 == -32
    )
    .expect("shift_ops");
    assert!(
        matches!(out_sh, ExecOutcome::Returned(Some(Value::I64(-32)))),
        "{out_sh:?}"
    );
}

fn tier0_sum_module() -> Module {
    let blk = |label: &str, instructions: Vec<Instruction>, terminator: Terminator| BasicBlock {
        label: label.to_owned().into(),
        instructions,
        terminator,
    };

    // sum_to(n: long) -> 1 + 2 + ... + n
    // r0 = n, r1 = acc (0), r2 = i (1), r3 = 1, r4 = (i <= n)
    let mut sum_to = empty_fn("sum_to");
    sum_to.param_count = 1;
    sum_to.min_arg = 1;
    sum_to.max_reg = 4;
    sum_to.ret_type = "long".to_string();
    sum_to.param_types = Box::new(["long".into()]);
    sum_to.blocks = vec![
        blk(
            "entry",
            vec![
                Instruction::ConstI64 { dst: 1, val: 0 },
                Instruction::ConstI64 { dst: 2, val: 1 },
                Instruction::ConstI64 { dst: 3, val: 1 },
            ],
            Terminator::Br {
                label: "loop_hdr".into(),
            },
        ),
        blk(
            "loop_hdr",
            vec![Instruction::Le { dst: 4, a: 2, b: 0 }],
            Terminator::BrCond {
                cond: 4,
                true_label: "body".into(),
                false_label: "done".into(),
            },
        ),
        blk(
            "body",
            vec![
                Instruction::Add { dst: 1, a: 1, b: 2 },
                Instruction::Add { dst: 2, a: 2, b: 3 },
            ],
            Terminator::Br {
                label: "loop_hdr".into(),
            },
        ),
        blk("done", Vec::new(), Terminator::Ret { reg: Some(1) }),
    ];

    let mut module = module_of("M", vec![sum_to]);
    crate::loader::build_block_indices(&mut module);
    module
}

#[test]
fn tier0_long_loop_triggers_in_place_osr_and_returns_exact_sum() {
    use super::test_support::call_fn;
    use crate::exec::outcome::ExecOutcome;
    use crate::object::Value;

    let module = tier0_sum_module();
    let vm = VmContext::new();
    install_with_thresholds(&vm, &module, 1, 0, 512);
    let eng = engine_handle(&vm);

    // Single invocation of a 5000-iteration loop: starts in Tier 0 and OSRs mid-loop.
    let n = 5000i64;
    let expected = n * (n + 1) / 2;
    let out = call_fn(&vm, &module, &module.functions[0], &[Value::I64(n)]).expect("sum_to");
    assert!(
        matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == expected),
        "{out:?}"
    );
    #[cfg(any(
        all(
            target_arch = "x86_64",
            any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                target_os = "windows"
            )
        ),
        all(
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos", target_os = "android")
        )
    ))]
    assert!(
        unsafe { z42_jit::test_hooks::osr_entry_count(eng) } >= 1,
        "long Tier 0 loop must trigger in-place OSR into Cranelift"
    );
}

#[test]
fn tier0_inlines_bool_char_and_integer_convert_with_exact_semantics() {
    use super::test_support::call_fn;
    use crate::exec::outcome::ExecOutcome;
    use crate::object::Value;

    // f_bool(a: bool, b: bool) -> (a && b) != (a || b)  [i.e. a XOR b]
    let mut f_bool = empty_fn("f_bool");
    f_bool.param_count = 2;
    f_bool.min_arg = 2;
    f_bool.max_reg = 4;
    f_bool.ret_type = "bool".to_string();
    f_bool.param_types = Box::new(["bool".into(), "bool".into()]);
    f_bool.blocks[0].instructions = vec![
        Instruction::And { dst: 2, a: 0, b: 1 },
        Instruction::Or { dst: 3, a: 0, b: 1 },
        Instruction::Ne { dst: 4, a: 2, b: 3 },
    ];
    f_bool.blocks[0].terminator = Terminator::Ret { reg: Some(4) };

    // f_char(a: char, b: char) -> (a < b) || (a == b)  [i.e. a <= b]
    let mut f_char = empty_fn("f_char");
    f_char.param_count = 2;
    f_char.min_arg = 2;
    f_char.max_reg = 4;
    f_char.ret_type = "bool".to_string();
    f_char.param_types = Box::new(["char".into(), "char".into()]);
    f_char.blocks[0].instructions = vec![
        Instruction::Lt { dst: 2, a: 0, b: 1 },
        Instruction::Eq { dst: 3, a: 0, b: 1 },
        Instruction::Or { dst: 4, a: 2, b: 3 },
    ];
    f_char.blocks[0].terminator = Terminator::Ret { reg: Some(4) };

    // f_conv(x: long) -> ((double)(int)x) + (double)(uint)(int)x
    let mut f_conv = empty_fn("f_conv");
    f_conv.param_count = 1;
    f_conv.min_arg = 1;
    f_conv.max_reg = 5;
    f_conv.ret_type = "double".to_string();
    f_conv.param_types = Box::new(["long".into()]);
    f_conv.blocks[0].instructions = vec![
        Instruction::Convert {
            dst: 1,
            src: 0,
            to_tag: z42_abi::types::type_tag::I32,
        },
        Instruction::Convert {
            dst: 2,
            src: 1,
            to_tag: z42_abi::types::type_tag::F64,
        },
        Instruction::Convert {
            dst: 3,
            src: 1,
            to_tag: z42_abi::types::type_tag::U32,
        },
        Instruction::Convert {
            dst: 4,
            src: 3,
            to_tag: z42_abi::types::type_tag::F64,
        },
        Instruction::Add { dst: 5, a: 2, b: 4 },
    ];
    f_conv.blocks[0].terminator = Terminator::Ret { reg: Some(5) };

    let mut module = module_of("M", vec![f_bool, f_char, f_conv]);
    crate::loader::build_block_indices(&mut module);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    let eng = engine_handle(&vm);

    for (a, b) in [(false, false), (false, true), (true, false), (true, true)] {
        let out = call_fn(&vm, &module, &module.functions[0], &[Value::Bool(a), Value::Bool(b)])
            .expect("f_bool");
        assert!(
            matches!(out, ExecOutcome::Returned(Some(Value::Bool(v))) if v == (a ^ b)),
            "a={a} b={b} -> {out:?}"
        );
    }
    for (a, b) in [('a', 'b'), ('z', 'z'), ('z', 'a'), ('\u{1F600}', '\u{1F601}')] {
        let out = call_fn(&vm, &module, &module.functions[1], &[Value::Char(a), Value::Char(b)])
            .expect("f_char");
        assert!(
            matches!(out, ExecOutcome::Returned(Some(Value::Bool(v))) if v == (a <= b)),
            "a={a:?} b={b:?} -> {out:?}"
        );
    }
    // 0x1_FFFF_FFFFi64 -> (int) = -1, (uint)(int) = 4294967295 -> -1.0 + 4294967295.0 = 4294967294.0
    let out = call_fn(&vm, &module, &module.functions[2], &[Value::I64(0x1_FFFF_FFFF)])
        .expect("f_conv");
    assert!(
        matches!(out, ExecOutcome::Returned(Some(Value::F64(v))) if v == 4_294_967_294.0),
        "{out:?}"
    );
    #[cfg(any(
        all(
            target_arch = "x86_64",
            any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                target_os = "windows"
            )
        ),
        all(
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos", target_os = "android")
        )
    ))]
    for id in 0..3 {
        assert_eq!(
            unsafe { z42_jit::test_hooks::entry_tier(eng, id) },
            0,
            "function {id} must run at Tier 0"
        );
    }
}






#[test]
#[cfg(any(
    all(target_arch = "x86_64", any(target_os = "linux", target_os = "macos", target_os = "windows")),
    all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))
))]
fn tier0_osr_credits_the_vm_safepoint_interval() {
    use super::test_support::call_fn;
    use crate::exec::outcome::ExecOutcome;
    use crate::object::Value;

    let mut entries = Vec::new();
    // Frequent polls must not make a short loop hot. A single long interval
    // can already cross the threshold. Use a fresh VM and slot for each case.
    for (stride, threshold, n) in [(1, 512, 32), (64, 512, 200), (64, 512, 600), (2048, 1800, 2500)] {
        let module = tier0_sum_module();
        let mut settings = crate::config::RuntimeConfig::from_getter(|_| None);
        settings.safepoint_throttle = stride;
        let vm = crate::vm::jit_test_context(settings);
        install_with_thresholds(&vm, &module, 1, 0, threshold);
        let eng = engine_handle(&vm);
        unsafe { z42_jit::test_hooks::set_tier2_threshold(eng, 0) };
        let out = call_fn(&vm, &module, &module.functions[0], &[Value::I64(n)]).expect("sum_to");
        assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == n * (n + 1) / 2));
        assert_eq!(unsafe { z42_jit::test_hooks::entry_tier(eng, 0) }, 0);
        entries.push(unsafe { z42_jit::test_hooks::osr_entry_count(eng) });
    }
    assert_eq!(entries, [0, 0, 1, 1]);
}

#[test]
#[cfg(any(
    all(target_arch = "x86_64", any(target_os = "linux", target_os = "macos", target_os = "windows")),
    all(target_arch = "aarch64", any(target_os = "linux", target_os = "macos"))
))]
fn tier0_dual_backedge_osr_resumes_at_the_selected_target() {
    use super::test_support::call_fn;
    use crate::exec::outcome::ExecOutcome;
    use crate::object::Value;

    let block = |label: &str, instructions, terminator| BasicBlock {
        label: label.to_owned().into(),
        instructions,
        terminator,
    };
    let check = || Terminator::Br { label: "check".into() };
    let mut entries = Vec::new();
    // Only dispatch has backward edges. A wrong OSR target changes the sum,
    // and polling both edges would promote even the 300-iteration loop.
    for (a, b, step) in [(3, 4, 1), (4, 3, 2)] {
        let mut f = empty_fn("dual");
        f.param_count = 1;
        f.min_arg = 1;
        f.max_reg = 6;
        f.ret_type = "long".to_string();
        f.param_types = Box::new(["long".into()]);
        f.blocks = vec![
            block(
                "entry",
                vec![
                    Instruction::ConstI64 { dst: 1, val: 0 },
                    Instruction::ConstI64 { dst: 2, val: 0 },
                    Instruction::ConstI64 { dst: 3, val: 1 },
                    Instruction::ConstI64 { dst: 4, val: 2 },
                    Instruction::Le { dst: 5, a, b },
                ],
                check(),
            ),
            block("left", vec![Instruction::Add { dst: 1, a: 1, b: 3 }], check()),
            block("right", vec![Instruction::Add { dst: 1, a: 1, b: 4 }], check()),
            block(
                "check",
                vec![
                    Instruction::Add { dst: 2, a: 2, b: 3 },
                    Instruction::Le { dst: 6, a: 2, b: 0 },
                ],
                Terminator::BrCond {
                    cond: 6,
                    true_label: "dispatch".into(),
                    false_label: "done".into(),
                },
            ),
            block(
                "dispatch",
                vec![],
                Terminator::BrCond {
                    cond: 5,
                    true_label: "left".into(),
                    false_label: "right".into(),
                },
            ),
            block("done", vec![], Terminator::Ret { reg: Some(1) }),
        ];
        let mut module = module_of("M", vec![f]);
        crate::loader::build_block_indices(&mut module);
        for n in [300, 5000] {
            let mut settings = crate::config::RuntimeConfig::from_getter(|_| None);
            settings.safepoint_throttle = 64;
            let vm = crate::vm::jit_test_context(settings);
            install_with_thresholds(&vm, &module, 1, 0, 512);
            let eng = engine_handle(&vm);
            unsafe { z42_jit::test_hooks::set_tier2_threshold(eng, 0) };
            let out = call_fn(&vm, &module, &module.functions[0], &[Value::I64(n)]).expect("dual");
            assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == n * step), "{out:?}");
            assert_eq!(unsafe { z42_jit::test_hooks::entry_tier(eng, 0) }, 0);
            entries.push(unsafe { z42_jit::test_hooks::osr_entry_count(eng) });
        }
    }
    assert_eq!(entries, [0, 1, 0, 1]);
}

#[cfg(feature = "interp")]
#[test]
fn osr_preserves_the_normal_entry_and_root_mask() {
    use super::test_support::{invoke_baseline, resolve_osr};
    use crate::exec::services::JIT_IR_COUNTS;
    use crate::object::Value;

    for cached in [false, true] {
        let module = tier0_sum_module();
        let vm = VmContext::new();
        let func = &module.functions[0];
        if cached {
            let _ = invoke_baseline(&vm, &module, func, &[Value::I64(3)]).expect("warm interpreter");
        }
        install_with_threshold(&vm, &module, 1);
        let mask = func.jit_gc_root_mask();
        JIT_IR_COUNTS.set((0, 0));
        assert!(resolve_osr(&vm, 0, 1));
        assert!(resolve_osr(&vm, 0, 1));
        assert_eq!(JIT_IR_COUNTS.get(), (1, usize::from(!cached)));
        assert_eq!(func.jit_gc_root_mask(), mask);
        assert!(!is_compiled(&vm, 0));
        assert_eq!(compiled_count(&vm), 1);
        assert!(resolve_id(&vm, 0));
        assert!(is_compiled(&vm, 0));
        assert_eq!(compiled_count(&vm), 2);
    }
}

#[test]
#[ignore = "manual cold OSR compile microbenchmark"]
fn osr_compile_profile() {
    use super::test_support::resolve_osr;
    let mut elapsed = std::time::Duration::ZERO;
    for _ in 0..100 {
        let module = tier0_sum_module();
        let vm = VmContext::new();
        install_with_threshold(&vm, &module, 1);
        let start = std::time::Instant::now();
        assert!(resolve_osr(&vm, 0, 1));
        elapsed += start.elapsed();
        assert_eq!(compiled_count(&vm), 1);
    }
    eprintln!("osr_compile_ns={}", elapsed.as_nanos() / 100);
}

#[test]
#[ignore = "manual OSR cache hit microbenchmark"]
fn osr_cache_hit_profile() {
    use super::test_support::resolve_osr;
    let module = tier0_sum_module();
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    assert!(resolve_osr(&vm, 0, 1));
    let start = std::time::Instant::now();
    for _ in 0..200_000 {
        assert!(std::hint::black_box(resolve_osr(&vm, 0, 1)));
    }
    eprintln!("osr_hit_ns={}", start.elapsed().as_nanos() as f64 / 200_000.0);
    assert_eq!(compiled_count(&vm), 1);
}

#[test]
fn concurrent_osr_requests_publish_one_entry() {
    use super::test_support::resolve_osr;
    let module = tier0_sum_module();
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    let gate = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let core = vm.core_arc();
            let start = &gate;
            scope.spawn(move || {
                let worker = VmContext::new_with_core(core);
                start.wait();
                assert!(resolve_osr(&worker, 0, 1));
            });
        }
    });
    assert!(resolve_osr(&vm, 0, 1));
    assert_eq!(compiled_count(&vm), 1);
}

#[test]
fn rejected_osr_header_is_cached_without_compiling() {
    let module = module_of("M", vec![interp_only_fn("unsupported")]);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    for _ in 0..2 {
        assert!(!super::test_support::resolve_osr(&vm, 0, 0));
        assert_eq!(unsafe { z42_jit::test_hooks::osr_entry_count(engine_handle(&vm)) }, 1);
    }
    assert_eq!(compiled_count(&vm), 0);
}
