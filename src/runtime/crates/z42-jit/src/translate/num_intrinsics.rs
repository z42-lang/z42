//! Inline Cranelift JIT lowering for `Std.Numerics.BitOperations`, `Std.Math`
//! (`FusedMultiplyAdd`, `BigMul`, `BigMulHigh`), `Std.Buffers.BinaryPrimitives`,
//! and `Std.Numerics.Vector128` builtins and direct static calls.

use super::ctx::TxCtx;
use super::*;
use z42_rs::engine::ir::{AbiStr, AbiU32Span};
use z42_rs::engine::layout::PackedArrayMode;

const NUM_INTRINSICS_SUPPORTED: bool =
    cfg!(all(target_pointer_width = "64", target_endian = "little"));

#[derive(Clone, Copy)]
enum NumOp {
    // BitOperations
    Lzcnt32,
    Lzcnt64,
    Tzcnt32,
    Tzcnt64,
    Popcnt32,
    Popcnt64,
    Rotl32,
    Rotl64,
    Rotr32,
    Rotr64,
    Bswap8s,
    Bswap8u,
    Bswap16s,
    Bswap16u,
    Bswap32s,
    Bswap32u,
    Bswap64,
    // Math
    MathFma,
    MathUmulh,
    MathSmulh,
    MathBigMulI32,
    // BinaryPrimitives (byte[], offset) & UTF-8 string
    BinReadU16Le,
    BinReadI16Le,
    BinReadU16Be,
    BinReadI16Be,
    BinReadU32Le,
    BinReadI32Le,
    BinReadU32Be,
    BinReadI32Be,
    BinReadU64Le,
    BinReadI64Le,
    BinReadU64Be,
    BinReadI64Be,
    BinWrite16Le,
    BinWrite16Be,
    BinWrite32Le,
    BinWrite32Be,
    BinWrite64Le,
    BinWrite64Be,
    BinReadUtf8U64Le,
    // Vector128 64-bit / 128-bit lane primitives
    SimdMovemask8,
    SimdAdd8,
    SimdSub8,
    SimdCmpeq8,
    SimdCmpltU8,
    SimdCmpltS8,
    SimdShl8,
    SimdShrU8,
    SimdShuffle8,
    SimdAdd32,
    SimdSub32,
    SimdMul32,
    SimdCmpeq32,
    SimdCmpltS32,
    SimdCmpltU32,
    SimdShl32,
    SimdShrU32,
}

impl NumOp {
    fn of_builtin(name: &str) -> Option<Self> {
        Some(match name {
            "__bitops_lzcnt32" => Self::Lzcnt32,
            "__bitops_lzcnt64" => Self::Lzcnt64,
            "__bitops_tzcnt32" => Self::Tzcnt32,
            "__bitops_tzcnt64" => Self::Tzcnt64,
            "__bitops_popcnt32" => Self::Popcnt32,
            "__bitops_popcnt64" => Self::Popcnt64,
            "__bitops_rotl32" => Self::Rotl32,
            "__bitops_rotl64" => Self::Rotl64,
            "__bitops_rotr32" => Self::Rotr32,
            "__bitops_rotr64" => Self::Rotr64,
            "__bitops_bswap16s" => Self::Bswap16s,
            "__bitops_bswap16u" => Self::Bswap16u,
            "__bitops_bswap32s" => Self::Bswap32s,
            "__bitops_bswap32u" => Self::Bswap32u,
            "__bitops_bswap64" => Self::Bswap64,
            "__math_fma" => Self::MathFma,
            "__math_umulh" => Self::MathUmulh,
            "__math_smulh" => Self::MathSmulh,
            "__binprim_read_u16_le" => Self::BinReadU16Le,
            "__binprim_read_u32_le" => Self::BinReadU32Le,
            "__binprim_read_u64_le" => Self::BinReadU64Le,
            "__binprim_write_u16_le" => Self::BinWrite16Le,
            "__binprim_write_u32_le" => Self::BinWrite32Le,
            "__binprim_write_u64_le" => Self::BinWrite64Le,
            "__binprim_read_utf8_u64_le" => Self::BinReadUtf8U64Le,
            "__simd128_movemask8" => Self::SimdMovemask8,
            "__simd128_add8" => Self::SimdAdd8,
            "__simd128_sub8" => Self::SimdSub8,
            "__simd128_cmpeq8" => Self::SimdCmpeq8,
            "__simd128_cmplt_u8" => Self::SimdCmpltU8,
            "__simd128_cmplt_s8" => Self::SimdCmpltS8,
            "__simd128_shl8" => Self::SimdShl8,
            "__simd128_shr_u8" => Self::SimdShrU8,
            "__simd128_shuffle8" => Self::SimdShuffle8,
            "__simd128_add32" => Self::SimdAdd32,
            "__simd128_sub32" => Self::SimdSub32,
            "__simd128_mul32" => Self::SimdMul32,
            "__simd128_cmpeq32" => Self::SimdCmpeq32,
            "__simd128_cmplt_s32" => Self::SimdCmpltS32,
            "__simd128_cmplt_u32" => Self::SimdCmpltU32,
            "__simd128_shl32" => Self::SimdShl32,
            "__simd128_shr_u32" => Self::SimdShrU32,
            _ => return None,
        })
    }

