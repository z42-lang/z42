//! Unit tests for lazy per-function JIT (lazy-per-function-jit).
//!
//! These drive the lazy primitive directly — `compile::state::install` + `run_fn` +
//! `JitRuntime::resolve_fn_by_id` — on hand-built empty/interp-only functions.
//! End-to-end coverage of real cross-function `Call`s (a caller compiling its
//! callee on first invocation) lives in the golden suite (`xtask test e2e
//! --mode jit`, all outputs byte-identical to interp); here we prove the
//! compile-on-first-call bookkeeping, the "uncalled ⇒ never compiled" invariant,
//! idempotency, the interp-only skip, and thread-safe single-compilation.

use super::test_support::install_tuned;
use super::test_support::install;
use crate::components::jit_rt::run_fn;
use crate::metadata::{Function, Module};
use crate::zpkg::ir::{BasicBlock, CallInsn, Instruction, Terminator};
use crate::zpkg::ir::ExecMode;
use crate::vm::VmContext;

/// A JIT-translatable function whose body is a bare `return;` (no `Call`, no
/// interp-only opcode → `jit_unsupported_reason` is `None`).
fn empty_fn(name: &str) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: 0,
        ret_type: "void".to_string(),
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
        frame_meta: None,
    })
}

/// A function containing an interp-only opcode (`LoadLocalAddr`) →
/// `jit_unsupported_reason` returns `Some`, so it must never be JIT-compiled.
fn interp_only_fn(name: &str) -> Function {
    let mut f = empty_fn(name);
    f.blocks[0].instructions = vec![Instruction::LoadLocalAddr { dst: 0, slot: 0 }];
    f
}

/// A JIT-translatable function whose body calls `callee` then returns. Its
/// `resolved` token table is left unset, so at translate time the `Call`'s
/// method_id is UNRESOLVED and `jit_call` resolves `callee` by name at runtime
/// (module.func_index) — the path that lazily compiles the callee.
fn caller_of(name: &str, callee: &str) -> Function {
    let mut f = empty_fn(name);
    f.blocks[0].instructions = vec![Instruction::Call(Box::new(CallInsn {
        dst: 0,
        func: callee.to_string(),
        args: Vec::new().into_boxed_slice(),
        method_type_args: Box::default(),
    }))];
    f
}

fn module_of(name: &str, functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
    Module::new(crate::zpkg::image::ModuleData {
        name: name.to_string(),
        string_pool: Vec::new(),
        classes: Vec::new(),
        func_index,
    }, functions, rustc_hash::FxHashMap::default())
}

/// VM-wide total (every thread's shard).
fn compiled_count(vm: &VmContext) -> u64 {
    vm.core().diagnostics().snapshot(vm.core().threads()).jit_methods_compiled
}

#[test]
fn setup_compiles_nothing() {
    let module = module_of("M", vec![empty_fn("entry"), empty_fn("a"), empty_fn("b")]);
    let vm = VmContext::new();
    install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    assert_eq!(compiled_count(&vm), 0, "setup must not compile any function");
}

#[test]
fn run_entry_compiles_only_the_entry() {
    let module = module_of("M", vec![empty_fn("entry"), empty_fn("unused_a"), empty_fn("unused_b")]);
    let vm = VmContext::new();
    install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    run_fn(&vm, "entry").expect("run entry");
    assert_eq!(compiled_count(&vm), 1,
        "only the called entry compiles; the two unused functions stay uncompiled");
}

#[test]
fn second_run_does_not_recompile() {
    let module = module_of("M", vec![empty_fn("entry")]);
    let vm = VmContext::new();
    install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    run_fn(&vm, "entry").expect("run 1");
    run_fn(&vm, "entry").expect("run 2");
    assert_eq!(compiled_count(&vm), 1, "already-compiled entry is not recompiled on re-run");
}

#[test]
fn distinct_functions_each_compile_once() {
    let module = module_of("M", vec![empty_fn("a"), empty_fn("b")]);
    let vm = VmContext::new();
    install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    run_fn(&vm, "a").expect("run a");
    run_fn(&vm, "b").expect("run b");
    assert_eq!(compiled_count(&vm), 2, "each distinct called function compiles exactly once");
}

