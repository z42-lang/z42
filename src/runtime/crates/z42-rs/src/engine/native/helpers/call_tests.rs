use super::jit_null_locals;
use z42_abi::types::AbiValue;

fn assert_null_range_exact(fill: unsafe extern "C" fn(*mut AbiValue, usize, usize)) {
    let sentinel = AbiValue {
        tag: z42_abi::types::value_tag::OBJECT,
        _pad: [0xAA; 7],
        payload: 0xDEAD_BEEF_CAFE_BABEu64,
    };
    let expected_null_bytes: [u8; 16] = unsafe { core::mem::transmute(AbiValue::NULL) };
    let expected_sentinel_bytes: [u8; 16] = unsafe { core::mem::transmute(sentinel) };

    for start in 0..=4usize {
        for count in 0..=40usize {
            let end = start + count;
            let total = end + 4;
            let mut buf = vec![sentinel; total];
            unsafe { fill(buf.as_mut_ptr(), start, end) };
            for (idx, slot) in buf.iter().enumerate() {
                let bytes: [u8; 16] = unsafe { core::mem::transmute(*slot) };
                if (start..end).contains(&idx) {
                    assert_eq!(
                        bytes, expected_null_bytes,
                        "slot {idx} in [{start}..{end}) must equal AbiValue::NULL"
                    );
                } else {
                    assert_eq!(
                        bytes, expected_sentinel_bytes,
                        "guard slot {idx} outside [{start}..{end}) must remain untouched"
                    );
                }
            }
        }
    }
}

#[test]
fn jit_null_locals_writes_exact_null_range_and_preserves_neighbors() {
    assert_null_range_exact(jit_null_locals);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn jit_null_locals_avx2_writes_exact_null_range_and_preserves_neighbors() {
    if std::is_x86_feature_detected!("avx2") {
        assert_null_range_exact(super::jit_null_locals_avx2);
    }
}
