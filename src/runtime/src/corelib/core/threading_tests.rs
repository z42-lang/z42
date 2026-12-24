//! Unit tests for `corelib/core/threading.rs` — validates the surface of
//! `__thread_spawn` / `__thread_wait` without spawning real OS threads on
//! complex modules. End-to-end spawn+join is covered by
//! `runtime/tests/cross_thread_smoke.rs::spawn_via_builtin_then_join` (which
//! constructs a minimal real Function) and by the z42 stdlib tests in
//! `src/libraries/z42.threading/tests/`.
//!
//! Cargo unit-test scope here:
//! - Argument validation (wrong type / missing) → `Err`
//! - Spawn without `VmContext::with_module` → `Err`

use super::*;
use crate::object::Value;

/// Build a VmContext with no Module installed — `__thread_spawn` should
/// bail before touching the thread API.
fn no_module_ctx() -> std::pin::Pin<Box<VmContext>> {
    VmContext::new()
}

fn spawn(c: &VmContext, args: &[Value]) -> crate::exec::builtin_abi::BuiltinError {
    // Drive through the table so the tests also cover the typed registration.
    let e = crate::exec::builtin_dispatch::exec_builtin(c, "__thread_spawn", args).unwrap_err();
    e.downcast::<crate::exec::builtin_abi::BuiltinError>().expect("a typed builtin error")
}

#[test]
fn thread_spawn_missing_arg_errors() {
    let ctx = no_module_ctx();
    let err = spawn(&ctx, &[]);
    // The arity check lives in the macro-generated wrapper.
    assert!(matches!(err, crate::exec::builtin_abi::BuiltinError::Internal(ref m) if m.contains("argument")),
        "unexpected error: {err:?}");
}

#[test]
fn thread_spawn_non_callable_arg_errors() {
    let ctx = no_module_ctx();
    let err = spawn(&ctx, &[Value::I64(7)]);
    assert!(matches!(err, crate::exec::builtin_abi::BuiltinError::Argument(ref m) if m.contains("expected callable")),
        "unexpected error: {err:?}");
}

#[test]
fn thread_spawn_without_module_errors() {
    // `VmContext::new()` constructs VmCore with `module = None`; spawn must
    // refuse rather than panic later from the worker.
    let ctx = no_module_ctx();
    let action = Value::FuncRef(crate::object::tokens::FnId(0));
    let err = spawn(&ctx, &[action]);
    assert!(matches!(err, crate::exec::builtin_abi::BuiltinError::Internal(ref m) if m.contains("no shared Module")),
        "unexpected error: {err:?}");
}

fn typed_err(e: anyhow::Error) -> crate::exec::builtin_abi::BuiltinError {
    e.downcast::<crate::exec::builtin_abi::BuiltinError>().expect("a typed builtin error")
}

