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
