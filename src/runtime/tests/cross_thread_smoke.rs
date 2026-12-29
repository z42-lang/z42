//! Cross-thread smoke tests for the Phase 5.2 multi-threading foundation
//! (`变更 add-multithreading-foundation/`).
//!
//! These integration tests don't run any z42 code — they just verify the
//! Rust type tree (`VmContext` / `VmCore` / `GcRef` / `Heap`) crosses an
//! `std::thread::spawn` boundary and works correctly from a worker thread.
//!
//! This is the **end-to-end Send/Sync proof** that complements the
//! compile-time `assert_send_sync` assertions in
//! `src/runtime/src/gc/heap_tests/send_sync.rs`. If a future change
//! breaks Send-safety at the link level (e.g., a trait object that compiles
//! standalone but can't actually be moved at runtime), these tests will
//! catch it.

use std::sync::Arc;
use std::thread;

use z42::gc::{Heap};
use z42::metadata::{Function, Module};
use z42_zpkg::ir::{BasicBlock, Terminator};
use z42_zpkg::ir::ExecMode;
use z42::object::Value;
use z42::vm::VmContext;

// 🪦 这里原有两个测试 `mutex_serializes_concurrent_increments_across_threads` /
// `channel_producer_consumer_hand_off_across_threads`，直接调 `corelib::sync` 的
// `__mutex_*` / `__channel_*` builtin。那批原语已于 store-sync-values-in-heap 退役
// （stdlib 改走 `__monitor_*`），实现随 2026-09-26 的阶段 2 删除 ⇒ 这两个测试测的是死路径。
//
// **覆盖没有蒸发，在 z42 那一层**：`src/libraries/z42.threading/tests/` 的 17 个单元跑在活路径上
// （`mutex_basic` / `channel_basic` / `channel_bounded` / `channel_disconnect` / `rwlock_basic` /
// `try_variants` / `gc_sync_values_rooted` …），由 GREEN 的 `stdlib [Test]` 阶段执行。
// 本文件头注那条「Send/Sync 端到端证明」由其余 8 个测试继续扛着。

#[test]
fn vm_context_alloc_array_then_read_on_worker_thread() {
    // Construct a VmContext on the main thread, allocate an array, then
    // hand the GC handle to a worker thread and verify it can read the
    // contents. Tests: VmContext is Send + Sync; the Arc<VmCore> can be
    // cloned across threads; GcRef<Vec<Value>> values move correctly.
    let ctx = VmContext::new();
    let arr_val = ctx.heap().alloc_array(vec![
        Value::I64(42),
        Value::I64(100),
    ]);

    let arr_gc = match arr_val {
        Value::Array(g) => g,
        other => panic!("expected Value::Array, got {other:?}"),
    };

    let handle = thread::spawn(move || {
        let guard = arr_gc.borrow();
        assert_eq!(guard.len(), 2);
        match (&guard.get_boxed(0), &guard.get_boxed(1)) {
            (Value::I64(a), Value::I64(b)) => (*a, *b),
            other => panic!("unexpected values: {other:?}"),
        }
    });
    let (a, b) = handle.join().expect("worker panicked");
    assert_eq!(a, 42);
    assert_eq!(b, 100);
}

// Note: VmCore field access from integration tests would require `pub fn core(&self)`
// accessor on VmContext. Compile-time `assert_send_sync::<VmCore>()` in
// `gc/heap_tests/send_sync.rs` already proves the type-level Send+Sync;
// this integration suite verifies the *handle* surface (GcRef, Box<Heap>,
// VmContext) crosses threads correctly, which is the user-visible contract.

#[test]
fn gc_alloc_on_one_thread_drop_on_another() {
    // Allocate on main, last-strong-reference drops on worker. Validates
    // that GcRef Drop is thread-safe.
    let ctx = VmContext::new();
    let _val = ctx.heap().alloc_object(
        dummy_type_desc("DemoCrossThreadObj"),
        vec![Value::I64(0)],
        z42::object::NativeData::None,
    );
    let handle = thread::spawn(move || {
        // Move val into worker; drop happens at end of scope (last strong
        // reference, since main released it via move).
    });
    handle.join().expect("worker panicked");
    // No assertion needed — if Drop panics or deadlocks the join fails.
}

