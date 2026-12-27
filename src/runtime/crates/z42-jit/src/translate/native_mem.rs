//! Inline Cranelift JIT lowering for off-heap scalar native memory loads and stores
//! (`__native_read_*` / `__native_write_*`), shared by `class` `extern` fields and `Ptr<T>`.
//!
//! Fast path: verify `base != 0` BEFORE adding `byteOffset`, then execute a single
//! unaligned-safe native load/store instruction directly into/from promoted SSA registers.
//! Cold path (`base == 0` or non-BMP/surrogate `char`): spill promoted registers and
//! invoke the standard builtin helper so `Std.NullReferenceException` unwinds with an
//! exact managed stack trace and catch-handler state.

use super::ctx::TxCtx;
use super::*;
use z42_rs::engine::ir::AbiU32Span;

const NATIVE_MEM_INLINE_SUPPORTED: bool = cfg!(target_pointer_width = "64");

#[derive(Clone, Copy)]
enum NativeScalarOp {
    ReadI8,
    ReadU8,
    ReadI16,
    ReadU16,
    ReadI32,
    ReadU32,
    ReadI64,
    ReadU64,
    ReadF32,
    ReadF64,
    ReadBool,
    ReadChar,
    WriteI8,
    WriteU8,
    WriteI16,
    WriteU16,
    WriteI32,
    WriteU32,
    WriteI64,
    WriteU64,
    WriteF32,
    WriteF64,
    WriteBool,
    WriteChar,
}

impl NativeScalarOp {
    fn of_name(name: &str) -> Option<Self> {
        Some(match name {
            "__native_read_i8" => Self::ReadI8,
            "__native_read_u8" => Self::ReadU8,
            "__native_read_i16" => Self::ReadI16,
            "__native_read_u16" => Self::ReadU16,
            "__native_read_i32" => Self::ReadI32,
            "__native_read_u32" => Self::ReadU32,
            "__native_read_i64" => Self::ReadI64,
            "__native_read_u64" => Self::ReadU64,
            "__native_read_f32" => Self::ReadF32,
            "__native_read_f64" => Self::ReadF64,
            "__native_read_bool" => Self::ReadBool,
            "__native_read_char" => Self::ReadChar,
            "__native_write_i8" => Self::WriteI8,
            "__native_write_u8" => Self::WriteU8,
            "__native_write_i16" => Self::WriteI16,
            "__native_write_u16" => Self::WriteU16,
            "__native_write_i32" => Self::WriteI32,
            "__native_write_u32" => Self::WriteU32,
            "__native_write_i64" => Self::WriteI64,
            "__native_write_u64" => Self::WriteU64,
            "__native_write_f32" => Self::WriteF32,
            "__native_write_f64" => Self::WriteF64,
            "__native_write_bool" => Self::WriteBool,
            "__native_write_char" => Self::WriteChar,
            _ => return None,
        })
    }

    fn expected_argc(self) -> usize {
        match self {
            Self::ReadI8
            | Self::ReadU8
            | Self::ReadI16
            | Self::ReadU16
            | Self::ReadI32
            | Self::ReadU32
            | Self::ReadI64
            | Self::ReadU64
            | Self::ReadF32
            | Self::ReadF64
            | Self::ReadBool
            | Self::ReadChar => 2,
            Self::WriteI8
            | Self::WriteU8
            | Self::WriteI16
            | Self::WriteU16
            | Self::WriteI32
            | Self::WriteU32
            | Self::WriteI64
            | Self::WriteU64
            | Self::WriteF32
            | Self::WriteF64
            | Self::WriteBool
            | Self::WriteChar => 3,
        }
    }
}

pub(super) fn is_inline_native_mem_builtin(name: &str) -> bool {
    NativeScalarOp::of_name(name).is_some()
}

