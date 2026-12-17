use super::*;

#[test]
fn inline_frame_grows_and_spills_to_heap_seamlessly() {
    let mut frame = InterpFrame::from_values(
        &[AbiValue::from_i64(11), AbiValue::from_i64(22)],
        4,
        AbiOpaqueSpan::EMPTY,
    );
    frame.sync_native_regs();
    assert!(frame.uses_inline());
    assert_eq!(frame.regs().len(), 4);
    assert_eq!(frame.native.regs.len, 4);
    assert_eq!(frame.get(0).ok().map(|v| v.payload), Some(11));
    assert_eq!(frame.get(1).ok().map(|v| v.payload), Some(22));

    // Grow within INLINE_REG_CAP stays inline.
    frame.set(10, AbiValue::from_i64(99));
    assert!(frame.uses_inline());
    assert_eq!(frame.regs().len(), 11);
    assert_eq!(frame.native.regs.len, 11);
    assert_eq!(frame.get(10).ok().map(|v| v.payload), Some(99));

    // Growing past INLINE_REG_CAP spills seamlessly to heap and preserves values.
    frame.set(40, AbiValue::from_i64(777));
    assert!(!frame.uses_inline());
    assert_eq!(frame.regs().len(), 41);
    assert_eq!(frame.native.regs.len, 41);
    assert_eq!(frame.get(0).ok().map(|v| v.payload), Some(11));
    assert_eq!(frame.get(10).ok().map(|v| v.payload), Some(99));
    assert_eq!(frame.get(40).ok().map(|v| v.payload), Some(777));
}

#[test]
fn inline_frame_from_receiver_regs_exposes_ref_arg_after_sync() {
    let caller_regs = [
        AbiValue::from_i64(7),
        AbiValue {
            tag: z42_abi::types::value_tag::REF,
            _pad: [0; 7],
            payload: 0x1234,
        },
    ];
    let indices = [0, 1];
    let args = AbiCallArgs::receiver(
        AbiValue::from_i64(99),
        caller_regs.as_ptr(),
        caller_regs.len(),
        indices.as_ptr(),
        indices.len(),
    );
    // SAFETY: both argument slices stay live throughout the synchronous call.
    unsafe {
        InterpFrame::with_call_args(&args, 4, AbiOpaqueSpan::EMPTY, |frame| {
            frame.sync_native_regs();
            assert!(frame.uses_inline());
            assert_eq!(frame.regs().len(), 4);
            assert_eq!(frame.regs()[0].payload, 99);
            assert_eq!(frame.regs()[1].payload, 7);
            assert_eq!(frame.regs()[2].tag, z42_abi::types::value_tag::REF);
            assert_eq!(frame.regs()[2].payload, 0x1234);
            assert_eq!(frame.regs()[3].tag, AbiValue::NULL.tag);
        })
    }
    .expect("inline frame");
}

#[test]
fn register_calls_preserve_order_and_clear_unused_slots_across_capacity() {
    let caller = [AbiValue::from_i64(7), AbiValue::from_i64(9)];
    for size in [0, INLINE_REG_CAP, INLINE_REG_CAP + 1] {
        for receiver in [None, Some(AbiValue::from_i64(42))] {
            let first = usize::from(receiver.is_some());
            let result = InterpFrame::with_regs(
                receiver,
                &caller,
                &[1, 0, 1],
                size as u32,
                AbiOpaqueSpan::EMPTY,
                |frame| {
                    frame.sync_native_regs();
                    assert_eq!(frame.uses_inline(), size <= INLINE_REG_CAP);
                    let regs = frame.regs();
                    assert_eq!(regs.len(), size.max(first + 3));
                    if first != 0 {
                        assert_eq!(regs[0].payload, 42);
                    }
                    assert_eq!(regs[first].payload, 9);
                    assert_eq!(regs[first + 1].payload, 7);
                    assert!(regs[first + 3..]
                        .iter()
                        .all(|v| v.tag == AbiValue::NULL.tag));
                    regs[first + 2].payload
                },
            );
            assert_eq!(result, Ok(9));
        }
    }
}

#[test]
fn invalid_argument_skips_execution_and_recycles_large_frame() {
    let caller = [AbiValue::from_i64(7)];
    for size in [2, INLINE_REG_CAP + 1] {
        let error = InterpFrame::with_regs(
            None,
            &caller,
            &[0, 5],
            size as u32,
            AbiOpaqueSpan::EMPTY,
            |_| panic!("partially initialized frame was exposed"),
        );
        assert_eq!(error.unwrap_err(), "undefined register %5");
    }
    INTERP_REG_POOL.with(|pool| {
        let pool = pool.borrow();
        let recycled = pool.last().expect("failed frame recycled");
        assert!(recycled.is_empty());
        assert!(recycled.capacity() > INLINE_REG_CAP);
    });
}
