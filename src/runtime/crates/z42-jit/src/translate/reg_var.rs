//! Promoted-register (2C) read/store: Variable / 2B cache / memory resolution.
//!
//! Split out of `translate/mod.rs` by refactor-jit-translate-split (H2).

use super::*;
use cranelift_codegen::ir::Value;

/// A promoted I32 lives in a native-width SSA variable. Only consumers that
/// require a full frame payload need sign extension. F64 and I64 pass through.
#[inline]
pub(super) fn read_promoted(builder: &mut FunctionBuilder, reg: u32) -> Value {
    let value = builder.use_var(Variable::from_u32(reg));
    if builder.func.dfg.value_type(value) == types::I32 {
        builder.ins().sextend(types::I64, value)
    } else {
        value
    }
}

#[inline]
pub(super) fn write_promoted(builder: &mut FunctionBuilder, rt: &[IrType], reg: u32, value: Value) {
    let value = if is_typed(rt, reg, IrType::I32) && builder.func.dfg.value_type(value) != types::I32 {
        builder.ins().ireduce(types::I32, value)
    } else {
        value
    };
    builder.def_var(Variable::from_u32(reg), value);
}

/// jit-unbox-regalloc Phase 2C: read an integer reg's i64 payload — from its
/// resident Cranelift `Variable` (via `use_var`, Cranelift inserts the SSA
/// phis) if promoted, else via the 2B block-local cache (which loads from
/// `frame.regs` on a miss).
#[inline]
pub(super) fn load_int(
    builder: &mut FunctionBuilder, cache: &mut RegCache, promoted: &[bool],
    regs_base: cranelift_codegen::ir::Value, reg: u32,
) -> cranelift_codegen::ir::Value {
    load_int_as(builder, cache, promoted, regs_base, reg, false)
}

#[inline]
pub(super) fn native_i32(cache: &RegCache, promoted: &[bool], reg: u32) -> bool {
    promoted.get(reg as usize) == Some(&true) && is_typed(cache.reg_types, reg, IrType::I32)
}

/// Keep I32 → I32 data flow native. With opt_level=none a redundant
/// sextend / ireduce pair survives into the generated loop.
#[inline]
pub(super) fn load_int_as(
    builder: &mut FunctionBuilder, cache: &mut RegCache, promoted: &[bool],
    regs_base: Value, reg: u32, narrow: bool,
) -> Value {
    let value = if promoted.get(reg as usize) == Some(&true) {
        builder.use_var(Variable::from_u32(reg))
    } else {
        cache.load_i64(builder, regs_base, reg)
    };
    match (narrow, builder.func.dfg.value_type(value)) {
        (true, types::I64) => builder.ins().ireduce(types::I32, value),
        (false, types::I32) => builder.ins().sextend(types::I64, value),
        _ => value,
    }
}

/// Keep a signed I32 result canonical in the i64 payload, including promoted SSA values.
#[inline]
pub(super) fn sign_extend_int32(
    builder: &mut FunctionBuilder, val: cranelift_codegen::ir::Value,
) -> cranelift_codegen::ir::Value {
    let low = builder.ins().ireduce(types::I32, val);
    builder.ins().sextend(types::I64, low)
}

/// Write an integer reg's i64 payload — to its resident `Variable` (`def_var`)
/// if promoted, else to the 2B cache (deferred spill). No `frame.regs` store
/// either way until a flush (cache) or the `Ret` spill (Variable).
#[inline]
pub(super) fn store_int(
    builder: &mut FunctionBuilder, cache: &mut RegCache, promoted: &[bool],
    reg: u32, val: cranelift_codegen::ir::Value,
) {
    if promoted.get(reg as usize).copied().unwrap_or(false) {
        write_promoted(builder, cache.reg_types, reg, val);
    } else {
        cache.store_i64(reg, val);
    }
}

/// jit-unbox-regalloc Phase 2C (F64 residency): read an F64 reg's payload — from
/// its resident Cranelift `Variable` (declared F64-typed) if promoted, else via a
/// direct `frame.regs` memory load. F64 regs have NO block-local cache (unlike
/// the 2B integer cache — floats never enter `RegCache`); they are either
/// resident Variables or memory-backed, so no cache/flush interaction exists.
#[inline]
pub(super) fn load_f64(
    builder: &mut FunctionBuilder, promoted: &[bool],
    regs_base: cranelift_codegen::ir::Value, reg: u32,
) -> cranelift_codegen::ir::Value {
    if promoted.get(reg as usize).copied().unwrap_or(false) {
        builder.use_var(Variable::from_u32(reg))
    } else {
        let addr = reg_addr(builder, regs_base, reg);
        load_payload(builder, addr, types::F64)
    }
}

/// Write an F64 reg's payload — to its resident `Variable` (`def_var`) if
/// promoted, else straight to `frame.regs[reg]` with the `TAG_F64` discriminant.
#[inline]
pub(super) fn store_f64(
    builder: &mut FunctionBuilder, promoted: &[bool],
    regs_base: cranelift_codegen::ir::Value, reg: u32, val: cranelift_codegen::ir::Value,
) {
    if promoted.get(reg as usize).copied().unwrap_or(false) {
        builder.def_var(Variable::from_u32(reg), val);
    } else {
        let addr = reg_addr(builder, regs_base, reg);
        store_const_tag(builder, addr, TAG_F64, val);
    }
}
