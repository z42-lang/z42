use super::typed;
use crate::object::Value;
use crate::vm::VmContext;

const ORD_RELAXED: i64 = 0;
const ORD_ACQUIRE: i64 = 1;
const ORD_RELEASE: i64 = 2;
const ORD_ACQ_REL: i64 = 3;
const ORD_SEQ_CST: i64 = 4;

#[test]
fn atomic_ops_round_trip_and_reject_invalid_handles() {
    let ctx = VmContext::new();
    let h = typed::atomic_new(&ctx, 10);
    assert_eq!(typed::atomic_load(&h).unwrap(), 10);
    assert_eq!(typed::atomic_fetch_add(&h, 5).unwrap(), 10);
    assert_eq!(typed::atomic_load(&h).unwrap(), 15);
    assert_eq!(typed::atomic_compare_exchange(&h, 99, 20).unwrap(), 15);
    assert_eq!(typed::atomic_compare_exchange(&h, 15, 20).unwrap(), 15);
    assert_eq!(typed::atomic_load(&h).unwrap(), 20);
    assert_eq!(typed::atomic_exchange(&h, 42).unwrap(), 20);
    typed::atomic_store(&h, -7).unwrap();
    assert_eq!(typed::atomic_load(&h).unwrap(), -7);
    assert!(typed::atomic_load(&Value::Null).is_err());
    assert!(typed::atomic_load(&Value::I64(1)).is_err());
}

#[test]
fn atomic32_wraps_at_32_bits_and_supports_bitwise_and_orderings() {
    let ctx = VmContext::new();
    let h32 = typed::atomic32_new(&ctx, i64::from(i32::MAX));
    assert_eq!(
        typed::atomic32_fetch_add(&h32, 1, ORD_SEQ_CST).unwrap(),
        i64::from(i32::MAX)
    );
    assert_eq!(
        typed::atomic32_load(&h32, ORD_ACQUIRE).unwrap(),
        i64::from(i32::MIN)
    );
    // Regression: after wrapping i32::MAX + 1 -> i32::MIN, CAS against i32::MIN must succeed!
    assert_eq!(
        typed::atomic32_compare_exchange(&h32, i64::from(i32::MIN), 0b1010, ORD_ACQ_REL).unwrap(),
        i64::from(i32::MIN)
    );
    assert_eq!(
        typed::atomic32_fetch_or(&h32, 0b0101, ORD_RELAXED).unwrap(),
        0b1010
    );
    assert_eq!(
        typed::atomic32_fetch_and(&h32, 0b1100, ORD_SEQ_CST).unwrap(),
        0b1111
    );
    assert_eq!(
        typed::atomic32_fetch_xor(&h32, 0b1010, ORD_SEQ_CST).unwrap(),
        0b1100
    );
    assert_eq!(typed::atomic32_load(&h32, ORD_RELAXED).unwrap(), 0b0110);

    // Invalid load/store orderings return typed BuiltinError instead of panicking.
    assert!(typed::atomic32_load(&h32, ORD_RELEASE).is_err());
    assert!(typed::atomic32_load(&h32, ORD_ACQ_REL).is_err());
    assert!(typed::atomic32_store(&h32, 1, ORD_ACQUIRE).is_err());
    assert!(typed::atomic32_store(&h32, 1, ORD_ACQ_REL).is_err());
    assert!(typed::atomic32_load(&h32, 99).is_err());
    // Cross-width handle mismatch is rejected.
    assert!(typed::atomic_load(&h32).is_err());
}

#[test]
fn atomic_ref_traces_across_gc_and_preserves_reference_cas() {
    let ctx = VmContext::new();
    let s1 = Value::Str(ctx.heap().alloc_str("alpha"));
    let h = {
        let _pin = ctx.heap().pin_all([s1]);
        typed::atomic_ref_new(&ctx, &s1).unwrap()
    };
    let handle_root = ctx.heap().pin_persistent_root(h);

    // Force multiple GC cycles while only `AtomicRefHandle` retains `"alpha"`.
    ctx.heap().force_collect();
    ctx.heap().collect_full();

    let h_cur = ctx.heap().read_root(handle_root).unwrap();
    let loaded = typed::atomic_ref_load(&h_cur, ORD_ACQUIRE).unwrap();
    match &loaded {
        Value::Str(s) => assert_eq!(s.as_str(), "alpha"),
        other => panic!("expected Value::Str(\"alpha\"), got {other:?}"),
    }

    // Old-gen `AtomicRefHandle` receiving a fresh young-gen reference must fire write barrier
    // so a subsequent minor/major collection keeps `"beta"` alive.
    let s2 = Value::Str(ctx.heap().alloc_str("beta"));
    let s3 = Value::Str(ctx.heap().alloc_str("gamma"));
    {
        let _pin = ctx.heap().pin_all([loaded, s2, s3]);
        let h_cur = ctx.heap().read_root(handle_root).unwrap();
        // Failing CAS leaves `"alpha"` intact.
        let obs_fail =
            typed::atomic_ref_compare_exchange(&ctx, &h_cur, &s3, &s2, ORD_SEQ_CST).unwrap();
        assert!(crate::corelib::core::object::obj_ref_eq(&obs_fail, &loaded));

        // Succeeding CAS installs `"beta"`.
        let obs_ok =
            typed::atomic_ref_compare_exchange(&ctx, &h_cur, &loaded, &s2, ORD_ACQ_REL).unwrap();
        assert!(crate::corelib::core::object::obj_ref_eq(&obs_ok, &loaded));
    }

    ctx.heap().force_collect();
    ctx.heap().collect_full();
    let h_cur = ctx.heap().read_root(handle_root).unwrap();
    let after_gc = typed::atomic_ref_load(&h_cur, ORD_SEQ_CST).unwrap();
    match after_gc {
        Value::Str(s) => assert_eq!(s.as_str(), "beta"),
        other => panic!("expected Value::Str(\"beta\"), got {other:?}"),
    }

    // Non-reference primitives are rejected cleanly.
    assert!(typed::atomic_ref_store(&ctx, &h_cur, &Value::I64(7), ORD_RELEASE).is_err());
    ctx.heap().unpin_root(handle_root);
}