#[test]
fn interp_only_function_is_not_compiled() {
    // `resolve_fn_by_id` returns None for a function the JIT can't translate,
    // leaving it to the interpreter fallback — and never bumps the compile count.
    let module = module_of("M", vec![interp_only_fn("f")]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    let resolved = rt.resolve_fn_by_id(&vm, 0);
    assert!(resolved.is_none(), "interp-only function must not resolve to a JIT entry");
    assert_eq!(compiled_count(&vm), 0, "interp-only function is never compiled");
}

#[test]
fn caller_lazily_compiles_callee_mid_execution() {
    // The crux of lazy JIT: A is JIT-compiled and running native code; calling B
    // triggers B's lazy compile (declare + translate + finalize_definitions)
    // WHILE A's native frame is still live on the stack. This asserts that
    // finalizing a new function does not invalidate the already-running caller's
    // code pages — the property that makes per-function lazy compilation sound.
    let module = module_of("M", vec![caller_of("A", "B"), empty_fn("B")]);
    let vm = VmContext::new();
    // runtime-jit-tiering: this test is about the mid-execution compile property
    // (orthogonal to tiering), so force threshold=1 → B compiles on its first
    // jit_call. (Deterministic regardless of Z42_JIT_THRESHOLD in the env.)
    install_tuned(&vm, &module, |rt| rt.jit_threshold = 1);
    run_fn(&vm, "A").expect("run A, which calls (and lazily compiles) B");
    assert_eq!(compiled_count(&vm), 2,
        "the caller A and its callee B — lazily compiled mid-call — are both compiled");
}

#[test]
fn tiering_cold_jit_call_callee_stays_interp() {
    // runtime-jit-tiering Phase 1a: a jit_call'd callee below the threshold does
    // NOT compile — it runs on the interpreter (cold tier). Here A (entry, always
    // compiled) calls B once with threshold=2 → B stays uncompiled.
    let module = module_of("M", vec![caller_of("A", "B"), empty_fn("B")]);
    let vm = VmContext::new();
    install_tuned(&vm, &module, |rt| rt.jit_threshold = 2);
    run_fn(&vm, "A").expect("run A");
    assert_eq!(compiled_count(&vm), 1,
        "only entry A compiles; B (1 jit_call < threshold 2) stays on the interpreter");
}

#[test]
fn tiering_rejected_marker_is_negative_cache() {
    // The OSR entry cache's negative marker: a null-ptr FnEntry means "no OSR
    // variant" (untranslatable / compile-failed), cached so it isn't re-attempted.
    // (Per-function slots: see `lazy_load_tests::*_is_negative_cached`.)
    let r = crate::components::jit_rt::runtime::frame::FnEntry::rejected();
    assert!(r.is_rejected(), "null-ptr FnEntry is the Rejected marker");
    assert!(r.ptr.is_null());
}

#[test]
fn concurrent_first_call_compiles_exactly_once() {
    // Two threads — each on its own context of the same VM — race to first-call
    // the same slot; the Mutex + OnceLock double-check must compile it exactly once.
    let module = module_of("M", vec![empty_fn("f")]);
    let vm = VmContext::new();
    install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    let first_call = || {
        let w = VmContext::new_with_core(vm.core_arc());
        crate::components::jit_rt::state::runtime(&w).expect("shared JIT").resolve_fn_by_id(&w, 0).is_some()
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
    use crate::components::jit_rt::state::FIRST_TOUCH;
    use std::sync::Barrier;

    for width in [1, 2, 4, 8] {
        for shared in [true, false] {
            let slots = if shared { 1 } else { width };
            let module = module_of("M", (0..slots).map(|id| empty_fn(&format!("f{id}"))).collect());
            let vm = VmContext::new();
            let rt = install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
            let start = Barrier::new(width);
            let samples = std::thread::scope(|s| {
                let mut workers = Vec::new();
                for worker in 0..width {
                    let core = vm.core_arc();
                    let gate = &start;
                    workers.push(s.spawn(move || {
                        let w = VmContext::new_with_core(core);
                        let id = worker % slots;
                        FIRST_TOUCH.take();
                        gate.wait();
                        assert!(rt.resolve_fn_by_id(&w, id).is_some());
                        let cold = FIRST_TOUCH.take();
                        assert!(rt.resolve_fn_by_id(&w, id).is_some());
                        assert!(FIRST_TOUCH.take().is_none(), "warm hit took the compiler lock");
                        cold
                    }));
                }
                workers.into_iter().filter_map(|h| h.join().expect("worker")).collect::<Vec<_>>()
            });
            let compiled = samples.iter().filter(|s| s.compile.is_some()).count();
            assert_eq!(compiled, slots);
            assert_eq!(compiled_count(&vm), slots as u64);
            // Scheduling determines who queues or hits the fast path. Report
            // individual samples without asserting a minimum wall-clock delay.
            for sample in &samples {
                eprintln!("workers={width} shared={shared} prepare_ns={} wait_ns={} compile_ns={:?}",
                    sample.prepare.as_nanos(), sample.wait.as_nanos(), sample.compile.map(|d| d.as_nanos()));
            }
            eprintln!("compiled={compiled} recheck_hits={} fast_hits={}",
                samples.len() - compiled, width - samples.len());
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
    let rt = install_tuned(&vm, &module, |rt| {
        rt.jit_threshold = 1;
        rt.interp_tierup = 0;
        rt.busy_deferrals = Some(Default::default());
    });
    assert!(rt.resolve_fn_by_id(&vm, 0).is_some());
    let invoke = || {
        let outcome = crate::components::jit_rt::invoke_host(
            &vm, &module, &module.functions[0], crate::exec::args::CallArgs::Values(&[]), &[], crate::config::runtime_config().jit_config(),
        ).expect("execute A");
        assert!(matches!(outcome, ExecOutcome::Thrown(Value::I64(13))), "{outcome:?}");
        assert_eq!(vm.exec().frame_stack_depth(), 0);
    };
    // Hold the compiler on a separate thread. Bound the wait so a regression
    // to blocking resolution fails this test instead of wedging the suite.
    std::thread::scope(|s| {
        let (ready, acquired) = std::sync::mpsc::channel();
        let (release, done) = std::sync::mpsc::channel();
        s.spawn(move || rt.with_compiler_held(|| {
            ready.send(()).unwrap();
            done.recv_timeout(std::time::Duration::from_secs(10)).expect("callee blocked");
        }));
        acquired.recv().unwrap();
        invoke(); // B interpreted
        assert_eq!(rt.slot_probe(1), (1, false));
        assert!(rt.peek_fn_by_id(1).is_none());
        assert!(rt.resolve_fn_by_id_tiered(&vm, 2).is_none());
        assert_eq!(rt.slot_probe(2), (1, true));
        release.send(()).unwrap();
    });
    assert_eq!(rt.busy_deferrals.as_ref().unwrap().load(std::sync::atomic::Ordering::Relaxed), 1);
    invoke(); // retry B
    invoke(); // reuse B
    assert!(rt.peek_fn_by_id(1).is_some());
    assert_eq!(rt.slot_probe(1), (2, false));
    assert_eq!(compiled_count(&vm), 2);
}

#[cfg(feature = "interp")]
#[test]
#[ignore = "manual paired measurement of tiered compiler contention"]
fn busy_tiered_call_profile() {
    use crate::components::jit_rt::state::FIRST_TOUCH;
    use crate::exec::outcome::ExecOutcome;
    use crate::object::Value;
    use std::time::Instant;

    fn returning(mut f: Function) -> Function {
        f.ret_type = "long".to_string();
        f.blocks[0].terminator = Terminator::Ret { reg: Some(0) };
        f
    }

    fn check_score(vm: &VmContext, module: &Module, slot: usize) {
        let outcome = crate::components::jit_rt::invoke_host(
            vm, module, &module.functions[slot], crate::exec::args::CallArgs::Values(&[]), &[], crate::config::runtime_config().jit_config(),
        ).expect("execute caller");
        assert!(matches!(outcome, ExecOutcome::Returned(Some(Value::I64(n))) if n == 42 + slot as i64),
            "slot={slot} outcome={outcome:?}");
    }

    const WORKERS: usize = 8;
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
            let rt = install_tuned(&vm, &module, |rt| {
                rt.jit_threshold = 1;
                rt.interp_tierup = 0;
                rt.busy_deferrals = defer.then(Default::default);
            });
            for id in 0..slots {
                assert!(rt.resolve_fn_by_id(&vm, id).is_some());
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
                        FIRST_TOUCH.take();
                        gate.wait();
                        let start = Instant::now();
                        check_score(&w, module, i % slots);
                        (start, Instant::now(), FIRST_TOUCH.take())
                    }));
                }
                workers.into_iter().map(|w| w.join().unwrap()).collect::<Vec<_>>()
            });
            let origin = calls.iter().map(|c| c.0).min().unwrap();
            let first = calls.iter().map(|c| c.1).min().unwrap() - origin;
            let batch = calls.iter().map(|c| c.1).max().unwrap() - origin;
            let pending = (slots..2 * slots).filter(|&id| rt.peek_fn_by_id(id).is_none()).count();
            let busy = rt.busy_deferrals.as_ref().map_or(0, |c| c.load(std::sync::atomic::Ordering::Relaxed));
            let compiled = calls.iter().filter_map(|c| c.2?.compile).count();
            assert_eq!(compiled + pending, slots);
            assert_eq!(compiled_count(&vm), (slots + compiled) as u64);
            if width == 1 || !defer {
                assert_eq!((busy, pending), (0, 0));
            }
            // Include deferred work in a separate serial sweep, then compare
            // identical fully published states over the same number of calls.
            let start = Instant::now();
            for slot in 0..slots { check_score(&vm, &module, slot); }
            let retry = start.elapsed();
            assert!((slots..2 * slots).all(|id| rt.peek_fn_by_id(id).is_some()));
            assert_eq!(compiled_count(&vm), (2 * slots) as u64);
            let start = Instant::now();
            for i in 0..1024 { check_score(&vm, &module, i % slots); }
            let warm = start.elapsed();
            assert_eq!(compiled_count(&vm), (2 * slots) as u64);
            eprintln!("workers={width} slots={slots} defer={defer} busy={busy} pending={pending} first_ns={} batch_ns={} retry_ns={} warm_ns={}",
                first.as_nanos(), batch.as_nanos(), retry.as_nanos(), warm.as_nanos());
            // FIRST_TOUCH records wall time only after acquiring the lock.
            // No sample can mean a fast hit or a busy deferral, not proof of interpretation.
            for (i, (start, end, sample)) in calls.into_iter().enumerate() {
                eprintln!("request={i} slot={} start_ns={} end_ns={} prepare_ns={:?} wait_ns={:?} compile_ns={:?}",
                    i % slots, (start - origin).as_nanos(), (end - origin).as_nanos(),
                    sample.map(|s| s.prepare.as_nanos()), sample.map(|s| s.wait.as_nanos()),
                    sample.and_then(|s| s.compile).map(|d| d.as_nanos()));
            }
        }
    }
}