    fn of_call(func: &str) -> Option<Self> {
        Some(match func {
            "Std.Numerics.BitOperations.LeadingZeroCount"
            | "Std.Numerics.BitOperations.LeadingZeroCount$1$uint" => Self::Lzcnt32,
            "Std.Numerics.BitOperations.LeadingZeroCount$1$ulong" => Self::Lzcnt64,
            "Std.Numerics.BitOperations.TrailingZeroCount"
            | "Std.Numerics.BitOperations.TrailingZeroCount$1$uint"
            | "Std.Numerics.BitOperations.TrailingZeroCount$1$int" => Self::Tzcnt32,
            "Std.Numerics.BitOperations.TrailingZeroCount$1$ulong"
            | "Std.Numerics.BitOperations.TrailingZeroCount$1$long" => Self::Tzcnt64,
            "Std.Numerics.BitOperations.PopCount"
            | "Std.Numerics.BitOperations.PopCount$1$uint" => Self::Popcnt32,
            "Std.Numerics.BitOperations.PopCount$1$ulong" => Self::Popcnt64,
            "Std.Numerics.BitOperations.RotateLeft"
            | "Std.Numerics.BitOperations.RotateLeft$2$uint$int" => Self::Rotl32,
            "Std.Numerics.BitOperations.RotateLeft$2$ulong$int" => Self::Rotl64,
            "Std.Numerics.BitOperations.RotateRight"
            | "Std.Numerics.BitOperations.RotateRight$2$uint$int" => Self::Rotr32,
            "Std.Numerics.BitOperations.RotateRight$2$ulong$int" => Self::Rotr64,
            "Std.Numerics.BitOperations.ReverseEndianness"
            | "Std.Numerics.BitOperations.ReverseEndianness$1$sbyte" => Self::Bswap8s,
            "Std.Numerics.BitOperations.ReverseEndianness$1$byte" => Self::Bswap8u,
            "Std.Numerics.BitOperations.ReverseEndianness$1$short" => Self::Bswap16s,
            "Std.Numerics.BitOperations.ReverseEndianness$1$ushort" => Self::Bswap16u,
            "Std.Numerics.BitOperations.ReverseEndianness$1$int" => Self::Bswap32s,
            "Std.Numerics.BitOperations.ReverseEndianness$1$uint" => Self::Bswap32u,
            "Std.Numerics.BitOperations.ReverseEndianness$1$long"
            | "Std.Numerics.BitOperations.ReverseEndianness$1$ulong" => Self::Bswap64,
            "Std.Math.FusedMultiplyAdd"
            | "Std.Math.FusedMultiplyAdd$3$double$double$double" => Self::MathFma,
            "Std.Math.BigMulHigh" | "Std.Math.BigMulHigh$2$ulong$ulong" => Self::MathUmulh,
            "Std.Math.BigMulHigh$2$long$long" => Self::MathSmulh,
            "Std.Math.BigMul" | "Std.Math.BigMul$2$int$int" => Self::MathBigMulI32,
            "Std.Buffers.BinaryPrimitives.ReadUInt16LittleEndian"
            | "Std.Buffers.BinaryPrimitives.ReadUInt16LittleEndian$2$byte[]$int"
            | "Std.Buffers.BinaryPrimitives._readU16Le"
            | "Std.Buffers.BinaryPrimitives._readU16Le$2$byte[]$int" => Self::BinReadU16Le,
            "Std.Buffers.BinaryPrimitives.ReadInt16LittleEndian"
            | "Std.Buffers.BinaryPrimitives.ReadInt16LittleEndian$2$byte[]$int" => Self::BinReadI16Le,
            "Std.Buffers.BinaryPrimitives.ReadUInt16BigEndian"
            | "Std.Buffers.BinaryPrimitives.ReadUInt16BigEndian$2$byte[]$int" => Self::BinReadU16Be,
            "Std.Buffers.BinaryPrimitives.ReadInt16BigEndian"
            | "Std.Buffers.BinaryPrimitives.ReadInt16BigEndian$2$byte[]$int" => Self::BinReadI16Be,
            "Std.Buffers.BinaryPrimitives.ReadUInt32LittleEndian"
            | "Std.Buffers.BinaryPrimitives.ReadUInt32LittleEndian$2$byte[]$int"
            | "Std.Buffers.BinaryPrimitives._readU32Le"
            | "Std.Buffers.BinaryPrimitives._readU32Le$2$byte[]$int" => Self::BinReadU32Le,
            "Std.Buffers.BinaryPrimitives.ReadInt32LittleEndian"
            | "Std.Buffers.BinaryPrimitives.ReadInt32LittleEndian$2$byte[]$int" => Self::BinReadI32Le,
            "Std.Buffers.BinaryPrimitives.ReadUInt32BigEndian"
            | "Std.Buffers.BinaryPrimitives.ReadUInt32BigEndian$2$byte[]$int" => Self::BinReadU32Be,
            "Std.Buffers.BinaryPrimitives.ReadInt32BigEndian"
            | "Std.Buffers.BinaryPrimitives.ReadInt32BigEndian$2$byte[]$int" => Self::BinReadI32Be,
            "Std.Buffers.BinaryPrimitives.ReadUInt64LittleEndian"
            | "Std.Buffers.BinaryPrimitives.ReadUInt64LittleEndian$2$byte[]$int"
            | "Std.Buffers.BinaryPrimitives._readU64Le"
            | "Std.Buffers.BinaryPrimitives._readU64Le$2$byte[]$int" => Self::BinReadU64Le,
            "Std.Buffers.BinaryPrimitives.ReadInt64LittleEndian"
            | "Std.Buffers.BinaryPrimitives.ReadInt64LittleEndian$2$byte[]$int" => Self::BinReadI64Le,
            "Std.Buffers.BinaryPrimitives.ReadUInt64BigEndian"
            | "Std.Buffers.BinaryPrimitives.ReadUInt64BigEndian$2$byte[]$int" => Self::BinReadU64Be,
            "Std.Buffers.BinaryPrimitives.ReadInt64BigEndian"
            | "Std.Buffers.BinaryPrimitives.ReadInt64BigEndian$2$byte[]$int" => Self::BinReadI64Be,
            "Std.Buffers.BinaryPrimitives.WriteUInt16LittleEndian"
            | "Std.Buffers.BinaryPrimitives.WriteUInt16LittleEndian$3$byte[]$int$ushort"
            | "Std.Buffers.BinaryPrimitives.WriteInt16LittleEndian"
            | "Std.Buffers.BinaryPrimitives.WriteInt16LittleEndian$3$byte[]$int$short"
            | "Std.Buffers.BinaryPrimitives._writeU16Le"
            | "Std.Buffers.BinaryPrimitives._writeU16Le$3$byte[]$int$ushort" => Self::BinWrite16Le,
            "Std.Buffers.BinaryPrimitives.WriteUInt16BigEndian"
            | "Std.Buffers.BinaryPrimitives.WriteUInt16BigEndian$3$byte[]$int$ushort"
            | "Std.Buffers.BinaryPrimitives.WriteInt16BigEndian"
            | "Std.Buffers.BinaryPrimitives.WriteInt16BigEndian$3$byte[]$int$short" => Self::BinWrite16Be,
            "Std.Buffers.BinaryPrimitives.WriteUInt32LittleEndian"
            | "Std.Buffers.BinaryPrimitives.WriteUInt32LittleEndian$3$byte[]$int$uint"
            | "Std.Buffers.BinaryPrimitives.WriteInt32LittleEndian"
            | "Std.Buffers.BinaryPrimitives.WriteInt32LittleEndian$3$byte[]$int$int"
            | "Std.Buffers.BinaryPrimitives._writeU32Le"
            | "Std.Buffers.BinaryPrimitives._writeU32Le$3$byte[]$int$uint" => Self::BinWrite32Le,
            "Std.Buffers.BinaryPrimitives.WriteUInt32BigEndian"
            | "Std.Buffers.BinaryPrimitives.WriteUInt32BigEndian$3$byte[]$int$uint"
            | "Std.Buffers.BinaryPrimitives.WriteInt32BigEndian"
            | "Std.Buffers.BinaryPrimitives.WriteInt32BigEndian$3$byte[]$int$int" => Self::BinWrite32Be,
            "Std.Buffers.BinaryPrimitives.WriteUInt64LittleEndian"
            | "Std.Buffers.BinaryPrimitives.WriteUInt64LittleEndian$3$byte[]$int$ulong"
            | "Std.Buffers.BinaryPrimitives.WriteInt64LittleEndian"
            | "Std.Buffers.BinaryPrimitives.WriteInt64LittleEndian$3$byte[]$int$long"
            | "Std.Buffers.BinaryPrimitives._writeU64Le"
            | "Std.Buffers.BinaryPrimitives._writeU64Le$3$byte[]$int$ulong" => Self::BinWrite64Le,
            "Std.Buffers.BinaryPrimitives.WriteUInt64BigEndian"
            | "Std.Buffers.BinaryPrimitives.WriteUInt64BigEndian$3$byte[]$int$ulong"
            | "Std.Buffers.BinaryPrimitives.WriteInt64BigEndian"
            | "Std.Buffers.BinaryPrimitives.WriteInt64BigEndian$3$byte[]$int$long" => Self::BinWrite64Be,
            "Std.Buffers.BinaryPrimitives._readUtf8U64Le"
            | "Std.Buffers.BinaryPrimitives._readUtf8U64Le$2$string$int" => Self::BinReadUtf8U64Le,
            "Std.Numerics.Vector128._movemask8"
            | "Std.Numerics.Vector128._movemask8$2$ulong$ulong" => Self::SimdMovemask8,
            "Std.Numerics.Vector128._add8"
            | "Std.Numerics.Vector128._add8$2$ulong$ulong" => Self::SimdAdd8,
            "Std.Numerics.Vector128._sub8"
            | "Std.Numerics.Vector128._sub8$2$ulong$ulong" => Self::SimdSub8,
            "Std.Numerics.Vector128._cmpeq8"
            | "Std.Numerics.Vector128._cmpeq8$2$ulong$ulong" => Self::SimdCmpeq8,
            "Std.Numerics.Vector128._cmpltU8"
            | "Std.Numerics.Vector128._cmpltU8$2$ulong$ulong" => Self::SimdCmpltU8,
            "Std.Numerics.Vector128._cmpltS8"
            | "Std.Numerics.Vector128._cmpltS8$2$ulong$ulong" => Self::SimdCmpltS8,
            "Std.Numerics.Vector128._shl8"
            | "Std.Numerics.Vector128._shl8$2$ulong$int" => Self::SimdShl8,
            "Std.Numerics.Vector128._shrU8"
            | "Std.Numerics.Vector128._shrU8$2$ulong$int" => Self::SimdShrU8,
            "Std.Numerics.Vector128._shuffle8"
            | "Std.Numerics.Vector128._shuffle8$3$ulong$ulong$ulong" => Self::SimdShuffle8,
            "Std.Numerics.Vector128._add32"
            | "Std.Numerics.Vector128._add32$2$ulong$ulong" => Self::SimdAdd32,
            "Std.Numerics.Vector128._sub32"
            | "Std.Numerics.Vector128._sub32$2$ulong$ulong" => Self::SimdSub32,
            "Std.Numerics.Vector128._mul32"
            | "Std.Numerics.Vector128._mul32$2$ulong$ulong" => Self::SimdMul32,
            "Std.Numerics.Vector128._cmpeq32"
            | "Std.Numerics.Vector128._cmpeq32$2$ulong$ulong" => Self::SimdCmpeq32,
            "Std.Numerics.Vector128._cmpltS32"
            | "Std.Numerics.Vector128._cmpltS32$2$ulong$ulong" => Self::SimdCmpltS32,
            "Std.Numerics.Vector128._cmpltU32"
            | "Std.Numerics.Vector128._cmpltU32$2$ulong$ulong" => Self::SimdCmpltU32,
            "Std.Numerics.Vector128._shl32"
            | "Std.Numerics.Vector128._shl32$2$ulong$int" => Self::SimdShl32,
            "Std.Numerics.Vector128._shrU32"
            | "Std.Numerics.Vector128._shrU32$2$ulong$int" => Self::SimdShrU32,
            _ => return None,
        })
    }

