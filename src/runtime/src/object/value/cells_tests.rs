use super::Cells;
use std::cell::UnsafeCell;

#[repr(align(8))]
struct AlignedBuf([UnsafeCell<u8>; 32]);

impl AlignedBuf {
    fn zeroed() -> Self {
        Self(std::array::from_fn(|_| UnsafeCell::new(0)))
    }
    fn cells(&self) -> Cells<'_> {
        // SAFETY: 8-byte aligned `UnsafeCell<u8>` slice valid for `'self`.
        unsafe { Cells::from_raw(self.0[0].get(), self.0.len()) }
    }
}

#[test]
fn unaligned_primitive_load_and_store_roundtrip_across_word_boundaries() {
    let buf = AlignedBuf::zeroed();
    let c = buf.cells();

    assert!(c.store_bits(0, 1, 0x7F));
    assert!(c.store_bits(1, 2, 0xABCD));
    assert!(c.store_bits(3, 4, 0x1234_5678));
    // Crosses the 8-byte word boundary at offset 8 (7..15).
    assert!(c.store_bits(7, 8, 0x0102_0304_0506_0708));
    assert!(c.store_bits(15, 2, 0xCAFE));

    assert_eq!(c.load_bits(0, 1), Some(0x7F));
    assert_eq!(c.load_bits(1, 2), Some(0xABCD));
    assert_eq!(c.load_bits(3, 4), Some(0x1234_5678));
    assert_eq!(c.load_bits(7, 8), Some(0x0102_0304_0506_0708));
    assert_eq!(c.load_bits(15, 2), Some(0xCAFE));

    // Out-of-bounds unaligned accesses fail cleanly without touching memory.
    assert!(!c.store_bits(27, 8, 0xDEAD_BEEF));
    assert_eq!(c.load_bits(27, 8), None);
}