#[cfg(feature = "interp")]
#[test]
fn engine_preserves_borrowed_arguments_across_native_entry_and_fallback() {
    use crate::exec::{args::CallArgs, engine::invoke_mode_args, outcome::ExecOutcome};
    use crate::object::Value;
    let mut echo = empty_fn("Echo");
    echo.param_count = 2;
    echo.max_reg = 2;
    echo.ret_type = "long".into();
    echo.blocks[0].terminator = Terminator::Ret { reg: Some(1) };
    let mut fallback = interp_only_fn("Fallback");
    fallback.param_count = 2;
    fallback.max_reg = 2;
    fallback.ret_type = "long".into();
    fallback.blocks[0].instructions = vec![Instruction::LoadLocalAddr { dst: 2, slot: 0 }];
    fallback.blocks[0].terminator = Terminator::Ret { reg: Some(1) };
    let m = module_of("M", vec![echo, fallback]);
    let vm = VmContext::new();
    let rt = install(&vm, &m, crate::config::runtime_config().jit_config()).unwrap();
    let regs = [Value::I64(42), Value::I64(7)];
    for func in &m.functions {
        let run = |args| invoke_mode_args(&vm, ExecMode::Jit, &m, func, args, &[]);
        assert!(run(CallArgs::Registers { regs: &regs, indices: &[0, 3] }).is_err());
        for args in [
            CallArgs::Values(&[regs[1], regs[0]]),
            CallArgs::Registers { regs: &regs, indices: &[1, 0] },
            CallArgs::Receiver { receiver: regs[1], regs: &regs, indices: &[0] },
        ] {
            assert!(matches!(run(args).unwrap(), ExecOutcome::Returned(Some(Value::I64(42)))));
            for mode in [ExecMode::Interp, ExecMode::Jit] {
                let outcome = invoke_mode_args(&vm, mode, &m, func, args, &["Int64".into()]).unwrap();
                assert!(matches!(outcome, ExecOutcome::Returned(Some(Value::I64(42)))));
            }
        }
        assert_eq!(vm.exec().frame_stack_depth(), 0);
    }
    assert!(rt.peek_fn_by_id(0).is_some());
    assert!(rt.peek_fn_by_id(1).is_none());
}