    fn expected_argc(self) -> usize {
        match self {
            Self::Lzcnt32
            | Self::Lzcnt64
            | Self::Tzcnt32
            | Self::Tzcnt64
            | Self::Popcnt32
            | Self::Popcnt64
            | Self::Bswap8s
            | Self::Bswap8u
            | Self::Bswap16s
            | Self::Bswap16u
            | Self::Bswap32s
            | Self::Bswap32u
            | Self::Bswap64 => 1,
            Self::MathFma
            | Self::BinWrite16Le
            | Self::BinWrite16Be
            | Self::BinWrite32Le
            | Self::BinWrite32Be
            | Self::BinWrite64Le
            | Self::BinWrite64Be
            | Self::SimdShuffle8 => 3,
            _ => 2,
        }
    }
}

pub(super) fn is_inline_num_builtin(name: &str) -> bool {
    NUM_INTRINSICS_SUPPORTED && NumOp::of_builtin(name).is_some()
}

fn pack_i64x2(
    b: &mut FunctionBuilder,
    lo: cranelift_codegen::ir::Value,
    hi: cranelift_codegen::ir::Value,
) -> cranelift_codegen::ir::Value {
    let v0 = b.ins().scalar_to_vector(types::I64X2, lo);
    b.ins().insertlane(v0, hi, 1)
}