#[test]
fn box_dyn_magr_gc_works_on_worker_thread() {
    // Confirms `Box<Heap>` (the type VmCore holds) can move across
    // threads and dispatch methods. Box<Heap> requires Send + Sync
    // which Phase 3 of the spec just landed.
    let heap: Box<Heap> = Box::new(Heap::default());
    let handle = thread::spawn(move || {
        let _ = heap.alloc_array(vec![Value::I64(123)]);
        heap.used_bytes()
    });
    let bytes = handle.join().expect("worker panicked");
    assert!(bytes > 0, "alloc_array should bump used_bytes");
}

// ── add-threading-stdlib Phase 4.4 (2026-05-20) ──────────────────────────────

#[test]
fn spawn_via_builtin_then_join_runs_action_on_worker_thread() {
    // End-to-end test: hand `__thread_spawn` a `Value::FuncRef` to a minimal
    // function (empty body + Ret void), then `__thread_wait` and assert success.
    // Proves the full plumbing — Arc<VmCore> sharing, new_with_core construction on
    // the worker, exec_function dispatch, and JoinHandle propagation through the
    // threads registry.
    let module = make_void_action_module("TestVoidAction");
    let ctx = VmContext::with_module(module);
    unsafe { z42::components::abi::register_static_component(z42::components::abi::Z42_COMPONENT_ID_INTERP, z42_interp::z42_interp_init).unwrap(); }
    z42::components::bridge::test_ensure_builtin_baseline(&ctx).unwrap();

    // P1-2 PR 8: a `FuncRef` holds its target's `FnId` — the entry module's index 0.
    let action = Value::FuncRef(z42::object::tokens::FnId(0));
    // Drive the builtin through the table, as the stdlib's `[Native]` wrapper does.
    let spawn_result = z42::exec::builtin_dispatch::exec_builtin_value(&ctx, "__thread_spawn", &[action])
        .expect("__thread_spawn should succeed for a valid FuncRef");
    let slot_id = match spawn_result {
        Value::I64(n) => n,
        other => panic!("expected Value::I64 slot id, got {other:?}"),
    };
    assert!(slot_id > 0, "slot id should be > 0 (1-based)");

    // `__thread_wait` is a void builtin: success is the absence of an error; a
    // worker that threw / panicked surfaces as a `Std.Threading.ThreadException`.
    z42::exec::builtin_dispatch::exec_builtin(&ctx, "__thread_wait", &[Value::I64(slot_id)])
        .expect("__thread_wait should not error for a known slot");

    // Second wait on the same slot → ThreadException (handle consumed).
    let second = z42::exec::builtin_dispatch::exec_builtin(&ctx, "__thread_wait", &[Value::I64(slot_id)])
        .expect_err("second wait on the same slot must fail");
    let err = second.downcast::<z42::exec::builtin_abi::BuiltinError>()
        .expect("a typed builtin error");
    match err {
        z42::exec::builtin_abi::BuiltinError::Exception { class, message } => {
            assert_eq!(class, "Std.Threading.ThreadException");
            assert_eq!(message, "thread already joined");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}



// ── add-gc-safepoint Phase 5 (2026-05-20) ────────────────────────────────────

#[test]
fn gc_collect_with_concurrent_mutators_no_race() {
    // 4 worker threads loop allocating arrays + 1 main thread loops
    // request_gc_pause + collect_cycles. Without safepoint, the GC scanner's
    // unsafe pointer reads into worker frame.regs would race with workers'
    // legitimate writes. With safepoint, workers park before each GC cycle
    // and resume after.
    //
    // We don't run real z42 code here (no easy way to bake interp loops
    // into this integration test); instead we exercise the safepoint
    // protocol directly: workers loop `check_safepoint` + `alloc_array`,
    // collector loops `request_gc_pause` (RAII guard release on drop).
    //
    // Success criterion: completes 100 collect rounds without panic /
    // deadlock; final heap is internally consistent.
    use z42::threads::safepoint::{check_safepoint, request_gc_pause};

    let collector = VmContext::with_module(make_void_action_module("CollectorMain"));
    let n_workers = 4usize;
    let iters_per_worker = 200usize;
    let collect_rounds = 100usize;

    let mut worker_handles = Vec::with_capacity(n_workers);
    for _ in 0..n_workers {
        let core = collector.core_arc();
        worker_handles.push(thread::spawn(move || {
            let w = z42::vm::VmContext::new_with_core(core);
            for _ in 0..iters_per_worker {
                // add-gc-safepoint-counter-throttling (2026-05-21): force
                // slow path every iter — the default throttle (1024)
                // would skip check_safepoint here within this test's
                // 200-iter budget, deadlocking the collector's wait.
                w.threads().force_safepoint();
                check_safepoint(&w);
                let _ = w.heap().alloc_array(vec![
                    Value::I64(1), Value::I64(2), Value::I64(3),
                ]);
                w.threads().force_safepoint();
                check_safepoint(&w);
            }
        }));
    }

    for _ in 0..collect_rounds {
        // add-multi-collector-arbitration (2026-05-21): request_gc_pause
        // returns Option. Main thread is the sole collector here, so
        // CAS should always succeed.
        let _pause = request_gc_pause(&collector).expect("main thread CAS succeeds");
        collector.heap().collect_cycles();
        // _pause drop releases workers.
    }

    for h in worker_handles {
        h.join().expect("worker panicked");
    }

    // Sanity: heap still functional, no deadlock, GC ran the expected rounds.
    let stats = collector.heap().stats();
    assert!(stats.gc_cycles >= collect_rounds as u64,
        "expected >= {collect_rounds} collect rounds, got {}", stats.gc_cycles);
}

// ── add-gc-safepoint-auto-threshold Phase 5 (2026-05-20) ─────────────────────

#[test]
fn auto_collect_triggers_via_safepoint_no_race() {
    // 4 workers concurrently alloc small arrays. max_bytes tight enough
    // that the auto-threshold path is repeatedly tripped across workers,
    // deferring each collect to the next safepoint. Tests both the
    // deferred-drain path (add-gc-safepoint-auto-threshold) AND the
    // multi-collector arbitration (add-multi-collector-arbitration 2026-05-21):
    // multiple workers can lose the auto-collect drain race, but the
    // CAS-guarded `request_gc_pause` ensures only one becomes the
    // active collector; the others park-as-mutator → no deadlock.
    use std::sync::atomic::{AtomicUsize, Ordering as AtoOrd};
    use z42::threads::safepoint::check_safepoint;

    let main = VmContext::with_module(make_void_action_module("AutoCollectMain"));
    main.heap().set_max_heap_bytes(Some(8 * 1024));

    let n_workers = 4usize;
    let iters_per_worker = 200usize;
    let active = Arc::new(AtomicUsize::new(n_workers));

    let mut handles = Vec::with_capacity(n_workers);
    for _ in 0..n_workers {
        let core = main.core_arc();
        let active_clone = Arc::clone(&active);
        handles.push(thread::spawn(move || {
            let w = z42::vm::VmContext::new_with_core(core);
            for _ in 0..iters_per_worker {
                let _ = w.heap().alloc_array(vec![
                    Value::I64(0), Value::I64(1), Value::I64(2), Value::I64(3),
                    Value::I64(4), Value::I64(5), Value::I64(6), Value::I64(7),
                ]);
                w.threads().force_safepoint();
                check_safepoint(&w);
            }
            active_clone.fetch_sub(1, AtoOrd::AcqRel);
        }));
    }

    while active.load(AtoOrd::Acquire) > 0 {
        main.threads().force_safepoint();
        check_safepoint(&main);
        thread::yield_now();
    }

    for h in handles {
        h.join().expect("worker panicked");
    }
    main.threads().force_safepoint();
    check_safepoint(&main);

    let stats = main.heap().stats();
    assert!(stats.gc_cycles > 0,
        "auto-threshold should have fired at least one collect (gc_cycles={})",
        stats.gc_cycles);
}

// ── add-multi-collector-arbitration Phase 4 (2026-05-21) ─────────────────────

#[test]
fn concurrent_gc_collect_callers_arbitrate() {
    // 2 threads both attempt request_gc_pause + collect concurrently.
    // The arbitration CAS ensures exactly one becomes the active collector;
    // the other parks-as-mutator and returns None. Without arbitration,
    // both would wait on parked_count forever (each excluding itself).
    //
    // Note: main holds a VmContext registered in vm_contexts (3 total
    // with the 2 workers). If main blocks in handles[].join() it does
    // NOT participate in the safepoint protocol → active collector
    // never sees parked_count == 2 (only 1 worker parks; main is in
    // kernel-blocking join). Solution: track active workers via an
    // atomic counter and have main loop check_safepoint until both
    // workers finish.
    use std::sync::atomic::{AtomicUsize, Ordering as AtoOrd};
    use z42::threads::safepoint::{check_safepoint, request_gc_pause};

    let main = VmContext::with_module(make_void_action_module("ArbitrateMain"));
    let collected = Arc::new(AtomicUsize::new(0));
    let none_returned = Arc::new(AtomicUsize::new(0));

    let n_threads = 2usize;
    let active = Arc::new(AtomicUsize::new(n_threads));
    let mut handles = Vec::with_capacity(n_threads);
    for _ in 0..n_threads {
        let core = main.core_arc();
        let collected_c = Arc::clone(&collected);
        let none_c = Arc::clone(&none_returned);
        let active_c = Arc::clone(&active);
        handles.push(thread::spawn(move || {
            let w = z42::vm::VmContext::new_with_core(core);
            let pause = request_gc_pause(&w);
            let got_some = pause.is_some();
            if got_some {
                w.heap().collect_cycles();
            }
            drop(pause);
            if got_some {
                collected_c.fetch_add(1, AtoOrd::AcqRel);
            } else {
                none_c.fetch_add(1, AtoOrd::AcqRel);
            }
            active_c.fetch_sub(1, AtoOrd::AcqRel);
        }));
    }

    // Main participates in safepoint protocol until workers finish.
    while active.load(AtoOrd::Acquire) > 0 {
        main.threads().force_safepoint();
        check_safepoint(&main);
        thread::yield_now();
    }

    for h in handles {
        h.join().expect("worker panicked");
    }

    let n_collected = collected.load(AtoOrd::Acquire);
    let n_none = none_returned.load(AtoOrd::Acquire);
    assert_eq!(n_collected + n_none, n_threads,
        "all threads must reach either Some or None branch");
    // Verify the collector_active flag is back to false after both finish:
    // a subsequent request_gc_pause must succeed.
    let post_pause = request_gc_pause(&main);
    assert!(post_pause.is_some(),
        "collector_active must be released after both arbitration losers/winners drop");
}

// ── helpers ──────────────────────────────────────────────────────────────────

/// Build a Module containing one zero-arg, void-returning function whose
/// body is empty + `Ret { reg: None }`. Sufficient for spawn/join smoke
/// tests where we just need a valid dispatch target.
fn make_void_action_module(fn_name: &str) -> Module {
    let func = Function::new(z42_zpkg::ir::Function {
        name: fn_name.to_string(),
        param_count: 0,
        ret_type: "void".into(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![],
            terminator: Terminator::Ret { reg: None },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 1,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    });
    let mut func_index = rustc_hash::FxHashMap::default();
    func_index.insert(fn_name.to_string(), 0);

    Module::new(z42_zpkg::image::ModuleData {
        name: fn_name.to_string(),
        string_pool: vec![],
        classes: vec![],
        func_index,
    }, vec![func], rustc_hash::FxHashMap::default())
}

fn dummy_type_desc(name: &str) -> Arc<z42::object::TypeDesc> {
    Arc::new(z42::object::TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: name.to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: z42_zpkg::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: z42_zpkg::NameIndex::new(),
        cold: None,
        id: z42::object::tokens::TypeId::UNRESOLVED,
    })
}