impl<'a, 'b> TxCtx<'a, 'b> {
    fn read_i64_operand(&mut self, reg: u32) -> cranelift_codegen::ir::Value {
        if self.is_promoted(reg) {
            read_promoted(self.builder, reg)
        } else {
            let addr = reg_addr(self.builder, self.regs_base, reg);
            load_payload_i64(self.builder, addr)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_emit_native_mem_builtin(
        &mut self,
        name_str: &str,
        dst: u32,
        args_slice: &[u32],
        name: AbiStr,
        args: AbiU32Span,
        builtin_id: u32,
    ) -> bool {
        if !NATIVE_MEM_INLINE_SUPPORTED {
            return false;
        }
        let Some(op) = NativeScalarOp::of_name(name_str) else {
            return false;
        };
        if args_slice.len() != op.expected_argc() {
            return false;
        }

        let slow_blk = self.builder.create_block();
        let done_blk = self.builder.create_block();
        self.builder.set_cold_block(slow_blk);

        let base = self.read_i64_operand(args_slice[0]);
        let non_null = self.builder.ins().icmp_imm_s(IntCC::NotEqual, base, 0);
        self.continue_if(non_null, slow_blk);

        let off = self.read_i64_operand(args_slice[1]);
        let addr = self.builder.ins().iadd(base, off);
        // Do NOT set `aligned`: off-heap structs with `Pack = 1` or `Ptr<T>.AddBytes` may be unaligned.
        let flags = MemFlagsData::new().with_notrap();

        match op {
            NativeScalarOp::ReadI8 => {
                let v = self.builder.ins().sload8(types::I64, flags, addr, 0);
                self.store_promoted_or_i64(dst, v);
            }
            NativeScalarOp::ReadU8 => {
                let v = self.builder.ins().uload8(types::I64, flags, addr, 0);
                self.store_promoted_or_i64(dst, v);
            }
            NativeScalarOp::ReadI16 => {
                let v = self.builder.ins().sload16(types::I64, flags, addr, 0);
                self.store_promoted_or_i64(dst, v);
            }
            NativeScalarOp::ReadU16 => {
                let v = self.builder.ins().uload16(types::I64, flags, addr, 0);
                self.store_promoted_or_i64(dst, v);
            }
            NativeScalarOp::ReadI32 => {
                let v = self.builder.ins().sload32(flags, addr, 0);
                self.store_promoted_or_i64(dst, v);
            }
            NativeScalarOp::ReadU32 => {
                let v = self.builder.ins().uload32(flags, addr, 0);
                self.store_promoted_or_i64(dst, v);
            }
            NativeScalarOp::ReadI64 | NativeScalarOp::ReadU64 => {
                let v = self.builder.ins().load(types::I64, flags, addr, 0);
                self.store_promoted_or_i64(dst, v);
            }
            NativeScalarOp::ReadF32 => {
                let f32_val = self.builder.ins().load(types::F32, flags, addr, 0);
                let f64_val = self.builder.ins().fpromote(types::F64, f32_val);
                store_f64(self.builder, self.promoted, self.regs_base, dst, f64_val);
            }
            NativeScalarOp::ReadF64 => {
                let f64_val = self.builder.ins().load(types::F64, flags, addr, 0);
                store_f64(self.builder, self.promoted, self.regs_base, dst, f64_val);
            }
            NativeScalarOp::ReadBool => {
                let raw = self.builder.ins().uload8(types::I32, flags, addr, 0);
                let bit = self.builder.ins().icmp_imm_s(IntCC::NotEqual, raw, 0);
                let ext = self.builder.ins().uextend(types::I64, bit);
                let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                store_const_tag(self.builder, dst_addr, TAG_BOOL, ext);
            }
            NativeScalarOp::ReadChar => {
                let raw = self.builder.ins().uload32(flags, addr, 0);
                let bmp_ok = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::UnsignedLessThan, raw, 0xD800);
                self.continue_if(bmp_ok, slow_blk);
                let dst_addr = reg_addr(self.builder, self.regs_base, dst);
                store_const_tag(self.builder, dst_addr, TAG_CHAR, raw);
            }
            NativeScalarOp::WriteI8 | NativeScalarOp::WriteU8 | NativeScalarOp::WriteBool => {
                let val = self.read_i64_operand(args_slice[2]);
                let stored = if matches!(op, NativeScalarOp::WriteBool) {
                    let nz = self.builder.ins().icmp_imm_s(IntCC::NotEqual, val, 0);
                    self.builder.ins().uextend(types::I64, nz)
                } else {
                    val
                };
                self.builder.ins().istore8(flags, stored, addr, 0);
            }
            NativeScalarOp::WriteI16 | NativeScalarOp::WriteU16 => {
                let val = self.read_i64_operand(args_slice[2]);
                self.builder.ins().istore16(flags, val, addr, 0);
            }
            NativeScalarOp::WriteI32 | NativeScalarOp::WriteU32 | NativeScalarOp::WriteChar => {
                let val = self.read_i64_operand(args_slice[2]);
                self.builder.ins().istore32(flags, val, addr, 0);
            }
            NativeScalarOp::WriteI64 | NativeScalarOp::WriteU64 => {
                let val = self.read_i64_operand(args_slice[2]);
                self.builder.ins().store(flags, val, addr, 0);
            }
            NativeScalarOp::WriteF32 => {
                let f64_val = load_f64(self.builder, self.promoted, self.regs_base, args_slice[2]);
                let f32_val = self.builder.ins().fdemote(types::F32, f64_val);
                self.builder.ins().store(flags, f32_val, addr, 0);
            }
            NativeScalarOp::WriteF64 => {
                let f64_val = load_f64(self.builder, self.promoted, self.regs_base, args_slice[2]);
                self.builder.ins().store(flags, f64_val, addr, 0);
            }
        }
        self.builder.ins().jump(done_blk, &[]);

        self.builder.switch_to_block(slow_blk);
        self.spill_promoted_regs_slice(args_slice);
        let d = self.ri(dst);
        let (np, nl) = self.span_val(name);
        let (ap, al) = self.reg_span_val(args);
        let bid = self.builder.ins().iconst(types::I32, builtin_id as i64);
        let inst = self.builder.ins().call(
            self.hr_builtin,
            &[self.frame_val, self.ctx_val, d, bid, np, nl, ap, al],
        );
        let ret = self.builder.inst_results(inst)[0];
        self.check(ret);
        self.reload_promoted_dst(dst);
        self.builder.ins().jump(done_blk, &[]);

        self.builder.switch_to_block(done_blk);
        true
    }
}