fn simd_bitcast_flags() -> MemFlagsData {
    MemFlagsData::new().with_endianness(cranelift_codegen::ir::Endianness::Little)
}

fn half_to_i8x16(
    b: &mut FunctionBuilder,
    half: cranelift_codegen::ir::Value,
) -> cranelift_codegen::ir::Value {
    let v64 = b.ins().scalar_to_vector(types::I64X2, half);
    b.ins().bitcast(types::I8X16, simd_bitcast_flags(), v64)
}

fn i8x16_to_half(
    b: &mut FunctionBuilder,
    vec: cranelift_codegen::ir::Value,
) -> cranelift_codegen::ir::Value {
    let v64 = b.ins().bitcast(types::I64X2, simd_bitcast_flags(), vec);
    b.ins().extractlane(v64, 0)
}

fn half_to_i32x4(
    b: &mut FunctionBuilder,
    half: cranelift_codegen::ir::Value,
) -> cranelift_codegen::ir::Value {
    let v64 = b.ins().scalar_to_vector(types::I64X2, half);
    b.ins().bitcast(types::I32X4, simd_bitcast_flags(), v64)
}

fn i32x4_to_half(
    b: &mut FunctionBuilder,
    vec: cranelift_codegen::ir::Value,
) -> cranelift_codegen::ir::Value {
    let v64 = b.ins().bitcast(types::I64X2, simd_bitcast_flags(), vec);
    b.ins().extractlane(v64, 0)
}

