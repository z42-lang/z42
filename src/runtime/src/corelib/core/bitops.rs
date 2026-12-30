//! Scalar bit-manipulation builtins backing `Std.Numerics.BitOperations`.
//!
//! Narrow unsigned outputs (`uint`, `ushort`) are zero-extended in `Value::I64`;
//! narrow signed outputs (`int`, `short`) are sign-extended in `Value::I64`, matching
//! the `Convert` representation invariant shared by the interpreter and Cranelift JIT.

#[z42_rs::builtins]
pub(crate) mod typed {
    #[builtin(name = "__bitops_lzcnt32", pure)]
    pub(crate) fn lzcnt32(value: i64) -> i64 {
        i64::from((value as u32).leading_zeros())
    }

    #[builtin(name = "__bitops_lzcnt64", pure)]
    pub(crate) fn lzcnt64(value: i64) -> i64 {
        i64::from((value as u64).leading_zeros())
    }

    #[builtin(name = "__bitops_tzcnt32", pure)]
    pub(crate) fn tzcnt32(value: i64) -> i64 {
        i64::from((value as u32).trailing_zeros())
    }

    #[builtin(name = "__bitops_tzcnt64", pure)]
    pub(crate) fn tzcnt64(value: i64) -> i64 {
        i64::from((value as u64).trailing_zeros())
    }

    #[builtin(name = "__bitops_popcnt32", pure)]
    pub(crate) fn popcnt32(value: i64) -> i64 {
        i64::from((value as u32).count_ones())
    }

    #[builtin(name = "__bitops_popcnt64", pure)]
    pub(crate) fn popcnt64(value: i64) -> i64 {
        i64::from((value as u64).count_ones())
    }

    #[builtin(name = "__bitops_rotl32", pure)]
    pub(crate) fn rotl32(value: i64, offset: i64) -> i64 {
        i64::from((value as u32).rotate_left((offset as u32) & 31))
    }

    #[builtin(name = "__bitops_rotl64", pure)]
    pub(crate) fn rotl64(value: i64, offset: i64) -> i64 {
        (value as u64).rotate_left((offset as u32) & 63) as i64
    }

    #[builtin(name = "__bitops_rotr32", pure)]
    pub(crate) fn rotr32(value: i64, offset: i64) -> i64 {
        i64::from((value as u32).rotate_right((offset as u32) & 31))
    }

    #[builtin(name = "__bitops_rotr64", pure)]
    pub(crate) fn rotr64(value: i64, offset: i64) -> i64 {
        (value as u64).rotate_right((offset as u32) & 63) as i64
    }

    #[builtin(name = "__bitops_bswap16s", pure)]
    pub(crate) fn bswap16s(value: i64) -> i64 {
        i64::from((value as i16).swap_bytes())
    }

    #[builtin(name = "__bitops_bswap16u", pure)]
    pub(crate) fn bswap16u(value: i64) -> i64 {
        i64::from((value as u16).swap_bytes())
    }

    #[builtin(name = "__bitops_bswap32s", pure)]
    pub(crate) fn bswap32s(value: i64) -> i64 {
        i64::from((value as i32).swap_bytes())
    }

    #[builtin(name = "__bitops_bswap32u", pure)]
    pub(crate) fn bswap32u(value: i64) -> i64 {
        i64::from((value as u32).swap_bytes())
    }

    #[builtin(name = "__bitops_bswap64", pure)]
    pub(crate) fn bswap64(value: i64) -> i64 {
        (value as u64).swap_bytes() as i64
    }
}