// `__thread_wait` (the throwing join the stdlib calls): an unknown / already-joined slot
// throws `Std.Threading.ThreadException` instead of returning a discriminator.
#[test]
fn thread_wait_unknown_slot_throws_thread_exception() {
    let ctx = no_module_ctx();
    let e = typed_err(crate::exec::builtin_dispatch::exec_builtin(&ctx, "__thread_wait", &[Value::I64(999_999)]).unwrap_err());
    match e {
        crate::exec::builtin_abi::BuiltinError::Exception { class, message } => {
            assert_eq!(class, "Std.Threading.ThreadException");
            assert_eq!(message, "thread already joined");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_worker_env() {
    let ctx = VmContext::new();
    let heap = ctx.heap();
    for width in [0, 8, 256, 4096] {
        let value = heap.alloc_array(vec![Value::I64(42); width]);
        let mut roots = heap.pinned_roots();
        roots.pin(value);
        let Value::Array(env) = value else { panic!() };
        let count = 65536 / width.max(8);
        let before = heap.stats().allocations;
        let start = std::time::Instant::now();
        for _ in 0..count {
            let root = SpawnedEnvRoot::capture(&ctx, env).unwrap();
            let arg = Some(root.read().unwrap());
            std::hint::black_box(arg.as_slice());
            drop(root);
        }
        let elapsed = start.elapsed();
        let allocations = heap.stats().allocations - before;
        println!("worker width={width} count={count} allocations={allocations} time={elapsed:?}");
        heap.collect_full();
    }
}

#[test]
fn worker_snapshot_outlives_abi_frame_and_keeps_nested_captures_live() {
    let ctx = VmContext::new();
    let heap = ctx.heap();
    let initial = heap.stats().roots_pinned;
    let frame = heap.enter_frame();
    let child = heap.alloc_array(vec![Value::I64(73)]);
    let source = heap.alloc_array(vec![child]);
    heap.pin_root(source);
    let Value::Array(array) = source else { panic!() };
    let before = heap.stats().allocations;
    let root = SpawnedEnvRoot::capture(&ctx, array).unwrap();
    assert_eq!(heap.stats().allocations - before, 1);
    heap.leave_frame(frame);
    assert_eq!(heap.stats().roots_pinned, initial + 1);
    heap.collect_full();
    let Value::Array(snapshot) = root.read().unwrap() else { panic!() };
    let Value::Array(captured) = snapshot.borrow().get_boxed(0) else { panic!() };
    assert!(matches!(captured.borrow().get_boxed(0), Value::I64(73)));
    drop(root);
    assert_eq!(heap.stats().roots_pinned, initial);
}

#[test]
fn worker_snapshot_unpins_on_unwind_before_thread_start() {
    let ctx = VmContext::new();
    let heap = ctx.heap();
    let initial = heap.stats().roots_pinned;
    let Value::Array(source) = heap.alloc_array(vec![]) else { panic!() };
    let root = SpawnedEnvRoot::capture(&ctx, source).unwrap();
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _root = root;
        panic!("simulated worker startup failure");
    }));
    assert!(failed.is_err());
    assert_eq!(heap.stats().roots_pinned, initial);
}

#[test]
fn cyclic_join_is_rejected_and_released_edges_can_be_reused() {
    let graph = Arc::new(JoinGraph::default());
    let a = std::thread::current().id();
    let b = std::thread::spawn(|| std::thread::current().id()).join().unwrap();
    let c = std::thread::spawn(|| std::thread::current().id()).join().unwrap();
    let ab = graph.begin(a, b).unwrap();
    let _bc = graph.begin(b, c).unwrap();
    assert!(graph.begin(c, a).is_none());
    assert!(graph.begin(c, b).is_none());
    drop(ab);
    assert!(graph.begin(c, a).is_some());
}

#[test]
fn tracked_thread_handle_releases_unjoined_slot_on_gc() {
    let ctx = VmContext::new();
    let st = state(&ctx).unwrap();
    let done = std::sync::Arc::new((parking_lot::Mutex::new(false), parking_lot::Condvar::new()));
    let slot = st.slots.insert_new(ThreadSlot {
        handle: std::thread::spawn(|| Ok(())),
        done,
    });
    assert_eq!(st.slots.count(), 1);
    {
        let handle = ctx.heap().alloc_array(vec![Value::I64(slot as i64)]);
        typed::thread_track(&ctx, &handle, slot as i64);
    }
    ctx.heap().collect_full();
    assert_eq!(st.slots.count(), 0);
}

#[test]
fn processor_count_and_current_thread_id_are_valid() {
    assert!(typed::thread_processor_count() >= 1);
    let main_id = typed::thread_current_id();
    assert!(main_id >= 1);
    assert_eq!(typed::thread_current_id(), main_id);
    let worker_id = std::thread::spawn(typed::thread_current_id).join().unwrap();
    assert_ne!(worker_id, main_id);
}

#[test]
fn spin_backoff_accepts_pause_and_yield_attempts() {
    let ctx = no_module_ctx();
    for attempt in [-3_i64, 0, 1, SPIN_PAUSE_ATTEMPTS - 1, SPIN_PAUSE_ATTEMPTS, 1_000] {
        for _ in 0..256 {
            crate::exec::builtin_dispatch::exec_builtin(&ctx, "__thread_spin_backoff", &[Value::I64(attempt)])
                .expect("spin backoff accepts any attempt");
        }
    }
}