impl<'a, 'b> TxCtx<'a, 'b> {
    fn read_num_i64(&mut self, reg: u32) -> cranelift_codegen::ir::Value {
        if self.is_promoted(reg) {
            read_promoted(self.builder, reg)
        } else {
            let addr = reg_addr(self.builder, self.regs_base, reg);
            load_payload_i64(self.builder, addr)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_emit_num_builtin(
        &mut self,
        name_str: &str,
        dst: u32,
        args_slice: &[u32],
        name: AbiStr,
        args: AbiU32Span,
        builtin_id: u32,
    ) -> bool {
        if !NUM_INTRINSICS_SUPPORTED {
            return false;
        }
        let Some(op) = NumOp::of_builtin(name_str) else {
            return false;
        };
        if matches!(op, NumOp::MathFma) && self.is_aot() {
            return false;
        }
        if args_slice.len() != op.expected_argc() {
            return false;
        }
        self.emit_num_op(op, dst, args_slice, |cx| {
            cx.spill_promoted_regs_slice(args_slice);
            let d = cx.ri(dst);
            let (np, nl) = cx.span_val(name);
            let (ap, al) = cx.reg_span_val(args);
            let bid = cx.builder.ins().iconst(types::I32, builtin_id as i64);
            let inst = cx.builder.ins().call(
                cx.hr_builtin,
                &[cx.frame_val, cx.ctx_val, d, bid, np, nl, ap, al],
            );
            let ret = cx.builder.inst_results(inst)[0];
            cx.check(ret);
            cx.reload_promoted_dst(dst);
        });
        true
    }

    pub(super) fn try_emit_num_call(
        &mut self,
        dst: u32,
        cs: &z42_rs::engine::ir::IrCallSite,
        args_slice: &[u32],
    ) -> bool {
        if !NUM_INTRINSICS_SUPPORTED || cs.mta.len != 0 {
            return false;
        }
        let func_str = unsafe { cs.func.as_str() };
        let Some(op) = NumOp::of_call(func_str) else {
            return false;
        };
        if matches!(op, NumOp::MathFma) && self.is_aot() {
            return false;
        }
        if args_slice.len() != op.expected_argc() {
            return false;
        }
        let func = cs.func;
        let args = cs.args;
        let mta = cs.mta;
        let method_id = cs.method_id;
        let token_ptr = cs.token_ptr;
        let linear_offset = cs.linear_offset;
        self.emit_num_op(op, dst, args_slice, |cx| {
            cx.emit_call_helper(dst, func, args, mta, method_id, token_ptr, linear_offset);
        });
        true
    }

    fn emit_num_op(
        &mut self,
        op: NumOp,
        dst: u32,
        args: &[u32],
        slow: impl FnOnce(&mut Self),
    ) {
        match op {
            NumOp::Lzcnt32 => {
                let a0 = self.read_num_i64(args[0]);
                let v32 = self.builder.ins().ireduce(types::I32, a0);
                let c32 = self.builder.ins().clz(v32);
                let res = self.builder.ins().uextend(types::I64, c32);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Lzcnt64 => {
                let v = self.read_num_i64(args[0]);
                let res = self.builder.ins().clz(v);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Tzcnt32 => {
                let a0 = self.read_num_i64(args[0]);
                let v32 = self.builder.ins().ireduce(types::I32, a0);
                let c32 = self.builder.ins().ctz(v32);
                let res = self.builder.ins().uextend(types::I64, c32);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Tzcnt64 => {
                let v = self.read_num_i64(args[0]);
                let res = self.builder.ins().ctz(v);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Popcnt32 => {
                let a0 = self.read_num_i64(args[0]);
                let v32 = self.builder.ins().ireduce(types::I32, a0);
                let c32 = self.builder.ins().popcnt(v32);
                let res = self.builder.ins().uextend(types::I64, c32);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Popcnt64 => {
                let v = self.read_num_i64(args[0]);
                let res = self.builder.ins().popcnt(v);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Rotl32 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let v32 = self.builder.ins().ireduce(types::I32, a0);
                let s32 = self.builder.ins().ireduce(types::I32, a1);
                let r32 = self.builder.ins().rotl(v32, s32);
                let res = self.builder.ins().uextend(types::I64, r32);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Rotl64 => {
                let v = self.read_num_i64(args[0]);
                let s = self.read_num_i64(args[1]);
                let res = self.builder.ins().rotl(v, s);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Rotr32 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let v32 = self.builder.ins().ireduce(types::I32, a0);
                let s32 = self.builder.ins().ireduce(types::I32, a1);
                let r32 = self.builder.ins().rotr(v32, s32);
                let res = self.builder.ins().uextend(types::I64, r32);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Rotr64 => {
                let v = self.read_num_i64(args[0]);
                let s = self.read_num_i64(args[1]);
                let res = self.builder.ins().rotr(v, s);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Bswap8s => {
                let a0 = self.read_num_i64(args[0]);
                let v8 = self.builder.ins().ireduce(types::I8, a0);
                let res = self.builder.ins().sextend(types::I64, v8);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Bswap8u => {
                let a0 = self.read_num_i64(args[0]);
                let res = self.builder.ins().band_imm_u(a0, 0xFF);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Bswap16s => {
                let a0 = self.read_num_i64(args[0]);
                let v16 = self.builder.ins().ireduce(types::I16, a0);
                let b16 = self.builder.ins().bswap(v16);
                let res = self.builder.ins().sextend(types::I64, b16);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Bswap16u => {
                let a0 = self.read_num_i64(args[0]);
                let v16 = self.builder.ins().ireduce(types::I16, a0);
                let b16 = self.builder.ins().bswap(v16);
                let res = self.builder.ins().uextend(types::I64, b16);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Bswap32s => {
                let a0 = self.read_num_i64(args[0]);
                let v32 = self.builder.ins().ireduce(types::I32, a0);
                let b32 = self.builder.ins().bswap(v32);
                let res = self.builder.ins().sextend(types::I64, b32);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Bswap32u => {
                let a0 = self.read_num_i64(args[0]);
                let v32 = self.builder.ins().ireduce(types::I32, a0);
                let b32 = self.builder.ins().bswap(v32);
                let res = self.builder.ins().uextend(types::I64, b32);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::Bswap64 => {
                let v = self.read_num_i64(args[0]);
                let res = self.builder.ins().bswap(v);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::MathFma => {
                let x = load_f64(self.builder, self.promoted, self.regs_base, args[0]);
                let y = load_f64(self.builder, self.promoted, self.regs_base, args[1]);
                let z = load_f64(self.builder, self.promoted, self.regs_base, args[2]);
                let res = self.builder.ins().fma(x, y, z);
                store_f64(self.builder, self.promoted, self.regs_base, dst, res);
            }
            NumOp::MathUmulh => {
                let a = self.read_num_i64(args[0]);
                let b = self.read_num_i64(args[1]);
                let res = self.builder.ins().umulhi(a, b);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::MathSmulh => {
                let a = self.read_num_i64(args[0]);
                let b = self.read_num_i64(args[1]);
                let res = self.builder.ins().smulhi(a, b);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::MathBigMulI32 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let a32 = self.builder.ins().ireduce(types::I32, a0);
                let b32 = self.builder.ins().ireduce(types::I32, a1);
                let a64 = self.builder.ins().sextend(types::I64, a32);
                let b64 = self.builder.ins().sextend(types::I64, b32);
                let res = self.builder.ins().imul(a64, b64);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdMovemask8 => {
                let lo = self.read_num_i64(args[0]);
                let hi = self.read_num_i64(args[1]);
                let v64 = pack_i64x2(self.builder, lo, hi);
                let v8 = self.builder.ins().bitcast(types::I8X16, simd_bitcast_flags(), v64);
                let res = self.builder.ins().vhigh_bits(types::I64, v8);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdAdd8 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i8x16(self.builder, a0);
                let vb = half_to_i8x16(self.builder, a1);
                let vr = self.builder.ins().iadd(va, vb);
                let res = i8x16_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdSub8 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i8x16(self.builder, a0);
                let vb = half_to_i8x16(self.builder, a1);
                let vr = self.builder.ins().isub(va, vb);
                let res = i8x16_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdCmpeq8 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i8x16(self.builder, a0);
                let vb = half_to_i8x16(self.builder, a1);
                let vr = self.builder.ins().icmp(IntCC::Equal, va, vb);
                let res = i8x16_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdCmpltU8 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i8x16(self.builder, a0);
                let vb = half_to_i8x16(self.builder, a1);
                let vr = self.builder.ins().icmp(IntCC::UnsignedLessThan, va, vb);
                let res = i8x16_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdCmpltS8 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i8x16(self.builder, a0);
                let vb = half_to_i8x16(self.builder, a1);
                let vr = self.builder.ins().icmp(IntCC::SignedLessThan, va, vb);
                let res = i8x16_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdShl8 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i8x16(self.builder, a0);
                let sh = self.builder.ins().band_imm_u(a1, 7);
                let vr = self.builder.ins().ishl(va, sh);
                let res = i8x16_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdShrU8 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i8x16(self.builder, a0);
                let sh = self.builder.ins().band_imm_u(a1, 7);
                let vr = self.builder.ins().ushr(va, sh);
                let res = i8x16_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdShuffle8 => {
                let lo = self.read_num_i64(args[0]);
                let hi = self.read_num_i64(args[1]);
                let a2 = self.read_num_i64(args[2]);
                let idx = half_to_i8x16(self.builder, a2);
                let v64 = pack_i64x2(self.builder, lo, hi);
                let tbl = self.builder.ins().bitcast(types::I8X16, simd_bitcast_flags(), v64);
                let vr = self.builder.ins().swizzle(tbl, idx);
                let res = i8x16_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdAdd32 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i32x4(self.builder, a0);
                let vb = half_to_i32x4(self.builder, a1);
                let vr = self.builder.ins().iadd(va, vb);
                let res = i32x4_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdSub32 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i32x4(self.builder, a0);
                let vb = half_to_i32x4(self.builder, a1);
                let vr = self.builder.ins().isub(va, vb);
                let res = i32x4_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdMul32 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i32x4(self.builder, a0);
                let vb = half_to_i32x4(self.builder, a1);
                let vr = self.builder.ins().imul(va, vb);
                let res = i32x4_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdCmpeq32 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i32x4(self.builder, a0);
                let vb = half_to_i32x4(self.builder, a1);
                let vr = self.builder.ins().icmp(IntCC::Equal, va, vb);
                let res = i32x4_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdCmpltS32 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i32x4(self.builder, a0);
                let vb = half_to_i32x4(self.builder, a1);
                let vr = self.builder.ins().icmp(IntCC::SignedLessThan, va, vb);
                let res = i32x4_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdCmpltU32 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i32x4(self.builder, a0);
                let vb = half_to_i32x4(self.builder, a1);
                let vr = self.builder.ins().icmp(IntCC::UnsignedLessThan, va, vb);
                let res = i32x4_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdShl32 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i32x4(self.builder, a0);
                let sh = self.builder.ins().band_imm_u(a1, 31);
                let vr = self.builder.ins().ishl(va, sh);
                let res = i32x4_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            NumOp::SimdShrU32 => {
                let a0 = self.read_num_i64(args[0]);
                let a1 = self.read_num_i64(args[1]);
                let va = half_to_i32x4(self.builder, a0);
                let sh = self.builder.ins().band_imm_u(a1, 31);
                let vr = self.builder.ins().ushr(va, sh);
                let res = i32x4_to_half(self.builder, vr);
                self.store_promoted_or_i64(dst, res);
            }
            _ => self.emit_binprim_mem_op(op, dst, args, slow),
        }
    }

    fn emit_binprim_mem_op(
        &mut self,
        op: NumOp,
        dst: u32,
        args: &[u32],
        slow: impl FnOnce(&mut Self),
    ) {
        let slow_blk = self.builder.create_block();
        let done_blk = self.builder.create_block();
        self.builder.set_cold_block(slow_blk);
        let unaligned = MemFlagsData::new().with_notrap();

        if matches!(op, NumOp::BinReadUtf8U64Le) {
            let trusted = MemFlagsData::trusted();
            let recv_addr = reg_addr(self.builder, self.regs_base, args[0]);
            let tag = load_tag(self.builder, recv_addr);
            let is_str = self.builder.ins().icmp_imm_s(IntCC::Equal, tag, TAG_STR as i64);
            self.continue_if(is_str, slow_blk);

            let bits = load_payload_i64(self.builder, recv_addr);
            let hdr = self.builder.ins().band_imm_s(bits, self.layout.str_handle_addr_mask as i64);
            let len = self.builder.ins().uload32(trusted, hdr, self.layout.str_len_offset);
            let len_ok = self.builder.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, len, 8);
            self.continue_if(len_ok, slow_blk);

            let off = self.read_num_i64(args[1]);
            let max_off = self.builder.ins().iadd_imm_s(len, -8);
            let in_bounds = self.builder.ins().icmp(IntCC::UnsignedLessThanOrEqual, off, max_off);
            self.continue_if(in_bounds, slow_blk);

            let at = self.builder.ins().iadd(hdr, off);
            let v = self.builder.ins().load(types::I64, unaligned, at, self.layout.str_data_offset);
            self.store_promoted_or_i64(dst, v);
            self.builder.ins().jump(done_blk, &[]);
        } else {
            let width: i64 = match op {
                NumOp::BinReadU16Le | NumOp::BinReadI16Le | NumOp::BinReadU16Be
                | NumOp::BinReadI16Be | NumOp::BinWrite16Le | NumOp::BinWrite16Be => 2,
                NumOp::BinReadU32Le | NumOp::BinReadI32Le | NumOp::BinReadU32Be
                | NumOp::BinReadI32Be | NumOp::BinWrite32Le | NumOp::BinWrite32Be => 4,
                _ => 8,
            };
            let (data, len) = self.packed_read_data(args[0], PackedArrayMode::Bytes, slow_blk);
            let len_ok = self.builder.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, len, width);
            self.continue_if(len_ok, slow_blk);

            let off = self.read_num_i64(args[1]);
            let max_off = self.builder.ins().iadd_imm_s(len, -width);
            let in_bounds = self.builder.ins().icmp(IntCC::UnsignedLessThanOrEqual, off, max_off);
            self.continue_if(in_bounds, slow_blk);

            let addr = self.builder.ins().iadd(data, off);
            match op {
                NumOp::BinReadU16Le => {
                    let v = self.builder.ins().uload16(types::I64, unaligned, addr, 0);
                    self.store_promoted_or_i64(dst, v);
                }
                NumOp::BinReadI16Le => {
                    let v = self.builder.ins().sload16(types::I64, unaligned, addr, 0);
                    self.store_promoted_or_i64(dst, v);
                }
                NumOp::BinReadU16Be => {
                    let raw = self.builder.ins().load(types::I16, unaligned, addr, 0);
                    let sw = self.builder.ins().bswap(raw);
                    let v = self.builder.ins().uextend(types::I64, sw);
                    self.store_promoted_or_i64(dst, v);
                }
                NumOp::BinReadI16Be => {
                    let raw = self.builder.ins().load(types::I16, unaligned, addr, 0);
                    let sw = self.builder.ins().bswap(raw);
                    let v = self.builder.ins().sextend(types::I64, sw);
                    self.store_promoted_or_i64(dst, v);
                }
                NumOp::BinReadU32Le => {
                    let v = self.builder.ins().uload32(unaligned, addr, 0);
                    self.store_promoted_or_i64(dst, v);
                }
                NumOp::BinReadI32Le => {
                    let v = self.builder.ins().sload32(unaligned, addr, 0);
                    self.store_promoted_or_i64(dst, v);
                }
                NumOp::BinReadU32Be => {
                    let raw = self.builder.ins().load(types::I32, unaligned, addr, 0);
                    let sw = self.builder.ins().bswap(raw);
                    let v = self.builder.ins().uextend(types::I64, sw);
                    self.store_promoted_or_i64(dst, v);
                }
                NumOp::BinReadI32Be => {
                    let raw = self.builder.ins().load(types::I32, unaligned, addr, 0);
                    let sw = self.builder.ins().bswap(raw);
                    let v = self.builder.ins().sextend(types::I64, sw);
                    self.store_promoted_or_i64(dst, v);
                }
                NumOp::BinReadU64Le | NumOp::BinReadI64Le => {
                    let v = self.builder.ins().load(types::I64, unaligned, addr, 0);
                    self.store_promoted_or_i64(dst, v);
                }
                NumOp::BinReadU64Be | NumOp::BinReadI64Be => {
                    let raw = self.builder.ins().load(types::I64, unaligned, addr, 0);
                    let v = self.builder.ins().bswap(raw);
                    self.store_promoted_or_i64(dst, v);
                }
                NumOp::BinWrite16Le => {
                    let val = self.read_num_i64(args[2]);
                    self.builder.ins().istore16(unaligned, val, addr, 0);
                }
                NumOp::BinWrite16Be => {
                    let val = self.read_num_i64(args[2]);
                    let v16 = self.builder.ins().ireduce(types::I16, val);
                    let sw = self.builder.ins().bswap(v16);
                    self.builder.ins().store(unaligned, sw, addr, 0);
                }
                NumOp::BinWrite32Le => {
                    let val = self.read_num_i64(args[2]);
                    self.builder.ins().istore32(unaligned, val, addr, 0);
                }
                NumOp::BinWrite32Be => {
                    let val = self.read_num_i64(args[2]);
                    let v32 = self.builder.ins().ireduce(types::I32, val);
                    let sw = self.builder.ins().bswap(v32);
                    self.builder.ins().store(unaligned, sw, addr, 0);
                }
                NumOp::BinWrite64Le => {
                    let val = self.read_num_i64(args[2]);
                    self.builder.ins().store(unaligned, val, addr, 0);
                }
                NumOp::BinWrite64Be => {
                    let val = self.read_num_i64(args[2]);
                    let sw = self.builder.ins().bswap(val);
                    self.builder.ins().store(unaligned, sw, addr, 0);
                }
                _ => {}
            }
            self.builder.ins().jump(done_blk, &[]);
        }

        self.builder.switch_to_block(slow_blk);
        slow(self);
        self.builder.ins().jump(done_blk, &[]);
        self.builder.switch_to_block(done_blk);
    }
}
