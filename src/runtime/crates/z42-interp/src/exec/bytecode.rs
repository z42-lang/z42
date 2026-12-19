//! Unified whole-function flat predecoded bytecode stream (`BcOp`) and single-loop
//! PC dispatcher for `z42-interp`.
//!
//! Predecodes an entire [`IrFunction`] once into 16-byte fixed-width [`BcOp`] slots with
//! pre-validated `< max_reg` `u16` register indices, direct target PCs, dead-condition
//! store elision, intra-block single-use constant folding (`AddImm`, `SubImm`,
//! `CmpImmJumpI64`, `DivPow2I64`, `BitAndImm`), specialized inline array/field operations,
//! and batched local safepoint countdowns.
//!
//! Any cold cache miss, write-barrier trigger, type mismatch, division by zero, or
//! non-inlined opcode falls back to the authoritative [`IrFunction`] at the exact
//! `(block_idx, instr_idx)` recorded in `locs` without replaying completed writes.

use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicU8, Ordering};

use z42_rs::engine::append::{GuardedAppend, MONO_EMPTY};
use z42_abi::component::ComponentStatus;
use z42_rs::engine::index_get::GuardedIndexGet;
use z42_rs::engine::ir::{
    IrAuxSite, IrBlock, IrFunction, IrInsn, IrStrIntrinsic, IrTerm, IrType, IR_METHOD_FLAG_SRET,
    IR_METHOD_FLAG_VCALL_FORWARD,
};
use z42_rs::engine::scalar::{
    add_numeric, eval_cmp_i64, eval_cmp_primitive, int_div, int_rem, pair_u64, reg_is_u64,
    shift_left, shift_right, sub_numeric, uint_div, uint_rem, CmpOp, ScalarError, ScalarIntLeaf,
    PIC_OP_ADD, PIC_OP_BIT_AND, PIC_OP_BIT_OR, PIC_OP_BIT_XOR, PIC_OP_CONST, PIC_OP_MUL,
    PIC_OP_REVERSE_SUB, VCALL_LEAF_PIC_EMPTY, VCALL_LEAF_PIC_SLOTS,
};
use z42_abi::types::{
    type_tag, value_tag, AbiExecOutcome, AbiOpaqueSpan, AbiOutcomeKind, AbiValue, ModuleHandle,
    ThreadHandle,
};

use crate::fusion::SuperInsn;
use crate::runtime::frame::{InterpFrame, OSR_THRESHOLD_UNSET};
use crate::runtime::{BaselineEngine, PreparedPlan};

use super::instr::{apply_call_outcome, exec_call_site, exec_instr, exec_vcall_site, StepResult};
use super::{
    callee_threw, eval_cmp_val, exec_function_from_receiver_regs, exec_function_from_regs,
    fast_mem, init_osr_threshold_cold, locate_error, raise_scalar_error, report_error,
    run_ref_writebacks_slow, take_exception_or_fatal, throw_here, try_osr_cold, Unwind,
};

/// Maximum back-edges absorbed locally in a CPU register before syncing with
/// `ThreadExecState::safepoint_skip`. Bounded at 64 (~0.4 us in a tight loop) so
/// cross-thread `force_safepoint` pokes are observed well below the 1 ms repoke interval,
/// while `throttle_n == 1` still polls on every single back-edge.
const MAX_SAFEPOINT_BATCH: u32 = 64;

const BRANCH_YES_BACKEDGE: u8 = 1 << 0;
const BRANCH_NO_BACKEDGE: u8 = 1 << 1;

const CMP_OP_MASK: u8 = 0x07;
const CMP_UNSIGNED: u8 = 1 << 3;
const CMP_YES_BACKEDGE: u8 = 1 << 4;
const CMP_NO_BACKEDGE: u8 = 1 << 5;
const CMP_IMM_SWAPPED: u8 = 1 << 6;

const SELECT_MODE_MASK: u8 = 0x30;
const SELECT_MODE_IMM: u8 = 0x00;
const SELECT_MODE_REG: u8 = 0x10;
const SELECT_MODE_ADD: u8 = 0x20;

const ADD_FLAG_A_U64: u8 = 1 << 0;
const ADD_FLAG_B_U64: u8 = 1 << 1;
const ADD_FLAG_IMM_LHS: u8 = 1 << 2;

#[inline(always)]
const fn encode_cmp_op(op: CmpOp) -> u8 {
    op as u8
}

#[inline(always)]
const fn decode_cmp_op(flags: u8) -> CmpOp {
    match flags & CMP_OP_MASK {
        0 => CmpOp::Lt,
        1 => CmpOp::Le,
        2 => CmpOp::Gt,
        3 => CmpOp::Ge,
        4 => CmpOp::Eq,
        _ => CmpOp::Ne,
    }
}

#[inline(always)]
const fn flip_cmp_op(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Lt => CmpOp::Gt,
        CmpOp::Le => CmpOp::Ge,
        CmpOp::Gt => CmpOp::Lt,
        CmpOp::Ge => CmpOp::Le,
        CmpOp::Eq => CmpOp::Eq,
        CmpOp::Ne => CmpOp::Ne,
    }
}

#[inline(always)]
const fn invert_cmp_op(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Lt => CmpOp::Ge,
        CmpOp::Le => CmpOp::Gt,
        CmpOp::Gt => CmpOp::Le,
        CmpOp::Ge => CmpOp::Lt,
        CmpOp::Eq => CmpOp::Ne,
        CmpOp::Ne => CmpOp::Eq,
    }
}

/// Branchless, jump-table-free `i64` comparison evaluator for `Select*`/`CondAdd*` ops.
/// Keeps `Program::execute` free of inner 6-way switch tables and eliminates branch mispredictions.
#[inline(always)]
fn eval_cmp_i64_branchless(op_flags: u8, a: i64, b: i64, unsigned: bool) -> bool {
    let lt = core::hint::select_unpredictable(unsigned, (a as u64) < (b as u64), a < b);
    let eq = a == b;
    // 3-state x 6-op truth table for Lt(0), Le(1), Gt(2), Ge(3), Eq(4), Ne(5):
    //   state 0 (gt: lt=0, eq=0): Gt|Ge|Ne = 0x2c
    //   state 1 (eq: lt=0, eq=1): Le|Ge|Eq = 0x1a
    //   state 2 (lt: lt=1, eq=0): Lt|Le|Ne = 0x23
    const CMP_TABLE: u32 = 0x0023_1a2c;
    let shift = (u32::from(lt) << 4) | (u32::from(eq) << 3) | u32::from(op_flags & CMP_OP_MASK);
    ((CMP_TABLE >> shift) & 1) != 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum BinKind {
    Div,
    DivU,
    Rem,
    RemU,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    ShrU,
    CmpLt,
    CmpLtU,
    CmpLe,
    CmpLeU,
    CmpGt,
    CmpGtU,
    CmpGe,
    CmpGeU,
    CmpEq,
    CmpEqU,
    CmpNe,
    CmpNeU,
}

impl BinKind {
    #[inline(always)]
    const fn from_cmp(op: CmpOp, unsigned: bool) -> Self {
        match (op, unsigned) {
            (CmpOp::Lt, false) => Self::CmpLt,
            (CmpOp::Lt, true) => Self::CmpLtU,
            (CmpOp::Le, false) => Self::CmpLe,
            (CmpOp::Le, true) => Self::CmpLeU,
            (CmpOp::Gt, false) => Self::CmpGt,
            (CmpOp::Gt, true) => Self::CmpGtU,
            (CmpOp::Ge, false) => Self::CmpGe,
            (CmpOp::Ge, true) => Self::CmpGeU,
            (CmpOp::Eq, false) => Self::CmpEq,
            (CmpOp::Eq, true) => Self::CmpEqU,
            (CmpOp::Ne, false) => Self::CmpNe,
            (CmpOp::Ne, true) => Self::CmpNeU,
        }
    }

    #[inline(always)]
    const fn as_cmp(self) -> Option<(CmpOp, bool)> {
        match self {
            Self::CmpLt => Some((CmpOp::Lt, false)),
            Self::CmpLtU => Some((CmpOp::Lt, true)),
            Self::CmpLe => Some((CmpOp::Le, false)),
            Self::CmpLeU => Some((CmpOp::Le, true)),
            Self::CmpGt => Some((CmpOp::Gt, false)),
            Self::CmpGtU => Some((CmpOp::Gt, true)),
            Self::CmpGe => Some((CmpOp::Ge, false)),
            Self::CmpGeU => Some((CmpOp::Ge, true)),
            Self::CmpEq => Some((CmpOp::Eq, false)),
            Self::CmpEqU => Some((CmpOp::Eq, true)),
            Self::CmpNe => Some((CmpOp::Ne, false)),
            Self::CmpNeU => Some((CmpOp::Ne, true)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum FloatBinKind {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum UnaryKind {
    Neg,
    Not,
    BitNot,
}

/// 16-byte fixed-width predecoded interpreter instruction.
#[derive(Clone, Copy, Debug)]
pub(crate) enum BcOp {
    RetVoid,
    RetVal {
        reg: u16,
    },
    Jump {
        target_pc: u32,
    },
    Backedge {
        target_pc: u32,
    },
    Branch {
        flags: u8,
        cond: u16,
        yes_pc: u32,
        no_pc: u32,
    },
    /// Fused `Cmp + BrCond` whose boolean `dst` has no other readers in the function.
    CmpJumpI64 {
        op_flags: u8,
        a: u16,
        b: u16,
        yes_pc: u32,
        no_pc: u32,
    },
    /// Fused `Cmp(reg, imm16) + BrCond` whose boolean `dst` has no other readers.
    CmpImmJumpI64 {
        op_flags: u8,
        src: u16,
        imm: i16,
        yes_pc: u32,
        no_pc: u32,
    },
    /// Fused `Cmp + BrCond` on non-integer operands (`obj == null`, `f64 < f64`, etc.) with dead `dst`.
    CmpJumpAny {
        op_flags: u8,
        a: u16,
        b: u16,
        yes_pc: u32,
        no_pc: u32,
    },
    /// Fused `Cmp + BrCond` when `dst` remains live past the terminator (`u16` PCs).
    CmpSetJumpI64 {
        op_flags: u8,
        dst: u16,
        a: u16,
        b: u16,
        yes_pc: u16,
        no_pc: u16,
    },
    /// Fused rotated-loop step: `idx = idx + step; if cmp(idx, bound) { yes_pc } else { no_pc }`
    /// with dead bool `dst` and `u16` PCs.
    AddImmCmpJumpI64 {
        op_flags: u8,
        idx: u16,
        step: i16,
        bound: u16,
        yes_pc: u16,
        no_pc: u16,
    },
    ConstI64 {
        dst: u16,
        val: i64,
    },
    ConstF64 {
        dst: u16,
        bits: u64,
    },
    ConstTag {
        tag: u8,
        dst: u16,
        payload: u64,
    },
    Copy {
        dst: u16,
        src: u16,
    },
    AddI64 {
        dst: u16,
        a: u16,
        b: u16,
    },
    SubI64 {
        dst: u16,
        a: u16,
        b: u16,
    },
    MulI64 {
        dst: u16,
        a: u16,
        b: u16,
    },
    AddImm {
        add_flags: u8,
        dst: u16,
        src: u16,
        imm: i32,
    },
    SubImm {
        any_u64: u8,
        dst: u16,
        src: u16,
        imm: i32,
    },
    AddImmBackedge {
        add_flags: u8,
        dst: u16,
        src: u16,
        imm: i32,
        target_pc: u32,
    },
    SubImmBackedge {
        any_u64: u8,
        dst: u16,
        src: u16,
        imm: i32,
        target_pc: u32,
    },
    AddBackedge {
        dst: u16,
        a: u16,
        b: u16,
        target_pc: u32,
    },
    /// Signed division by a positive power of two `2^shift` (`1 <= shift < 63`),
    /// preserving truncation toward zero across all `i64` values including `i64::MIN`.
    DivPow2I64 {
        shift: u8,
        dst: u16,
        src: u16,
    },
    BitAndImm {
        dst: u16,
        src: u16,
        imm: i32,
    },
    BinI64 {
        kind: BinKind,
        dst: u16,
        a: u16,
        b: u16,
    },
    CmpAny {
        op_flags: u8,
        dst: u16,
        a: u16,
        b: u16,
    },
    BinF64 {
        kind: FloatBinKind,
        dst: u16,
        a: u16,
        b: u16,
    },
    /// Unified branchless single-pred triangle op (falls through to `pc + 1`):
    /// - `SELECT_MODE_IMM`: `if cmp(a, cmp_imm) { dst = val_imm }`
    /// - `SELECT_MODE_REG`: `if cmp(a, b) { dst = regs[val_imm as u16] }`
    /// - `SELECT_MODE_ADD`: `if cmp(a, cmp_imm) { dst = dst + regs[b] }`
    SelectOpI64 {
        op_flags: u8,
        dst: u16,
        a: u16,
        b: u16,
        cmp_imm: i32,
        val_imm: i32,
    },
    Unary {
        kind: UnaryKind,
        dst: u16,
        src: u16,
    },
    /// Primitive numeric conversion fast path (`I64` -> integer narrowing/pass-through,
    /// `F64` -> `F32`/`F64`); any other source tag or target falls back to `exec_ir_cold`.
    ConvertPrim {
        to_tag: u8,
        dst: u16,
        src: u16,
    },
    ArrayGetI32 {
        dst: u16,
        arr: u16,
        idx: u16,
    },
    /// Fused `tmp = arr[idx]; dst = acc + tmp` on `i32[]` where `tmp` has a single dead use.
    ArrayGetI32AddI64 {
        dst: u16,
        acc: u16,
        arr: u16,
        idx: u16,
    },
    /// Fused `tmp = arr[idx]; if cmp(tmp, other) { yes_pc } else { no_pc }` on `i32[]`.
    ArrayGetI32CmpJump {
        op_flags: u8,
        arr: u16,
        idx: u16,
        other: u16,
        yes_pc: u16,
        no_pc: u16,
    },
    /// Fused `tmp = arr[idx]; if cmp(tmp, imm) { yes_pc } else { no_pc }` on `i32[]`.
    ArrayGetI32CmpImmJump {
        op_flags: u8,
        arr: u16,
        idx: u16,
        imm: i16,
        yes_pc: u16,
        no_pc: u16,
    },
    ArrayGetI64 {
        dst: u16,
        arr: u16,
        idx: u16,
    },
    ArrayGetF64 {
        dst: u16,
        arr: u16,
        idx: u16,
    },
    ArrayGetRef {
        dst: u16,
        arr: u16,
        idx: u16,
    },
    ArrayGetGeneric {
        erased: u8,
        dst: u16,
        arr: u16,
        idx: u16,
    },
    ArraySetI32 {
        arr: u16,
        idx: u16,
        val: u16,
    },
    ArraySetGeneric {
        arr: u16,
        idx: u16,
        val: u16,
    },
    ArrayLen {
        dst: u16,
        arr: u16,
    },
    FieldGet {
        is_len_name: u8,
        dst: u16,
        obj: u16,
        ic_ptr: *const c_void,
    },
    FieldSet {
        obj: u16,
        val: u16,
        ic_ptr: *const c_void,
    },
    StaticGet {
        dst: u16,
        abs_insn: u32,
    },
    StaticSet {
        val: u16,
        abs_insn: u32,
    },
    ConstStr {
        dst: u16,
        idx: u32,
    },
    Call {
        dst: u16,
        site: u16,
        block: u16,
        ii: u16,
    },
    VCall {
        dst: u16,
        obj: u16,
        site: u16,
        block: u16,
        ii: u16,
    },
    ExecIr {
        block: u16,
        ii: u16,
        abs_insn: u32,
    },
    Throw {
        reg: u16,
        block: u16,
        linear_offset: u32,
    },
}

const _: () = assert!(core::mem::size_of::<BcOp>() <= 16);

// SAFETY: `BcOp::FieldGet` / `FieldSet` hold immutable Core `FieldIc` pointers from `IrFunction`.
unsafe impl Send for BcOp {}
unsafe impl Sync for BcOp {}

/// Sentinel in `VCallLeafPic::arg` for 0-argument virtual calls (`Speak()`).
const VCALL_ARG_NONE: u16 = u16::MAX;
/// Sentinel in `VCallLeafPic::arg` for sites ineligible for the scalar-leaf PIC.
const VCALL_ARG_INELIGIBLE: u16 = u16::MAX - 1;

/// Single-cache-line 4-slot 64-bit `ScalarIntLeaf` PIC plus pre-validated arg register.
pub(crate) struct VCallLeafPic {
    pub(crate) slots: [AtomicU64; VCALL_LEAF_PIC_SLOTS],
    pub(crate) arg: u16,
}

impl VCallLeafPic {
    fn new(arg: u16) -> Self {
        Self {
            slots: [const { AtomicU64::new(VCALL_LEAF_PIC_EMPTY) }; VCALL_LEAF_PIC_SLOTS],
            arg,
        }
    }
}

pub(crate) const CALL_FAST_INELIGIBLE: u16 = u16::MAX;
pub(crate) const CALL_FAST_NONE: u8 = 0;
pub(crate) const CALL_FAST_APPEND: u8 = 1;
pub(crate) const CALL_FAST_INDEX_GET: u8 = 2;
/// High bit of `CallFastSlot::tail_flags`: a trailing integer `Add` was fused into the
/// call site (`BcOp::Call.dst` carries `add_acc`, `CallFastSlot::tail_dst` carries `add_dst`).
pub(crate) const CALL_FAST_HAS_ADD: u8 = 0x80;
pub(crate) const CALL_FAST_CONVERT_MASK: u8 = 0x7F;

/// Per-call-site inline fast-path cache for 2-arg `GuardedAppend` (e.g. `List<T>.Add`)
/// and `GuardedIndexGet` (e.g. `List<T>.get_Item`) calls.
/// `mono` stays `MONO_EMPTY` until pure-interpreter `exec_call_bc` proves non-null
/// barrier pointers + a monomorphic hit, eliminating `PreparedPlan`, `IrFunction`,
/// and `Box<...>` pointer chasing inside `BcOp::Call`.
///
/// Kept at 40 bytes so `Program::execute`'s `call_fasts` stride and hot dispatch
/// layout stay unchanged.
pub(crate) struct CallFastSlot {
    pub(crate) mono: AtomicU64,
    pub(crate) ready_ptr: AtomicPtr<AtomicU32>,
    pub(crate) epoch_ptr: AtomicPtr<AtomicU32>,
    pub(crate) amb_ptr: AtomicPtr<AtomicBool>,
    pub(crate) kind: AtomicU8,
    /// Low 7 bits: non-zero `type_tag` when an immediately following `Convert` was fused.
    /// Bit 7 (`CALL_FAST_HAS_ADD`): a trailing integer `Add` was also fused (with `add_acc`
    /// stored in `BcOp::Call.dst` and `add_dst` in `tail_dst`; the dead intermediate
    /// `call_dst`/`convert_dst` are recovered from `IrInsn` only on slow paths).
    pub(crate) tail_flags: u8,
    pub(crate) recv: u16,
    pub(crate) arg1: u16,
    /// Final destination register for a fused `Convert` or fused `Add` when `tail_flags != 0`.
    pub(crate) tail_dst: u16,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<CallFastSlot>() == 40);

impl CallFastSlot {
    #[inline(always)]
    pub(crate) const fn has_add(&self) -> bool {
        (self.tail_flags & CALL_FAST_HAS_ADD) != 0
    }

    #[inline(always)]
    pub(crate) const fn convert_to_tag(&self) -> u8 {
        self.tail_flags & CALL_FAST_CONVERT_MASK
    }
}

#[inline(never)]
unsafe fn try_call_fast(
    layout: &z42_rs::engine::layout::VmLayout,
    cf: &CallFastSlot,
    mono: u64,
    regs: *mut AbiValue,
    dst: u16,
) -> bool {
    let ready = unsafe { (*cf.ready_ptr.load(Ordering::Relaxed)).load(Ordering::Relaxed) };
    let epoch = unsafe { (*cf.epoch_ptr.load(Ordering::Relaxed)).load(Ordering::Relaxed) };
    if ready == 0
        || ready != epoch
        || unsafe { (*cf.amb_ptr.load(Ordering::Relaxed)).load(Ordering::Relaxed) }
    {
        return false;
    }
    let obj = unsafe { *regs.add(usize::from(cf.recv)) };
    let arg1 = unsafe { *regs.add(usize::from(cf.arg1)) };
    match cf.kind.load(Ordering::Relaxed) {
        CALL_FAST_APPEND => {
            if cf.tail_flags != 0 {
                return false;
            }
            if unsafe { GuardedAppend::try_append_mono(layout, mono, obj, arg1) } {
                unsafe {
                    fast_mem::write_reg_raw(regs, dst, value_tag::NULL, 0);
                }
                return true;
            }
        }
        CALL_FAST_INDEX_GET => {
            if let Some(val) = unsafe { GuardedIndexGet::try_get_mono(layout, mono, obj, arg1) } {
                let flags = cf.tail_flags;
                if flags == 0 {
                    unsafe {
                        fast_mem::write_reg_raw(regs, dst, val.tag, val.payload);
                    }
                    return true;
                }
                if (flags & CALL_FAST_HAS_ADD) != 0 {
                    if val.tag == value_tag::I64
                        && unsafe { fast_mem::reg_tag(regs, dst) } == value_tag::I64
                    {
                        let raw = val.payload as i64;
                        let rhs = if (flags & CALL_FAST_CONVERT_MASK) == type_tag::I32 {
                            i64::from(raw as i32)
                        } else {
                            raw
                        };
                        let sum = (unsafe { fast_mem::reg_payload(regs, dst) } as i64)
                            .wrapping_add(rhs);
                        unsafe { fast_mem::write_reg_i64(regs, cf.tail_dst, sum) };
                        return true;
                    }
                    return false;
                }
                let Some((tag, payload)) = convert_prim_fast(val, flags) else {
                    return false;
                };
                unsafe {
                    fast_mem::write_reg_raw(regs, cf.tail_dst, tag, payload);
                }
                return true;
            }
        }
        _ => {}
    }
    false
}

#[inline(always)]
fn is_fast_convert_prim_tag(to_tag: u8) -> bool {
    matches!(
        to_tag,
        type_tag::I8
            | type_tag::I16
            | type_tag::I32
            | type_tag::I64
            | type_tag::U8
            | type_tag::U16
            | type_tag::U32
            | type_tag::U64
            | type_tag::F32
            | type_tag::F64
            | type_tag::CHAR
    )
}

#[cold]
#[inline(never)]
fn convert_prim_rare(val: AbiValue, to_tag: u8) -> Option<(u8, u64)> {
    if val.tag == value_tag::I64 {
        let x = val.payload as i64;
        let out = match to_tag {
            type_tag::I8 => i64::from(x as i8),
            type_tag::I16 => i64::from(x as i16),
            type_tag::U8 => i64::from(x as u8),
            type_tag::U16 => i64::from(x as u16),
            type_tag::U32 => i64::from(x as u32),
            type_tag::U64 => x,
            _ => return None,
        };
        return Some((value_tag::I64, out as u64));
    }
    if val.tag == value_tag::F64 && to_tag == type_tag::F32 {
        return Some((value_tag::F64, val.payload));
    }
    if val.tag == value_tag::CHAR
        && to_tag == type_tag::CHAR
        && char::from_u32(val.payload as u32).is_some()
    {
        return Some((value_tag::CHAR, val.payload));
    }
    None
}

#[inline(always)]
fn convert_prim_fast(val: AbiValue, to_tag: u8) -> Option<(u8, u64)> {
    if val.tag == value_tag::I64 {
        if to_tag == type_tag::I32 {
            return Some((value_tag::I64, i64::from(val.payload as i32) as u64));
        }
        if to_tag == type_tag::I64 {
            return Some((value_tag::I64, val.payload));
        }
    } else if val.tag == value_tag::F64 && to_tag == type_tag::F64 {
        return Some((value_tag::F64, val.payload));
    }
    convert_prim_rare(val, to_tag)
}

/// Whole-function predecoded flat bytecode plan.
pub(crate) struct Program {
    /// Strictly monotonic mapping `block_idx -> start_pc` into `code`.
    pub(crate) starts: Box<[u32]>,
    pub(crate) code: Box<[BcOp]>,
    /// Cold `(block_idx, instr_idx)` lookup parallel to `code` (never read on hot paths).
    pub(crate) locs: Box<[(u16, u16)]>,
    /// Per-call-site cached callee plan (`null` until first resolved hit).
    /// Safe because `PreparedPlan` pointers are heap-pinned for the engine lifetime.
    pub(crate) call_plans: Box<[AtomicPtr<PreparedPlan>]>,
    /// Per-`IrVCallSite` 4-slot 64-bit lock-free `ScalarIntLeaf` PIC (empty when no `VCall`s).
    pub(crate) vcall_leaf_pics: Box<[VCallLeafPic]>,
    /// Per-call-site inline `GuardedAppend` / `GuardedIndexGet` slot (parallel to `call_plans`).
    pub(crate) call_fasts: Box<[CallFastSlot]>,
    /// Minimum register file length guaranteed to cover every operand in `code`.
    pub(crate) min_regs: u16,
}

struct IrAnalysis {
    defs: Vec<u32>,
    uses: Vec<u32>,
    pinned: Vec<bool>,
}

impl IrAnalysis {
    fn build(
        ir: &IrFunction,
        blocks: &[IrBlock],
        insns: &[IrInsn],
    ) -> Option<Self> {
        if blocks.is_empty()
            || blocks.len() > usize::from(u16::MAX)
            || ir.max_reg > u32::from(u16::MAX)
        {
            return None;
        }
        let max_reg = ir.max_reg as usize;
        let mut defs = vec![0u32; max_reg];
        let mut uses = vec![0u32; max_reg];
        let mut pinned = vec![false; max_reg];

        if max_reg > 0 {
            pinned[0] = true;
        }
        let sret_extra = u32::from((ir.method_flags & IR_METHOD_FLAG_SRET) != 0);
        let pinned_params = ir.param_count.saturating_add(sret_extra) as usize;
        if pinned_params > max_reg && (ir.param_count > 0 || sret_extra > 0) {
            return None;
        }
        for slot in pinned.iter_mut().take(pinned_params.min(max_reg)) {
            *slot = true;
        }

        let exceptions = unsafe { ir.exceptions() };
        for row in exceptions {
            if row.catch_block != u32::MAX && (row.catch_block as usize) >= blocks.len() {
                return None;
            }
            let r = row.catch_reg as usize;
            if r >= max_reg {
                return None;
            }
            pinned[r] = true;
        }

        let call_sites = unsafe { ir.call_sites() };
        let vcall_sites = unsafe { ir.vcall_sites() };
        let aux_sites = unsafe { ir.aux_sites() };
        let strs = unsafe { ir.strs() };

        let mut mark_use = |r: u32| -> Option<()> {
            let idx = r as usize;
            if idx >= max_reg {
                return None;
            }
            uses[idx] = uses[idx].saturating_add(1);
            Some(())
        };

        for blk in blocks {
            if blk.insns_len > u32::from(u16::MAX) {
                return None;
            }
            let start = blk.insns_start as usize;
            let len = blk.insns_len as usize;
            let end = start.checked_add(len)?;
            let slice = insns.get(start..end)?;

            for insn in slice {
                if let Some(dst) = insn.written_reg() {
                    let d = dst as usize;
                    if d >= max_reg {
                        return None;
                    }
                    defs[d] = defs[d].saturating_add(1);
                }
                use IrInsn::*;
                match *insn {
                    ConstStr { .. }
                    | ConstI32 { .. }
                    | ConstI64 { .. }
                    | ConstF64 { .. }
                    | ConstBool { .. }
                    | ConstChar { .. }
                    | ConstNull { .. }
                    | DefaultOf { .. }
                    | MethodTypeArg { .. }
                    | LoadMethodWitness { .. }
                    | MethodStructAlloc { .. }
                    | MethodDefault { .. } => {}
                    LoadFn { site, .. }
                    | Typeof { site, .. }
                    | StaticGet { site, .. }
                    | StructAlloc { site, .. } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                    }
                    Copy { src, .. }
                    | ToStr { src, .. }
                    | Not { src, .. }
                    | Neg { src, .. }
                    | BitNot { src, .. }
                    | Convert { src, .. }
                    | PinPtr { src, .. } => mark_use(src)?,
                    UnpinPtr { view } => mark_use(view)?,
                    ArrayNew { size, site, .. } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                        mark_use(size)?;
                    }
                    ArrayLen { arr, .. } => mark_use(arr)?,
                    FieldGet { obj, name_idx, .. } | LoadFieldAddr { obj, name_idx, .. } => {
                        if (name_idx as usize) >= strs.len() {
                            return None;
                        }
                        mark_use(obj)?;
                    }
                    IsInstance { obj, site, .. } | AsCast { obj, site, .. } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                        mark_use(obj)?;
                    }
                    StaticSet { val, site, .. } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                        mark_use(val)?;
                    }
                    StructFieldGetPrim { base, site, .. } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                        mark_use(base)?;
                    }
                    LoadLocalAddr { slot, .. } => {
                        mark_use(slot)?;
                        pinned[slot as usize] = true;
                    }
                    StrConcat { a, b, .. }
                    | Add { a, b, .. }
                    | Sub { a, b, .. }
                    | Mul { a, b, .. }
                    | Div { a, b, .. }
                    | Rem { a, b, .. }
                    | And { a, b, .. }
                    | Or { a, b, .. }
                    | BitAnd { a, b, .. }
                    | BitOr { a, b, .. }
                    | BitXor { a, b, .. }
                    | Shl { a, b, .. }
                    | Shr { a, b, .. }
                    | Eq { a, b, .. }
                    | Ne { a, b, .. }
                    | Lt { a, b, .. }
                    | Le { a, b, .. }
                    | Gt { a, b, .. }
                    | Ge { a, b, .. } => {
                        mark_use(a)?;
                        mark_use(b)?;
                    }
                    ArrayGet { arr, idx, .. } | LoadElemAddr { arr, idx, .. } => {
                        mark_use(arr)?;
                        mark_use(idx)?;
                    }
                    FieldSet { obj, val, name_idx, .. } => {
                        if (name_idx as usize) >= strs.len() {
                            return None;
                        }
                        mark_use(obj)?;
                        mark_use(val)?;
                    }
                    StructCopy { dst, src, .. } | StructCopyDynamic { dst, src } => {
                        mark_use(dst)?;
                        mark_use(src)?;
                        pinned[dst as usize] = true;
                    }
                    StructFieldSetPrim { base, val, site } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                        mark_use(base)?;
                        mark_use(val)?;
                    }
                    ArraySet { arr, idx, val } => {
                        mark_use(arr)?;
                        mark_use(idx)?;
                        mark_use(val)?;
                    }
                    Call { site, .. } => {
                        let cs = call_sites.get(site as usize)?;
                        for &r in unsafe { cs.args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    VCall { obj, site, .. } => {
                        mark_use(obj)?;
                        let vs = vcall_sites.get(site as usize)?;
                        for &r in unsafe { vs.args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    Builtin { site, .. } => {
                        let IrAuxSite::Builtin { args, .. } = *aux_sites.get(site as usize)? else {
                            return None;
                        };
                        for &r in unsafe { args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    CallNative { site, .. } => {
                        let IrAuxSite::CallNative { args, .. } = *aux_sites.get(site as usize)?
                        else {
                            return None;
                        };
                        for &r in unsafe { args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    MkClos { site, .. } => {
                        let IrAuxSite::MkClos { captures, .. } = *aux_sites.get(site as usize)?
                        else {
                            return None;
                        };
                        for &r in unsafe { captures.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    CallIndirect { callee, site, .. } => {
                        mark_use(callee)?;
                        let IrAuxSite::CallIndirect { args, .. } = *aux_sites.get(site as usize)?
                        else {
                            return None;
                        };
                        for &r in unsafe { args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    ArrayNewLit { site, .. } => {
                        let IrAuxSite::ArrayNewLit { elems, .. } = *aux_sites.get(site as usize)?
                        else {
                            return None;
                        };
                        for &r in unsafe { elems.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    ObjNew { site, .. } => {
                        let IrAuxSite::ObjNew { args, .. } = *aux_sites.get(site as usize)? else {
                            return None;
                        };
                        for &r in unsafe { args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    CallNativeVtable { obj, site, .. } => {
                        mark_use(obj)?;
                        let IrAuxSite::CallNativeVtable { args, .. } =
                            *aux_sites.get(site as usize)?
                        else {
                            return None;
                        };
                        for &r in unsafe { args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                }
            }

            match blk.terminator {
                IrTerm::RetVoid => {}
                IrTerm::RetVal { reg } | IrTerm::Throw { reg, .. } => mark_use(reg)?,
                IrTerm::Br { target } => {
                    if target == u32::MAX || (target as usize) >= blocks.len() {
                        return None;
                    }
                }
                IrTerm::BrCond {
                    cond,
                    true_target,
                    false_target,
                } => {
                    mark_use(cond)?;
                    if true_target == u32::MAX
                        || false_target == u32::MAX
                        || (true_target as usize) >= blocks.len()
                        || (false_target as usize) >= blocks.len()
                    {
                        return None;
                    }
                }
            }
        }

        Some(Self { defs, uses, pinned })
    }
}

#[inline]
fn as_int_const(insn: &IrInsn) -> Option<(u32, i64)> {
    match *insn {
        IrInsn::ConstI32 { dst, val } => Some((dst, i64::from(val))),
        IrInsn::ConstI64 { dst, val } => Some((dst, val)),
        _ => None,
    }
}

#[inline]
fn may_suspend_or_call(insn: &IrInsn) -> bool {
    matches!(
        insn,
        IrInsn::Call { .. }
            | IrInsn::VCall { .. }
            | IrInsn::CallIndirect { .. }
            | IrInsn::Builtin { .. }
            | IrInsn::ObjNew { .. }
            | IrInsn::CallNative { .. }
            | IrInsn::CallNativeVtable { .. }
    )
}

#[inline]
fn pow2_shift(val: i64) -> Option<u8> {
    if val >= 2 && (val & (val - 1)) == 0 {
        let shift = val.trailing_zeros() as u8;
        (shift >= 1 && shift < 63).then_some(shift)
    } else {
        None
    }
}

#[inline(always)]
fn is_int_reg(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied().is_some_and(IrType::is_integer)
}

#[inline(always)]
fn encode_add_flags(types: &[IrType], a: u32, b: u32, imm_is_lhs: bool) -> u8 {
    u8::from(reg_is_u64(types, a))
        | (u8::from(reg_is_u64(types, b)) << 1)
        | if imm_is_lhs { ADD_FLAG_IMM_LHS } else { 0 }
}

const UNREACHABLE_DOM: usize = usize::MAX;

/// Cooper-Harvey-Kennedy immediate dominators for exception-free CFGs (`blocks[0]` entry).
fn compute_idom(blocks: &[IrBlock]) -> Vec<usize> {
    let nb = blocks.len();
    if nb == 0 {
        return Vec::new();
    }
    let mut succs: Vec<[usize; 2]> = vec![[UNREACHABLE_DOM; 2]; nb];
    let mut succ_lens: Vec<u8> = vec![0; nb];
    for (bi, block) in blocks.iter().enumerate() {
        match block.terminator {
            IrTerm::Br { target } => {
                let t = target as usize;
                if t < nb {
                    succs[bi][0] = t;
                    succ_lens[bi] = 1;
                }
            }
            IrTerm::BrCond {
                true_target,
                false_target,
                ..
            } => {
                let t = true_target as usize;
                let f = false_target as usize;
                let mut len = 0usize;
                if t < nb {
                    succs[bi][len] = t;
                    len += 1;
                }
                if f < nb && f != t {
                    succs[bi][len] = f;
                    len += 1;
                }
                succ_lens[bi] = len as u8;
            }
            IrTerm::RetVoid | IrTerm::RetVal { .. } | IrTerm::Throw { .. } => {}
        }
    }

    let mut visited = vec![false; nb];
    let mut postorder = Vec::with_capacity(nb);
    let mut stack: Vec<(usize, u8)> = vec![(0, 0)];
    visited[0] = true;
    while let Some((u, idx)) = stack.last_mut() {
        let u_val = *u;
        if *idx < succ_lens[u_val] {
            let v = succs[u_val][*idx as usize];
            *idx += 1;
            if !visited[v] {
                visited[v] = true;
                stack.push((v, 0));
            }
        } else {
            postorder.push(u_val);
            stack.pop();
        }
    }
    postorder.reverse();

    let mut rpo_num = vec![UNREACHABLE_DOM; nb];
    for (pos, &b) in postorder.iter().enumerate() {
        rpo_num[b] = pos;
    }

    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for u in 0..nb {
        if rpo_num[u] == UNREACHABLE_DOM {
            continue;
        }
        for i in 0..(succ_lens[u] as usize) {
            preds[succs[u][i]].push(u);
        }
    }

    let mut idom = vec![UNREACHABLE_DOM; nb];
    idom[0] = 0;

    let intersect = |mut b1: usize, mut b2: usize, idom: &[usize], rpo: &[usize]| -> usize {
        while b1 != b2 {
            while rpo[b1] > rpo[b2] {
                b1 = idom[b1];
            }
            while rpo[b2] > rpo[b1] {
                b2 = idom[b2];
            }
        }
        b1
    };

    let mut changed = true;
    while changed {
        changed = false;
        for &b in postorder.iter().skip(1) {
            let mut new_idom = UNREACHABLE_DOM;
            for &p in &preds[b] {
                if idom[p] != UNREACHABLE_DOM {
                    new_idom = if new_idom == UNREACHABLE_DOM {
                        p
                    } else {
                        intersect(p, new_idom, &idom, &rpo_num)
                    };
                }
            }
            if new_idom != UNREACHABLE_DOM && idom[b] != new_idom {
                idom[b] = new_idom;
                changed = true;
            }
        }
    }
    idom
}

#[inline]
fn strictly_dominates(idom: &[usize], dom: usize, mut node: usize) -> bool {
    if dom == node {
        return false;
    }
    let limit = idom.len();
    let mut steps = 0usize;
    while steps <= limit {
        let parent = idom.get(node).copied().unwrap_or(UNREACHABLE_DOM);
        if parent == UNREACHABLE_DOM || parent == node {
            return false;
        }
        if parent == dom {
            return true;
        }
        node = parent;
        steps += 1;
    }
    false
}

enum TriangleAction {
    SetImm { dst: u32, imm: i32 },
    SetReg { dst: u32, src: u32 },
    AddReg { dst: u32, rhs: u32 },
}

fn match_triangle_arm(
    arm_body: &[IrInsn],
    types: &[IrType],
    analysis: &IrAnalysis,
    head_consts: &[Option<i64>],
) -> Option<TriangleAction> {
    let signed_int = |r: u32| is_int_reg(types, r) && !reg_is_u64(types, r);
    match *arm_body {
        [ref ins] => {
            if let Some((dst, val)) = as_int_const(ins) {
                if signed_int(dst) {
                    if let Ok(imm) = i32::try_from(val) {
                        return Some(TriangleAction::SetImm { dst, imm });
                    }
                }
            }
            match *ins {
                IrInsn::Copy { dst, src } if signed_int(dst) && signed_int(src) => {
                    if let Some(imm) = head_consts
                        .get(src as usize)
                        .copied()
                        .flatten()
                        .and_then(|v| i32::try_from(v).ok())
                    {
                        Some(TriangleAction::SetImm { dst, imm })
                    } else {
                        Some(TriangleAction::SetReg { dst, src })
                    }
                }
                IrInsn::Add { dst, a, b } if signed_int(dst) && signed_int(a) && signed_int(b) => {
                    if a == dst {
                        Some(TriangleAction::AddReg { dst, rhs: b })
                    } else if b == dst {
                        Some(TriangleAction::AddReg { dst, rhs: a })
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        [ref first, IrInsn::Copy { dst, src }] if signed_int(dst) => {
            let tmp_dead = !analysis.pinned[src as usize]
                && analysis.defs[src as usize] == 1
                && analysis.uses[src as usize] == 1;
            if !tmp_dead {
                return None;
            }
            if let Some((c_dst, val)) = as_int_const(first) {
                if c_dst == src {
                    if let Ok(imm) = i32::try_from(val) {
                        return Some(TriangleAction::SetImm { dst, imm });
                    }
                }
            }
            if let IrInsn::Add { dst: a_dst, a, b } = *first {
                if a_dst == src && signed_int(a) && signed_int(b) {
                    if a == dst {
                        return Some(TriangleAction::AddReg { dst, rhs: b });
                    } else if b == dst {
                        return Some(TriangleAction::AddReg { dst, rhs: a });
                    }
                }
            }
            None
        }
        _ => None,
    }
}

enum DiamondArm {
    CopyReg {
        dst: u32,
        src: u32,
    },
    /// Compute `scratch = src + imm` via `BcOp::AddImm`, then conditionally select into `dst`.
    /// `scratch` is an arm-local dead temp/const register (or `None` to borrow the dead `Cmp` dst).
    AddImm {
        dst: u32,
        src: u32,
        imm: i32,
        scratch: Option<u32>,
        add_ii: u16,
    },
    /// Materialize `scratch = imm` via `BcOp::ConstI64`, then conditionally select into `dst`.
    SetImm {
        dst: u32,
        imm: i64,
        scratch: Option<u32>,
    },
}

impl DiamondArm {
    fn dst(&self) -> u32 {
        match *self {
            Self::CopyReg { dst, .. } | Self::AddImm { dst, .. } | Self::SetImm { dst, .. } => dst,
        }
    }

    fn src_reg(&self) -> Option<u32> {
        match *self {
            Self::CopyReg { src, .. } | Self::AddImm { src, .. } => Some(src),
            Self::SetImm { .. } => None,
        }
    }
}

/// True when `ins` unconditionally produces an `I64` runtime value (or traps
/// before reaching any subsequent instruction) for a signed integer register.
fn is_guaranteed_i64_def(ins: &IrInsn, types: &[IrType]) -> bool {
    match *ins {
        IrInsn::ConstI32 { dst, .. }
        | IrInsn::ConstI64 { dst, .. }
        | IrInsn::Add { dst, .. }
        | IrInsn::Sub { dst, .. }
        | IrInsn::Mul { dst, .. }
        | IrInsn::Div { dst, .. }
        | IrInsn::Rem { dst, .. }
        | IrInsn::BitAnd { dst, .. }
        | IrInsn::BitOr { dst, .. }
        | IrInsn::BitXor { dst, .. }
        | IrInsn::Shl { dst, .. }
        | IrInsn::Shr { dst, .. }
        | IrInsn::Neg { dst, .. }
        | IrInsn::BitNot { dst, .. }
        | IrInsn::ArrayLen { dst, .. } => is_int_reg(types, dst) && !reg_is_u64(types, dst),
        _ => false,
    }
}

/// True when `reg` is guaranteed to hold an initialized `value_tag::I64` at the
/// tail of `b_idx` so speculative `BcOp::AddImm` cannot introduce a spurious
/// type/null error on an untaken diamond arm.
fn is_definitely_i64_at(
    reg: u32,
    b_idx: usize,
    body_prefix: &[IrInsn],
    ir: &IrFunction,
    blocks: &[IrBlock],
    insns: &[IrInsn],
    types: &[IrType],
    idom: &[usize],
) -> bool {
    if !is_int_reg(types, reg) || reg_is_u64(types, reg) {
        return false;
    }
    // Fast case: last write to `reg` in the branch block itself produces I64.
    for ins in body_prefix.iter().rev() {
        if ins.written_reg() == Some(reg) {
            return is_guaranteed_i64_def(ins, types);
        }
    }
    // Otherwise require `reg` not to be a caller-supplied param, have at least
    // one definition strictly dominating `b_idx`, and every definition produce I64.
    if reg < ir.param_count || idom.is_empty() {
        return false;
    }
    let mut has_dom_def = false;
    for (bi, blk) in blocks.iter().enumerate() {
        let s = blk.insns_start as usize;
        let e = s + blk.insns_len as usize;
        for ins in &insns[s..e] {
            if ins.written_reg() == Some(reg) {
                if !is_guaranteed_i64_def(ins, types) {
                    return false;
                }
                if strictly_dominates(idom, bi, b_idx) {
                    has_dom_def = true;
                }
            }
        }
    }
    has_dom_def
}

/// Match a pure single-predecessor diamond arm writing one signed integer register
/// (`Copy`, `ConstI32/I64`, or `src +/- imm32` with optional arm-local const/temp).
fn match_diamond_arm(
    arm_body: &[IrInsn],
    types: &[IrType],
    analysis: &IrAnalysis,
    head_consts: &[Option<i64>],
) -> Option<DiamondArm> {
    let signed_int = |r: u32| is_int_reg(types, r) && !reg_is_u64(types, r);
    let is_local_dead = |r: u32| {
        !analysis.pinned[r as usize]
            && analysis.defs[r as usize] == 1
            && analysis.uses[r as usize] == 1
    };
    let match_add_sub = |ins: &IrInsn,
                         ii: u16,
                         local_const: Option<(u32, i64)>,
                         explicit_scratch: Option<u32>,
                         final_dst: Option<u32>|
     -> Option<DiamondArm> {
        let lookup_const = |r: u32| -> Option<i64> {
            if let Some((cr, cv)) = local_const {
                if cr == r {
                    return Some(cv);
                }
            }
            head_consts.get(r as usize).copied().flatten()
        };
        match *ins {
            IrInsn::Add { dst, a, b } if signed_int(dst) && signed_int(a) && signed_int(b) => {
                let target_dst = final_dst.unwrap_or(dst);
                if let Some(imm) = lookup_const(b).and_then(|v| i32::try_from(v).ok()) {
                    let scratch = explicit_scratch.or(local_const.filter(|&(cr, _)| cr == b).map(|(cr, _)| cr));
                    return Some(DiamondArm::AddImm {
                        dst: target_dst,
                        src: a,
                        imm,
                        scratch,
                        add_ii: ii,
                    });
                }
                if let Some(imm) = lookup_const(a).and_then(|v| i32::try_from(v).ok()) {
                    let scratch = explicit_scratch.or(local_const.filter(|&(cr, _)| cr == a).map(|(cr, _)| cr));
                    return Some(DiamondArm::AddImm {
                        dst: target_dst,
                        src: b,
                        imm,
                        scratch,
                        add_ii: ii,
                    });
                }
                None
            }
            IrInsn::Sub { dst, a, b } if signed_int(dst) && signed_int(a) && signed_int(b) => {
                let target_dst = final_dst.unwrap_or(dst);
                let imm = lookup_const(b)
                    .and_then(|v| v.checked_neg())
                    .and_then(|v| i32::try_from(v).ok())?;
                let scratch = explicit_scratch.or(local_const.filter(|&(cr, _)| cr == b).map(|(cr, _)| cr));
                Some(DiamondArm::AddImm {
                    dst: target_dst,
                    src: a,
                    imm,
                    scratch,
                    add_ii: ii,
                })
            }
            _ => None,
        }
    };

    match *arm_body {
        [ref ins] => {
            if let Some((dst, val)) = as_int_const(ins) {
                if signed_int(dst) {
                    return Some(DiamondArm::SetImm {
                        dst,
                        imm: val,
                        scratch: None,
                    });
                }
            }
            if let IrInsn::Copy { dst, src } = *ins {
                if signed_int(dst) && signed_int(src) {
                    return Some(DiamondArm::CopyReg { dst, src });
                }
            }
            match_add_sub(ins, 0, None, None, None)
        }
        [ref first, IrInsn::Copy { dst, src }] if signed_int(dst) => {
            if !is_local_dead(src) {
                return None;
            }
            if let Some((c_dst, val)) = as_int_const(first) {
                if c_dst == src {
                    return Some(DiamondArm::SetImm {
                        dst,
                        imm: val,
                        scratch: Some(src),
                    });
                }
            }
            if let Some(op_dst) = first.written_reg() {
                if op_dst == src {
                    return match_add_sub(first, 0, None, Some(src), Some(dst));
                }
            }
            None
        }
        [ref c_ins, ref op_ins] => {
            let (c_reg, c_val) = as_int_const(c_ins)?;
            if !is_local_dead(c_reg) {
                return None;
            }
            match_add_sub(op_ins, 1, Some((c_reg, c_val)), None, None)
        }
        [ref c_ins, ref op_ins, IrInsn::Copy { dst, src }] if signed_int(dst) => {
            let (c_reg, c_val) = as_int_const(c_ins)?;
            if !is_local_dead(c_reg) || !is_local_dead(src) || c_reg == src {
                return None;
            }
            if op_ins.written_reg() == Some(src) {
                return match_add_sub(op_ins, 1, Some((c_reg, c_val)), Some(src), Some(dst));
            }
            None
        }
        _ => None,
    }
}

impl Program {
    pub(crate) fn prepare(ir: &IrFunction, tails: &[Option<SuperInsn>]) -> Option<Box<Self>> {
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let types = unsafe { ir.reg_types() };
        let strs = unsafe { ir.strs() };
        let vcall_sites = unsafe { ir.vcall_sites() };
        let call_sites = unsafe { ir.call_sites() };
        if blocks.len() != tails.len() {
            return None;
        }

        let analysis = IrAnalysis::build(ir, blocks, insns)?;
        let max_reg = ir.max_reg as usize;

        let cap = insns.len() + blocks.len();
        let mut starts = Vec::with_capacity(blocks.len());
        let mut code = Vec::with_capacity(cap);
        let mut locs = Vec::with_capacity(cap);
        let mut dead_code = Vec::with_capacity(cap);

        // Single-def unpinned integer constants whose defining block strictly dominates
        // a target block (only enabled when `exceptions_len == 0` so no in-function catch
        // block can be entered from a partially executed defining block).
        let idom: Vec<usize> = if ir.exceptions_len == 0 && blocks.len() > 1 {
            compute_idom(blocks)
        } else {
            Vec::new()
        };
        let mut pred_count: Vec<u32> = vec![0; blocks.len()];
        if ir.exceptions_len == 0 && blocks.len() > 2 {
            for blk in blocks {
                match blk.terminator {
                    IrTerm::Br { target } => {
                        if let Some(c) = pred_count.get_mut(target as usize) {
                            *c += 1;
                        }
                    }
                    IrTerm::BrCond {
                        true_target,
                        false_target,
                        ..
                    } => {
                        if let Some(c) = pred_count.get_mut(true_target as usize) {
                            *c += 1;
                        }
                        if let Some(c) = pred_count.get_mut(false_target as usize) {
                            *c += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut skipped_blocks: Vec<bool> = vec![false; blocks.len()];
        let mut dom_consts: Vec<(usize, usize, i64)> = Vec::new();
        if !idom.is_empty() {
            for (bi, blk) in blocks.iter().enumerate() {
                if idom[bi] == UNREACHABLE_DOM {
                    continue;
                }
                let start = blk.insns_start as usize;
                let end = start + blk.insns_len as usize;
                for insn in &insns[start..end] {
                    if let Some((c_reg, c_val)) = as_int_const(insn) {
                        let r = c_reg as usize;
                        if !analysis.pinned[r] && analysis.defs[r] == 1 {
                            dom_consts.push((bi, r, c_val));
                        }
                    }
                }
            }
        }
        let mut block_consts: Vec<Option<i64>> = vec![None; max_reg];
        // Intra-block slot index of an unpinned single-def single-use `ConstI64` emitted in
        // the current block without an intervening call/suspend point. Marked dead ONLY at the
        // exact moment a consumer instruction actually embeds that register as an immediate.
        let mut elidable_slot: Vec<Option<usize>> = vec![None; max_reg];

        let mut u16_pc_targets: Vec<(usize, usize)> = Vec::new();
        let mut fused_call_tails: Vec<(usize, u8, u16)> = Vec::new();
        let mut any_dead = false;

        macro_rules! push_op {
            ($op:expr, $loc:expr) => {{
                code.push($op);
                locs.push($loc);
                dead_code.push(false);
            }};
        }

        macro_rules! mark_absorbed {
            ($reg:expr) => {{
                if let Some(slot_idx) = elidable_slot[$reg as usize].take() {
                    dead_code[slot_idx] = true;
                    any_dead = true;
                }
            }};
        }

        for (b_idx, (blk, tail)) in blocks.iter().zip(tails).enumerate() {
            let block_code_start = code.len();
            starts.push(u32::try_from(block_code_start).ok()?);
            if skipped_blocks[b_idx] {
                continue;
            }

            block_consts.fill(None);
            if !dom_consts.is_empty() && idom[b_idx] != UNREACHABLE_DOM {
                for &(def_blk, r, val) in &dom_consts {
                    if strictly_dominates(&idom, def_blk, b_idx) {
                        block_consts[r] = Some(val);
                    }
                }
            }
            elidable_slot.fill(None);

            let b_start = blk.insns_start as usize;
            let b_len = blk.insns_len as usize;
            let body = &insns[b_start..b_start + b_len];
            let b_u16 = b_idx as u16;

            let has_cmp_tail = b_len > 0
                && match *tail {
                    Some(SuperInsn::CmpBr { dst, typed, .. }) => {
                        typed || (!analysis.pinned[dst as usize] && analysis.uses[dst as usize] == 1)
                    }
                    _ => false,
                };
            let add_cmp_candidate = if has_cmp_tail && b_len >= 2 {
                match *tail {
                    Some(SuperInsn::CmpBr {
                        a,
                        b,
                        dst,
                        typed: true,
                        ..
                    }) if !analysis.pinned[dst as usize]
                        && analysis.uses[dst as usize] == 1
                        && a != b
                        && is_int_reg(types, a)
                        && is_int_reg(types, b)
                        && !reg_is_u64(types, a)
                        && !reg_is_u64(types, b) =>
                    {
                        match body[b_len - 2] {
                            IrInsn::Add {
                                dst: ad,
                                a: aa,
                                b: ab,
                            } if is_int_reg(types, ad)
                                && is_int_reg(types, aa)
                                && is_int_reg(types, ab)
                                && (ad == a || ad == b) =>
                            {
                                let step_reg = if ad == aa && ad != ab {
                                    Some(ab)
                                } else if ad == ab && ad != aa {
                                    Some(aa)
                                } else {
                                    None
                                };
                                step_reg
                                    .filter(|&sr| sr != a && sr != b && !reg_is_u64(types, sr))
                                    .map(|sr| (ad, sr, false))
                            }
                            IrInsn::Sub {
                                dst: sd,
                                a: sa,
                                b: sb,
                            } if is_int_reg(types, sd)
                                && is_int_reg(types, sa)
                                && is_int_reg(types, sb)
                                && sd == sa
                                && sd != sb
                                && (sd == a || sd == b)
                                && sb != a
                                && sb != b
                                && !reg_is_u64(types, sb) =>
                            {
                                Some((sd, sb, true))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                }
            } else {
                None
            };
            let array_cmp_candidate = if has_cmp_tail && add_cmp_candidate.is_none() && b_len >= 2 {
                match *tail {
                    Some(SuperInsn::CmpBr {
                        a,
                        b,
                        dst,
                        typed: true,
                        unsigned: false,
                        ..
                    }) if !analysis.pinned[dst as usize]
                        && analysis.uses[dst as usize] == 1
                        && a != b
                        && is_int_reg(types, a)
                        && is_int_reg(types, b)
                        && !reg_is_u64(types, a)
                        && !reg_is_u64(types, b) =>
                    {
                        match body[b_len - 2] {
                            IrInsn::ArrayGet {
                                dst: t,
                                arr,
                                idx,
                                erased: 0,
                            } if types.get(t as usize).copied() == Some(IrType::I32)
                                && !analysis.pinned[t as usize]
                                && analysis.defs[t as usize] == 1
                                && analysis.uses[t as usize] == 1
                                && (t == a || t == b) =>
                            {
                                Some((t, arr, idx))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                }
            } else {
                None
            };
            let has_backedge_br = matches!(
                blk.terminator,
                IrTerm::Br { target } if (target as usize) <= b_idx
            );
            // Fuse trailing integer `Add` or `Sub` with a back-edge `Br`.
            let has_arith_backedge_tail = has_backedge_br
                && b_len > 0
                && matches!(
                    body[b_len - 1],
                    IrInsn::Add { a, b, .. } | IrInsn::Sub { a, b, .. }
                        if is_int_reg(types, a) && is_int_reg(types, b)
                );

            let body_end = if add_cmp_candidate.is_some() || array_cmp_candidate.is_some() {
                b_len - 2
            } else if has_cmp_tail || has_arith_backedge_tail {
                b_len - 1
            } else {
                b_len
            };

            let mut ii = 0usize;
            while ii < body_end {
                let insn = &body[ii];
                if let Some((c_reg, c_val)) = as_int_const(insn) {
                    let c_idx = c_reg as usize;
                    let slot_idx = code.len();
                    push_op!(
                        BcOp::ConstI64 {
                            dst: c_reg as u16,
                            val: c_val,
                        },
                        (b_u16, ii as u16)
                    );
                    if !analysis.pinned[c_idx] {
                        block_consts[c_idx] = Some(c_val);
                        if analysis.defs[c_idx] == 1 && analysis.uses[c_idx] == 1 {
                            elidable_slot[c_idx] = Some(slot_idx);
                        } else {
                            elidable_slot[c_idx] = None;
                        }
                    } else {
                        block_consts[c_idx] = None;
                        elidable_slot[c_idx] = None;
                    }
                    ii += 1;
                    continue;
                }

                // Fuse adjacent `t = i32_arr[idx]; dst = acc + t` when `t` has a single dead use.
                if ii + 1 < body_end {
                    if let IrInsn::ArrayGet {
                        dst: t,
                        arr,
                        idx,
                        erased: 0,
                    } = *insn
                    {
                        if types.get(t as usize).copied() == Some(IrType::I32)
                            && !analysis.pinned[t as usize]
                            && analysis.defs[t as usize] == 1
                            && analysis.uses[t as usize] == 1
                        {
                            if let IrInsn::Add { dst: d, a, b } = body[ii + 1] {
                                if is_int_reg(types, d)
                                    && is_int_reg(types, a)
                                    && is_int_reg(types, b)
                                    && !reg_is_u64(types, a)
                                    && !reg_is_u64(types, b)
                                {
                                    let acc = if a == t && b != t {
                                        Some(b)
                                    } else if b == t && a != t {
                                        Some(a)
                                    } else {
                                        None
                                    };
                                    if let Some(acc) = acc {
                                        block_consts[t as usize] = None;
                                        elidable_slot[t as usize] = None;
                                        block_consts[d as usize] = None;
                                        elidable_slot[d as usize] = None;
                                        push_op!(
                                            BcOp::ArrayGetI32AddI64 {
                                                dst: d as u16,
                                                acc: acc as u16,
                                                arr: arr as u16,
                                                idx: idx as u16,
                                            },
                                            (b_u16, ii as u16)
                                        );
                                        ii += 2;
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                    // Fuse 2-arg CallFastSlot-eligible `Call` with trailing `Convert` and/or
                    // integer `Add` when intermediate temps are single-def, single-use, unpinned.
                    if let IrInsn::Call { dst: call_dst, site } = *insn {
                        if call_dst < ir.max_reg
                            && !analysis.pinned[call_dst as usize]
                            && analysis.defs[call_dst as usize] == 1
                            && analysis.uses[call_dst as usize] == 1
                        {
                            if let (Ok(call_dst_u16), Ok(site_u16)) =
                                (u16::try_from(call_dst), u16::try_from(site))
                            {
                                let eligible = call_sites.get(site as usize).is_some_and(|cs| {
                                    cs.has_forwarded_mta == 0
                                        && cs.mta.len == 0
                                        && cs.str_intrinsic == IrStrIntrinsic::None
                                        && cs.direct_reader.entry.is_null()
                                        && cs.args.len == 2
                                        && !cs.args.ptr.is_null()
                                        && {
                                            let args = unsafe { cs.args.as_slice() };
                                            args[0] < ir.max_reg
                                                && args[1] < ir.max_reg
                                                && args[0] < u32::from(CALL_FAST_INELIGIBLE)
                                                && args[1] < u32::from(CALL_FAST_INELIGIBLE)
                                        }
                                });
                                if eligible {
                                    // Pattern A: `call_dst = Call; cv_dst = Convert(call_dst, to_tag)`
                                    // optionally followed by `add_dst = Add(acc, cv_dst)`.
                                    if let IrInsn::Convert {
                                        dst: cv_dst,
                                        src,
                                        to_tag,
                                    } = body[ii + 1]
                                    {
                                        if src == call_dst
                                            && cv_dst < ir.max_reg
                                            && matches!(
                                                types.get(call_dst as usize),
                                                Some(IrType::Unknown)
                                            )
                                            && is_fast_convert_prim_tag(to_tag)
                                        {
                                            if let Ok(cv_dst_u16) = u16::try_from(cv_dst) {
                                                let mut add_pair: Option<(u16, u16)> = None;
                                                if ii + 2 < body_end
                                                    && matches!(to_tag, type_tag::I32 | type_tag::I64)
                                                    && !analysis.pinned[cv_dst as usize]
                                                    && analysis.defs[cv_dst as usize] == 1
                                                    && analysis.uses[cv_dst as usize] == 1
                                                {
                                                    if let IrInsn::Add { dst: d, a, b } =
                                                        body[ii + 2]
                                                    {
                                                        if d < ir.max_reg
                                                            && is_int_reg(types, d)
                                                            && is_int_reg(types, a)
                                                            && is_int_reg(types, b)
                                                            && !reg_is_u64(types, a)
                                                            && !reg_is_u64(types, b)
                                                        {
                                                            let acc = if a == cv_dst && b != cv_dst
                                                            {
                                                                Some(b)
                                                            } else if b == cv_dst && a != cv_dst {
                                                                Some(a)
                                                            } else {
                                                                None
                                                            };
                                                            if let Some(acc) = acc {
                                                                if acc != call_dst {
                                                                    if let (Ok(acc_u16), Ok(d_u16)) =
                                                                        (u16::try_from(acc), u16::try_from(d))
                                                                    {
                                                                        add_pair = Some((acc_u16, d_u16));
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                elidable_slot.fill(None);
                                                block_consts[call_dst as usize] = None;
                                                block_consts[cv_dst as usize] = None;
                                                let (op_dst, tail_flags, tail_dst, advance) =
                                                    if let Some((acc_u16, d_u16)) = add_pair {
                                                        block_consts[usize::from(d_u16)] = None;
                                                        (
                                                            acc_u16,
                                                            CALL_FAST_HAS_ADD | to_tag,
                                                            d_u16,
                                                            3,
                                                        )
                                                    } else {
                                                        (call_dst_u16, to_tag, cv_dst_u16, 2)
                                                    };
                                                fused_call_tails.push((
                                                    site as usize,
                                                    tail_flags,
                                                    tail_dst,
                                                ));
                                                push_op!(
                                                    BcOp::Call {
                                                        dst: op_dst,
                                                        site: site_u16,
                                                        block: b_u16,
                                                        ii: ii as u16,
                                                    },
                                                    (b_u16, ii as u16)
                                                );
                                                ii += advance;
                                                continue;
                                            }
                                        }
                                    }
                                    // Pattern B: `call_dst = Call; add_dst = Add(acc, call_dst)`.
                                    if let IrInsn::Add { dst: d, a, b } = body[ii + 1] {
                                        let acc = if a == call_dst && b != call_dst {
                                            Some(b)
                                        } else if b == call_dst && a != call_dst {
                                            Some(a)
                                        } else {
                                            None
                                        };
                                        if let Some(acc) = acc {
                                            let call_dst_ok = is_int_reg(types, call_dst)
                                                || matches!(
                                                    types.get(call_dst as usize),
                                                    Some(IrType::Unknown)
                                                );
                                            if d < ir.max_reg
                                                && call_dst_ok
                                                && is_int_reg(types, d)
                                                && is_int_reg(types, acc)
                                                && !reg_is_u64(types, a)
                                                && !reg_is_u64(types, b)
                                            {
                                                if let (Ok(acc_u16), Ok(d_u16)) =
                                                    (u16::try_from(acc), u16::try_from(d))
                                                {
                                                    elidable_slot.fill(None);
                                                    block_consts[call_dst as usize] = None;
                                                    block_consts[d as usize] = None;
                                                    fused_call_tails.push((
                                                        site as usize,
                                                        CALL_FAST_HAS_ADD,
                                                        d_u16,
                                                    ));
                                                    push_op!(
                                                        BcOp::Call {
                                                            dst: acc_u16,
                                                            site: site_u16,
                                                            block: b_u16,
                                                            ii: ii as u16,
                                                        },
                                                        (b_u16, ii as u16)
                                                    );
                                                    ii += 2;
                                                    continue;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                let (op, absorbed) = lower_body_insn(
                    insn,
                    types,
                    strs,
                    &block_consts,
                    b_u16,
                    ii as u16,
                    (b_start + ii) as u32,
                );
                if let Some(abs_reg) = absorbed {
                    mark_absorbed!(abs_reg);
                }
                if may_suspend_or_call(insn) {
                    elidable_slot.fill(None);
                }
                if let Some(w) = insn.written_reg() {
                    block_consts[w as usize] = None;
                    elidable_slot[w as usize] = None;
                }
                push_op!(op, (b_u16, ii as u16));
                ii += 1;
            }

            // Emit fused tail or terminator (temporarily encoding block indices in `*_pc`).
            if has_cmp_tail {
                let Some(SuperInsn::CmpBr {
                    op,
                    a,
                    b,
                    dst,
                    t_blk,
                    f_blk,
                    typed,
                    unsigned,
                }) = *tail
                else {
                    unreachable!()
                };
                let last_ii = (b_len - 1) as u16;
                let dst_dead = !analysis.pinned[dst as usize] && analysis.uses[dst as usize] == 1;
                let base_flags = (if unsigned { CMP_UNSIGNED } else { 0 })
                    | (if t_blk <= b_idx { CMP_YES_BACKEDGE } else { 0 })
                    | (if f_blk <= b_idx { CMP_NO_BACKEDGE } else { 0 });

                let mut fused_tail = false;
                if let Some((idx_reg, step_reg, is_sub)) = add_cmp_candidate {
                    let step_imm = block_consts[step_reg as usize].and_then(|v| {
                        let signed = if is_sub { v.checked_neg()? } else { v };
                        i16::try_from(signed).ok()
                    });
                    if let Some(step) = step_imm {
                        mark_absorbed!(step_reg);
                        let (eff_op, bound) = if idx_reg == a {
                            (op, b)
                        } else {
                            (flip_cmp_op(op), a)
                        };
                        block_consts[idx_reg as usize] = None;
                        elidable_slot[idx_reg as usize] = None;
                        push_op!(
                            BcOp::AddImmCmpJumpI64 {
                                op_flags: encode_cmp_op(eff_op) | base_flags,
                                idx: idx_reg as u16,
                                step,
                                bound: bound as u16,
                                yes_pc: t_blk as u16,
                                no_pc: f_blk as u16,
                            },
                            (b_u16, (b_len - 2) as u16)
                        );
                        u16_pc_targets.push((t_blk, f_blk));
                        fused_tail = true;
                    } else {
                        let ii = b_len - 2;
                        let insn = &body[ii];
                        let (body_op, absorbed) = lower_body_insn(
                            insn,
                            types,
                            strs,
                            &block_consts,
                            b_u16,
                            ii as u16,
                            (b_start + ii) as u32,
                        );
                        if let Some(abs_reg) = absorbed {
                            mark_absorbed!(abs_reg);
                        }
                        if let Some(w) = insn.written_reg() {
                            block_consts[w as usize] = None;
                            elidable_slot[w as usize] = None;
                        }
                        push_op!(body_op, (b_u16, ii as u16));
                    }
                } else if typed
                    && dst_dead
                    && ir.exceptions_len == 0
                    && (base_flags & (CMP_YES_BACKEDGE | CMP_NO_BACKEDGE)) == 0
                    && ((t_blk == b_idx + 1 && f_blk == b_idx + 2)
                        || (f_blk == b_idx + 1 && t_blk == b_idx + 2))
                    && pred_count[t_blk] == 1
                    && pred_count[f_blk] == 1
                {
                    let diamond_join = match (blocks[t_blk].terminator, blocks[f_blk].terminator) {
                        (IrTerm::Br { target: jt }, IrTerm::Br { target: jf })
                            if jt == jf
                                && (jt as usize) < blocks.len()
                                && (jt as usize) != t_blk
                                && (jt as usize) != f_blk =>
                        {
                            Some(jt as usize)
                        }
                        _ => None,
                    };
                    let mut emitted_diamond = false;
                    if let Some(join) = diamond_join {
                        let t_start = blocks[t_blk].insns_start as usize;
                        let t_end = t_start + blocks[t_blk].insns_len as usize;
                        let f_start = blocks[f_blk].insns_start as usize;
                        let f_end = f_start + blocks[f_blk].insns_len as usize;
                        if let (Some(t_arm), Some(f_arm)) = (
                            match_diamond_arm(
                                &insns[t_start..t_end],
                                types,
                                &analysis,
                                &block_consts,
                            ),
                            match_diamond_arm(
                                &insns[f_start..f_end],
                                types,
                                &analysis,
                                &block_consts,
                            ),
                        ) {
                            let t_dst = t_arm.dst();
                            let f_dst = f_arm.dst();
                            let mut used_cmp_dst = false;
                            let mut alloc_scratch = |explicit: Option<u32>| -> Option<u32> {
                                if let Some(s) = explicit {
                                    Some(s)
                                } else if !used_cmp_dst {
                                    used_cmp_dst = true;
                                    Some(dst)
                                } else {
                                    None
                                }
                            };
                            let add_src_ok = |src: u32| {
                                is_definitely_i64_at(
                                    src,
                                    b_idx,
                                    &body[..b_len - 1],
                                    ir,
                                    blocks,
                                    insns,
                                    types,
                                    &idom,
                                )
                            };
                            let t_val = match t_arm {
                                DiamondArm::CopyReg { src, .. } => Some((src, None)),
                                DiamondArm::AddImm {
                                    src,
                                    imm,
                                    scratch,
                                    add_ii,
                                    ..
                                } if add_src_ok(src) => alloc_scratch(scratch)
                                    .map(|s| (s, Some((true, src, i64::from(imm), add_ii)))),
                                DiamondArm::AddImm { .. } => None,
                                DiamondArm::SetImm { imm, scratch, .. } => {
                                    alloc_scratch(scratch).map(|s| (s, Some((false, 0, imm, 0))))
                                }
                            };
                            let f_val = match f_arm {
                                DiamondArm::CopyReg { src, .. } => Some((src, None)),
                                DiamondArm::AddImm {
                                    src,
                                    imm,
                                    scratch,
                                    add_ii,
                                    ..
                                } if add_src_ok(src) => alloc_scratch(scratch)
                                    .map(|s| (s, Some((true, src, i64::from(imm), add_ii)))),
                                DiamondArm::AddImm { .. } => None,
                                DiamondArm::SetImm { imm, scratch, .. } => {
                                    alloc_scratch(scratch).map(|s| (s, Some((false, 0, imm, 0))))
                                }
                            };
                            if let (Some((t_vreg, t_pre)), Some((f_vreg, f_pre))) = (t_val, f_val) {
                                let t_scratch = t_pre.map(|_| t_vreg);
                                let f_scratch = f_pre.map(|_| f_vreg);
                                let scratch_ok = |s: u32| {
                                    s != a
                                        && s != b
                                        && s != t_dst
                                        && s != f_dst
                                        && Some(s) != t_arm.src_reg()
                                        && Some(s) != f_arm.src_reg()
                                };
                                let disjoint = t_dst != a
                                    && t_dst != b
                                    && f_dst != a
                                    && f_dst != b
                                    && t_dst != f_vreg
                                    && t_scratch.is_none_or(scratch_ok)
                                    && f_scratch.is_none_or(scratch_ok)
                                    && match (t_scratch, f_scratch) {
                                        (Some(st), Some(sf)) => st != sf,
                                        _ => true,
                                    };
                                if disjoint {
                                    if let Some((t_reg, arr, idx)) = array_cmp_candidate {
                                        block_consts[t_reg as usize] = None;
                                        elidable_slot[t_reg as usize] = None;
                                        push_op!(
                                            BcOp::ArrayGetI32 {
                                                dst: t_reg as u16,
                                                arr: arr as u16,
                                                idx: idx as u16,
                                            },
                                            (b_u16, (b_len - 2) as u16)
                                        );
                                    }
                                    for (arm_blk, vreg, pre) in
                                        [(t_blk, t_vreg, t_pre), (f_blk, f_vreg, f_pre)]
                                    {
                                        if let Some((is_add, src, imm, add_ii)) = pre {
                                            if is_add {
                                                push_op!(
                                                    BcOp::AddImm {
                                                        add_flags: 0,
                                                        dst: vreg as u16,
                                                        src: src as u16,
                                                        imm: imm as i32,
                                                    },
                                                    (arm_blk as u16, add_ii)
                                                );
                                            } else {
                                                push_op!(
                                                    BcOp::ConstI64 {
                                                        dst: vreg as u16,
                                                        val: imm,
                                                    },
                                                    (arm_blk as u16, 0)
                                                );
                                            }
                                        }
                                    }
                                    let cmp_unsigned = base_flags & CMP_UNSIGNED;
                                    push_op!(
                                        BcOp::SelectOpI64 {
                                            op_flags: encode_cmp_op(op)
                                                | cmp_unsigned
                                                | SELECT_MODE_REG,
                                            dst: t_dst as u16,
                                            a: a as u16,
                                            b: b as u16,
                                            cmp_imm: 0,
                                            val_imm: t_vreg as i32,
                                        },
                                        (b_u16, last_ii)
                                    );
                                    push_op!(
                                        BcOp::SelectOpI64 {
                                            op_flags: encode_cmp_op(invert_cmp_op(op))
                                                | cmp_unsigned
                                                | SELECT_MODE_REG,
                                            dst: f_dst as u16,
                                            a: a as u16,
                                            b: b as u16,
                                            cmp_imm: 0,
                                            val_imm: f_vreg as i32,
                                        },
                                        (b_u16, last_ii)
                                    );
                                    skipped_blocks[t_blk] = true;
                                    skipped_blocks[f_blk] = true;
                                    if join <= b_idx {
                                        push_op!(
                                            BcOp::Backedge {
                                                target_pc: join as u32,
                                            },
                                            (t_blk as u16, 0)
                                        );
                                    } else if join != b_idx + 3 {
                                        push_op!(
                                            BcOp::Jump {
                                                target_pc: join as u32,
                                            },
                                            (t_blk as u16, 0)
                                        );
                                    }
                                    emitted_diamond = true;
                                    fused_tail = true;
                                }
                            }
                        }
                    }
                    if !emitted_diamond {
                        if let Some((t_reg, arr, idx)) = array_cmp_candidate {
                            let (eff_op, other) = if t_reg == a {
                                (op, b)
                            } else {
                                (flip_cmp_op(op), a)
                            };
                            let other_imm = block_consts[other as usize]
                                .and_then(|v| i16::try_from(v).ok());
                            block_consts[t_reg as usize] = None;
                            elidable_slot[t_reg as usize] = None;
                            if let Some(imm) = other_imm {
                                mark_absorbed!(other);
                                push_op!(
                                    BcOp::ArrayGetI32CmpImmJump {
                                        op_flags: encode_cmp_op(eff_op) | base_flags,
                                        arr: arr as u16,
                                        idx: idx as u16,
                                        imm,
                                        yes_pc: t_blk as u16,
                                        no_pc: f_blk as u16,
                                    },
                                    (b_u16, (b_len - 2) as u16)
                                );
                            } else {
                                push_op!(
                                    BcOp::ArrayGetI32CmpJump {
                                        op_flags: encode_cmp_op(eff_op) | base_flags,
                                        arr: arr as u16,
                                        idx: idx as u16,
                                        other: other as u16,
                                        yes_pc: t_blk as u16,
                                        no_pc: f_blk as u16,
                                    },
                                    (b_u16, (b_len - 2) as u16)
                                );
                            }
                            u16_pc_targets.push((t_blk, f_blk));
                            fused_tail = true;
                        }
                    }
                } else if let Some((t_reg, arr, idx)) = array_cmp_candidate {
                    let (eff_op, other) = if t_reg == a {
                        (op, b)
                    } else {
                        (flip_cmp_op(op), a)
                    };
                    let other_imm = block_consts[other as usize]
                        .and_then(|v| i16::try_from(v).ok());
                    block_consts[t_reg as usize] = None;
                    elidable_slot[t_reg as usize] = None;
                    if let Some(imm) = other_imm {
                        mark_absorbed!(other);
                        push_op!(
                            BcOp::ArrayGetI32CmpImmJump {
                                op_flags: encode_cmp_op(eff_op) | base_flags,
                                arr: arr as u16,
                                idx: idx as u16,
                                imm,
                                yes_pc: t_blk as u16,
                                no_pc: f_blk as u16,
                            },
                            (b_u16, (b_len - 2) as u16)
                        );
                    } else {
                        push_op!(
                            BcOp::ArrayGetI32CmpJump {
                                op_flags: encode_cmp_op(eff_op) | base_flags,
                                arr: arr as u16,
                                idx: idx as u16,
                                other: other as u16,
                                yes_pc: t_blk as u16,
                                no_pc: f_blk as u16,
                            },
                            (b_u16, (b_len - 2) as u16)
                        );
                    }
                    u16_pc_targets.push((t_blk, f_blk));
                    fused_tail = true;
                }

                if fused_tail {
                    // Already emitted fused tail op.
                } else if !typed {
                    debug_assert!(dst_dead);
                    push_op!(
                        BcOp::CmpJumpAny {
                            op_flags: encode_cmp_op(op) | base_flags,
                            a: a as u16,
                            b: b as u16,
                            yes_pc: t_blk as u32,
                            no_pc: f_blk as u32,
                        },
                        (b_u16, last_ii)
                    );
                } else if dst_dead {
                    let mut emitted_triangle = false;
                    if ir.exceptions_len == 0
                        && (base_flags & (CMP_YES_BACKEDGE | CMP_NO_BACKEDGE)) == 0
                        && t_blk > b_idx
                        && f_blk > b_idx
                    {
                        let tri = if t_blk == b_idx + 1
                            && f_blk == b_idx + 2
                            && pred_count[t_blk] == 1
                        {
                            Some((t_blk, f_blk, op))
                        } else if f_blk == b_idx + 1 && t_blk == b_idx + 2 && pred_count[f_blk] == 1
                        {
                            Some((f_blk, t_blk, invert_cmp_op(op)))
                        } else {
                            None
                        };
                        if let Some((arm, join, eff_op)) = tri {
                            if matches!(blocks[arm].terminator, IrTerm::Br { target } if target as usize == join)
                            {
                                let a_start = blocks[arm].insns_start as usize;
                                let a_end = a_start + blocks[arm].insns_len as usize;
                                let arm_body = &insns[a_start..a_end];
                                let signed_cmp_pair = a != b
                                    && is_int_reg(types, a)
                                    && is_int_reg(types, b)
                                    && !reg_is_u64(types, a)
                                    && !reg_is_u64(types, b);
                                let b_imm32 = signed_cmp_pair
                                    .then(|| block_consts[b as usize])
                                    .flatten()
                                    .and_then(|v| i32::try_from(v).ok());
                                let a_imm32 = signed_cmp_pair
                                    .then(|| block_consts[a as usize])
                                    .flatten()
                                    .and_then(|v| i32::try_from(v).ok());
                                let cmp_unsigned = base_flags & CMP_UNSIGNED;
                                if let Some(action) =
                                    match_triangle_arm(arm_body, types, &analysis, &block_consts)
                                {
                                    match action {
                                        TriangleAction::SetImm {
                                            dst: td,
                                            imm: v_imm,
                                        } => {
                                            if let Some(c_imm) = b_imm32 {
                                                mark_absorbed!(b);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(eff_op)
                                                            | SELECT_MODE_IMM,
                                                        dst: td as u16,
                                                        a: a as u16,
                                                        b: td as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: v_imm,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            } else if let Some(c_imm) = a_imm32 {
                                                mark_absorbed!(a);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(flip_cmp_op(
                                                            eff_op
                                                        )) | CMP_IMM_SWAPPED
                                                            | SELECT_MODE_IMM,
                                                        dst: td as u16,
                                                        a: b as u16,
                                                        b: td as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: v_imm,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            }
                                        }
                                        TriangleAction::SetReg { dst: td, src: val } => {
                                            push_op!(
                                                BcOp::SelectOpI64 {
                                                    op_flags: encode_cmp_op(eff_op)
                                                        | cmp_unsigned
                                                        | SELECT_MODE_REG,
                                                    dst: td as u16,
                                                    a: a as u16,
                                                    b: b as u16,
                                                    cmp_imm: 0,
                                                    val_imm: val as i32,
                                                },
                                                (b_u16, last_ii)
                                            );
                                            skipped_blocks[arm] = true;
                                            emitted_triangle = true;
                                        }
                                        TriangleAction::AddReg { dst: td, rhs } => {
                                            if let Some(c_imm) = b_imm32 {
                                                mark_absorbed!(b);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(eff_op)
                                                            | SELECT_MODE_ADD,
                                                        dst: td as u16,
                                                        a: a as u16,
                                                        b: rhs as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: 0,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            } else if let Some(c_imm) = a_imm32 {
                                                mark_absorbed!(a);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(flip_cmp_op(
                                                            eff_op
                                                        )) | CMP_IMM_SWAPPED
                                                            | SELECT_MODE_ADD,
                                                        dst: td as u16,
                                                        a: b as u16,
                                                        b: rhs as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: 0,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if !emitted_triangle {
                        let b_imm = (a != b && is_int_reg(types, a) && is_int_reg(types, b))
                            .then(|| block_consts[b as usize])
                            .flatten()
                            .and_then(|v| i16::try_from(v).ok());
                        let a_imm = (a != b && is_int_reg(types, a) && is_int_reg(types, b))
                            .then(|| block_consts[a as usize])
                            .flatten()
                            .and_then(|v| i16::try_from(v).ok());

                        if let Some(imm) = b_imm {
                            mark_absorbed!(b);
                            push_op!(
                                BcOp::CmpImmJumpI64 {
                                    op_flags: encode_cmp_op(op) | base_flags,
                                    src: a as u16,
                                    imm,
                                    yes_pc: t_blk as u32,
                                    no_pc: f_blk as u32,
                                },
                                (b_u16, last_ii)
                            );
                        } else if let Some(imm) = a_imm {
                            mark_absorbed!(a);
                            push_op!(
                                BcOp::CmpImmJumpI64 {
                                    op_flags: encode_cmp_op(flip_cmp_op(op))
                                        | base_flags
                                        | CMP_IMM_SWAPPED,
                                    src: b as u16,
                                    imm,
                                    yes_pc: t_blk as u32,
                                    no_pc: f_blk as u32,
                                },
                                (b_u16, last_ii)
                            );
                        } else {
                            push_op!(
                                BcOp::CmpJumpI64 {
                                    op_flags: encode_cmp_op(op) | base_flags,
                                    a: a as u16,
                                    b: b as u16,
                                    yes_pc: t_blk as u32,
                                    no_pc: f_blk as u32,
                                },
                                (b_u16, last_ii)
                            );
                        }
                    }
                } else {
                    block_consts[dst as usize] = None;
                    elidable_slot[dst as usize] = None;
                    push_op!(
                        BcOp::CmpSetJumpI64 {
                            op_flags: encode_cmp_op(op) | base_flags,
                            dst: dst as u16,
                            a: a as u16,
                            b: b as u16,
                            yes_pc: t_blk as u16,
                            no_pc: f_blk as u16,
                        },
                        (b_u16, last_ii)
                    );
                    u16_pc_targets.push((t_blk, f_blk));
                }
            } else if has_arith_backedge_tail {
                let IrTerm::Br { target } = blk.terminator else {
                    unreachable!()
                };
                let last_ii = (b_len - 1) as u16;
                match body[b_len - 1] {
                    IrInsn::Add { dst, a, b } => {
                        let b_imm = (a != b)
                            .then(|| block_consts[b as usize])
                            .flatten()
                            .and_then(|v| i32::try_from(v).ok());
                        let a_imm = (a != b)
                            .then(|| block_consts[a as usize])
                            .flatten()
                            .and_then(|v| i32::try_from(v).ok());
                        let op = if let Some(imm) = b_imm {
                            mark_absorbed!(b);
                            BcOp::AddImmBackedge {
                                add_flags: encode_add_flags(types, a, b, false),
                                dst: dst as u16,
                                src: a as u16,
                                imm,
                                target_pc: target,
                            }
                        } else if let Some(imm) = a_imm {
                            mark_absorbed!(a);
                            BcOp::AddImmBackedge {
                                add_flags: encode_add_flags(types, a, b, true),
                                dst: dst as u16,
                                src: b as u16,
                                imm,
                                target_pc: target,
                            }
                        } else {
                            BcOp::AddBackedge {
                                dst: dst as u16,
                                a: a as u16,
                                b: b as u16,
                                target_pc: target,
                            }
                        };
                        block_consts[dst as usize] = None;
                        elidable_slot[dst as usize] = None;
                        push_op!(op, (b_u16, last_ii));
                    }
                    IrInsn::Sub { dst, a, b } => {
                        let b_imm = (a != b)
                            .then(|| block_consts[b as usize])
                            .flatten()
                            .and_then(|v| i32::try_from(v).ok());
                        block_consts[dst as usize] = None;
                        elidable_slot[dst as usize] = None;
                        if let Some(imm) = b_imm {
                            mark_absorbed!(b);
                            push_op!(
                                BcOp::SubImmBackedge {
                                    any_u64: u8::from(pair_u64(types, a, b)),
                                    dst: dst as u16,
                                    src: a as u16,
                                    imm,
                                    target_pc: target,
                                },
                                (b_u16, last_ii)
                            );
                        } else {
                            push_op!(
                                BcOp::SubI64 {
                                    dst: dst as u16,
                                    a: a as u16,
                                    b: b as u16,
                                },
                                (b_u16, last_ii)
                            );
                            push_op!(BcOp::Backedge { target_pc: target }, (b_u16, b_len as u16));
                        }
                    }
                    _ => unreachable!(),
                }
            } else {
                match blk.terminator {
                    IrTerm::RetVoid => {
                        push_op!(BcOp::RetVoid, (b_u16, b_len as u16));
                    }
                    IrTerm::RetVal { reg } => {
                        push_op!(BcOp::RetVal { reg: reg as u16 }, (b_u16, b_len as u16));
                    }
                    IrTerm::Br { target } => {
                        let tgt = target as usize;
                        if tgt <= b_idx {
                            push_op!(BcOp::Backedge { target_pc: target }, (b_u16, b_len as u16));
                        } else if tgt == b_idx + 1 && code.len() > block_code_start {
                            // Non-empty block jumping forward to the immediately following block:
                            // sequential `pc.add(1)` falls straight through with zero jump op!
                        } else {
                            push_op!(BcOp::Jump { target_pc: target }, (b_u16, b_len as u16));
                        }
                    }
                    IrTerm::BrCond {
                        cond,
                        true_target,
                        false_target,
                    } => {
                        let flags = (if (true_target as usize) <= b_idx {
                            BRANCH_YES_BACKEDGE
                        } else {
                            0
                        }) | (if (false_target as usize) <= b_idx {
                            BRANCH_NO_BACKEDGE
                        } else {
                            0
                        });
                        push_op!(
                            BcOp::Branch {
                                flags,
                                cond: cond as u16,
                                yes_pc: true_target,
                                no_pc: false_target,
                            },
                            (b_u16, b_len as u16)
                        );
                    }
                    IrTerm::Throw { reg, linear_offset } => {
                        push_op!(
                            BcOp::Throw {
                                reg: reg as u16,
                                block: b_u16,
                                linear_offset,
                            },
                            (b_u16, b_len as u16)
                        );
                    }
                }
            }

            debug_assert!(code.len() > block_code_start);
        }

        // Compact out `ConstI64` slots that were absorbed into immediate operands.
        if any_dead {
            let mut remap = Vec::with_capacity(code.len() + 1);
            let mut live_count: u32 = 0;
            for &is_dead in &dead_code {
                remap.push(live_count);
                if !is_dead {
                    live_count = live_count.checked_add(1)?;
                }
            }
            remap.push(live_count);
            for s in &mut starts {
                *s = remap[*s as usize];
            }
            let mut write = 0usize;
            for read in 0..code.len() {
                if !dead_code[read] {
                    if write != read {
                        code[write] = code[read];
                        locs[write] = locs[read];
                    }
                    write += 1;
                }
            }
            code.truncate(write);
            locs.truncate(write);
            debug_assert!(starts.windows(2).all(|w| w[0] <= w[1]));
        }

        // If any u16-PC fused op target exceeds `u16::MAX`, fall back to generic loop.
        for &(t_blk, f_blk) in &u16_pc_targets {
            if u16::try_from(starts[t_blk]).is_err() || u16::try_from(starts[f_blk]).is_err() {
                return None;
            }
        }

        // Pass 2: patch block indices in branch ops to resolved target PCs.
        for op in &mut code {
            match op {
                BcOp::Jump { target_pc }
                | BcOp::Backedge { target_pc }
                | BcOp::AddImmBackedge { target_pc, .. }
                | BcOp::SubImmBackedge { target_pc, .. }
                | BcOp::AddBackedge { target_pc, .. } => {
                    *target_pc = starts[*target_pc as usize];
                }
                BcOp::Branch { yes_pc, no_pc, .. }
                | BcOp::CmpJumpI64 { yes_pc, no_pc, .. }
                | BcOp::CmpImmJumpI64 { yes_pc, no_pc, .. }
                | BcOp::CmpJumpAny { yes_pc, no_pc, .. } => {
                    *yes_pc = starts[*yes_pc as usize];
                    *no_pc = starts[*no_pc as usize];
                }
                BcOp::CmpSetJumpI64 { yes_pc, no_pc, .. }
                | BcOp::AddImmCmpJumpI64 { yes_pc, no_pc, .. }
                | BcOp::ArrayGetI32CmpJump { yes_pc, no_pc, .. }
                | BcOp::ArrayGetI32CmpImmJump { yes_pc, no_pc, .. } => {
                    *yes_pc = starts[*yes_pc as usize] as u16;
                    *no_pc = starts[*no_pc as usize] as u16;
                }
                _ => {}
            }
        }

        let call_sites = unsafe { ir.call_sites() };
        let call_plans: Box<[AtomicPtr<PreparedPlan>]> = (0..call_sites.len())
            .map(|_| AtomicPtr::new(core::ptr::null_mut()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let vcall_leaf_pics: Box<[VCallLeafPic]> = vcall_sites
            .iter()
            .map(|vs| {
                let arg = if vs.has_forwarded_mta != 0
                    || vs.mta.len != 0
                    || vs.str_intrinsic != IrStrIntrinsic::None
                    || vs.ic_ptr.is_null()
                {
                    VCALL_ARG_INELIGIBLE
                } else {
                    match vs.args.len {
                        0 => VCALL_ARG_NONE,
                        1 if !vs.args.ptr.is_null() => {
                            let r = unsafe { *vs.args.ptr };
                            if r < ir.max_reg && r < u32::from(VCALL_ARG_INELIGIBLE) {
                                r as u16
                            } else {
                                VCALL_ARG_INELIGIBLE
                            }
                        }
                        _ => VCALL_ARG_INELIGIBLE,
                    }
                };
                VCallLeafPic::new(arg)
            })
            .collect();
        let call_fasts: Box<[CallFastSlot]> = call_sites
            .iter()
            .map(|cs| {
                let (recv, arg1) = if cs.has_forwarded_mta == 0
                    && cs.mta.len == 0
                    && cs.str_intrinsic == IrStrIntrinsic::None
                    && cs.direct_reader.entry.is_null()
                    && cs.args.len == 2
                    && !cs.args.ptr.is_null()
                {
                    let args = unsafe { cs.args.as_slice() };
                    let r0 = args[0];
                    let r1 = args[1];
                    if r0 < ir.max_reg
                        && r1 < ir.max_reg
                        && r0 < u32::from(CALL_FAST_INELIGIBLE)
                        && r1 < u32::from(CALL_FAST_INELIGIBLE)
                    {
                        (r0 as u16, r1 as u16)
                    } else {
                        (CALL_FAST_INELIGIBLE, CALL_FAST_INELIGIBLE)
                    }
                } else {
                    (CALL_FAST_INELIGIBLE, CALL_FAST_INELIGIBLE)
                };
                CallFastSlot {
                    mono: AtomicU64::new(MONO_EMPTY),
                    ready_ptr: AtomicPtr::new(core::ptr::null_mut()),
                    epoch_ptr: AtomicPtr::new(core::ptr::null_mut()),
                    amb_ptr: AtomicPtr::new(core::ptr::null_mut()),
                    kind: AtomicU8::new(CALL_FAST_NONE),
                    tail_flags: 0,
                    recv,
                    arg1,
                    tail_dst: 0,
                }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let mut call_fasts = call_fasts;
        for (site_idx, tail_flags, tail_dst) in fused_call_tails {
            if let Some(cf) = call_fasts.get_mut(site_idx) {
                cf.tail_flags = tail_flags;
                cf.tail_dst = tail_dst;
            }
        }

        Some(Box::new(Self {
            starts: starts.into_boxed_slice(),
            code: code.into_boxed_slice(),
            locs: locs.into_boxed_slice(),
            call_plans,
            vcall_leaf_pics,
            call_fasts,
            min_regs: ir.max_reg as u16,
        }))
    }
}

/// Lower one body instruction, returning `(BcOp, absorbed_const_reg)`.
/// `absorbed_const_reg` is `Some(r)` iff `r` was embedded directly as an immediate
/// and is never read from `regs[r]` on either fast or cold paths.
fn lower_body_insn(
    insn: &IrInsn,
    types: &[IrType],
    strs: &[z42_abi::types::AbiStr],
    known_consts: &[Option<i64>],
    block: u16,
    ii: u16,
    abs_insn: u32,
) -> (BcOp, Option<u32>) {
    use IrInsn::*;
    let is_f64_pair = |a: u32, b: u32| {
        matches!(types.get(a as usize), Some(IrType::F64 | IrType::F32))
            && matches!(types.get(b as usize), Some(IrType::F64 | IrType::F32))
    };
    let is_int_pair = |a: u32, b: u32| is_int_reg(types, a) && is_int_reg(types, b);

    let op = match *insn {
        ConstI32 { dst, val } => BcOp::ConstI64 {
            dst: dst as u16,
            val: i64::from(val),
        },
        ConstI64 { dst, val } => BcOp::ConstI64 {
            dst: dst as u16,
            val,
        },
        ConstF64 { dst, val } => BcOp::ConstF64 {
            dst: dst as u16,
            bits: val.to_bits(),
        },
        ConstBool { dst, val } => BcOp::ConstTag {
            tag: value_tag::BOOL,
            dst: dst as u16,
            payload: u64::from(val != 0),
        },
        ConstChar { dst, val } => {
            let ch = char::from_u32(val).unwrap_or('\0');
            BcOp::ConstTag {
                tag: value_tag::CHAR,
                dst: dst as u16,
                payload: ch as u32 as u64,
            }
        }
        ConstNull { dst } => BcOp::ConstTag {
            tag: value_tag::NULL,
            dst: dst as u16,
            payload: 0,
        },
        Copy { dst, src } => BcOp::Copy {
            dst: dst as u16,
            src: src as u16,
        },

        Add { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Add,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            if matches!(types.get(dst as usize), Some(IrType::Str))
                || matches!(types.get(a as usize), Some(IrType::Str))
                || matches!(types.get(b as usize), Some(IrType::Str))
            {
                return (
                    BcOp::ExecIr {
                        block,
                        ii,
                        abs_insn,
                    },
                    None,
                );
            }
            if a != b && is_int_pair(a, b) {
                if let Some(imm) = known_consts[b as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::AddImm {
                            add_flags: encode_add_flags(types, a, b, false),
                            dst: dst as u16,
                            src: a as u16,
                            imm,
                        },
                        Some(b),
                    );
                }
                if let Some(imm) = known_consts[a as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::AddImm {
                            add_flags: encode_add_flags(types, a, b, true),
                            dst: dst as u16,
                            src: b as u16,
                            imm,
                        },
                        Some(a),
                    );
                }
            }
            BcOp::AddI64 {
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Sub { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Sub,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            if a != b && is_int_pair(a, b) {
                if let Some(imm) = known_consts[b as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::SubImm {
                            any_u64: u8::from(pair_u64(types, a, b)),
                            dst: dst as u16,
                            src: a as u16,
                            imm,
                        },
                        Some(b),
                    );
                }
            }
            BcOp::SubI64 {
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Mul { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Mul,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            BcOp::MulI64 {
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Div { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Div,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            let unsigned = pair_u64(types, a, b);
            if !unsigned && a != b && is_int_pair(a, b) {
                if let Some(shift) = known_consts[b as usize].and_then(pow2_shift) {
                    return (
                        BcOp::DivPow2I64 {
                            shift,
                            dst: dst as u16,
                            src: a as u16,
                        },
                        Some(b),
                    );
                }
            }
            BcOp::BinI64 {
                kind: if unsigned { BinKind::DivU } else { BinKind::Div },
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Rem { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Rem,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            BcOp::BinI64 {
                kind: if pair_u64(types, a, b) {
                    BinKind::RemU
                } else {
                    BinKind::Rem
                },
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        BitAnd { dst, a, b } => {
            if a != b && is_int_pair(a, b) {
                if let Some(imm) = known_consts[b as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::BitAndImm {
                            dst: dst as u16,
                            src: a as u16,
                            imm,
                        },
                        Some(b),
                    );
                }
                if let Some(imm) = known_consts[a as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::BitAndImm {
                            dst: dst as u16,
                            src: b as u16,
                            imm,
                        },
                        Some(a),
                    );
                }
            }
            BcOp::BinI64 {
                kind: BinKind::BitAnd,
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        BitOr { dst, a, b } => BcOp::BinI64 {
            kind: BinKind::BitOr,
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        BitXor { dst, a, b } => BcOp::BinI64 {
            kind: BinKind::BitXor,
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        Shl { dst, a, b } => BcOp::BinI64 {
            kind: BinKind::Shl,
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        Shr { dst, a, b } => BcOp::BinI64 {
            kind: if reg_is_u64(types, a) {
                BinKind::ShrU
            } else {
                BinKind::Shr
            },
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        Neg { dst, src } => BcOp::Unary {
            kind: UnaryKind::Neg,
            dst: dst as u16,
            src: src as u16,
        },
        Not { dst, src } => BcOp::Unary {
            kind: UnaryKind::Not,
            dst: dst as u16,
            src: src as u16,
        },
        BitNot { dst, src } => BcOp::Unary {
            kind: UnaryKind::BitNot,
            dst: dst as u16,
            src: src as u16,
        },

        Eq { dst, a, b }
        | Ne { dst, a, b }
        | Lt { dst, a, b }
        | Le { dst, a, b }
        | Gt { dst, a, b }
        | Ge { dst, a, b } => {
            let op = match *insn {
                Eq { .. } => CmpOp::Eq,
                Ne { .. } => CmpOp::Ne,
                Lt { .. } => CmpOp::Lt,
                Le { .. } => CmpOp::Le,
                Gt { .. } => CmpOp::Gt,
                Ge { .. } => CmpOp::Ge,
                _ => unreachable!(),
            };
            let unsigned = pair_u64(types, a, b);
            if is_int_pair(a, b) {
                BcOp::BinI64 {
                    kind: BinKind::from_cmp(op, unsigned),
                    dst: dst as u16,
                    a: a as u16,
                    b: b as u16,
                }
            } else {
                BcOp::CmpAny {
                    op_flags: encode_cmp_op(op) | if unsigned { CMP_UNSIGNED } else { 0 },
                    dst: dst as u16,
                    a: a as u16,
                    b: b as u16,
                }
            }
        }
        Convert { dst, src, to_tag }
            if matches!(
                to_tag,
                type_tag::I8
                    | type_tag::I16
                    | type_tag::I32
                    | type_tag::I64
                    | type_tag::U8
                    | type_tag::U16
                    | type_tag::U32
                    | type_tag::U64
                    | type_tag::F32
                    | type_tag::F64
            ) =>
        {
            BcOp::ConvertPrim {
                to_tag,
                dst: dst as u16,
                src: src as u16,
            }
        }

        ArrayGet {
            dst,
            arr,
            idx,
            erased,
        } => {
            if erased == 0 {
                match types.get(dst as usize).copied().unwrap_or(IrType::Unknown) {
                    IrType::I32 => BcOp::ArrayGetI32 {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    IrType::I64 | IrType::U64 => BcOp::ArrayGetI64 {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    IrType::F64 => BcOp::ArrayGetF64 {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    IrType::Ref | IrType::Str => BcOp::ArrayGetRef {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    _ => BcOp::ArrayGetGeneric {
                        erased: 0,
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                }
            } else {
                BcOp::ArrayGetGeneric {
                    erased,
                    dst: dst as u16,
                    arr: arr as u16,
                    idx: idx as u16,
                }
            }
        }
        ArraySet { arr, idx, val } => {
            if matches!(types.get(val as usize), Some(IrType::I32)) {
                BcOp::ArraySetI32 {
                    arr: arr as u16,
                    idx: idx as u16,
                    val: val as u16,
                }
            } else {
                BcOp::ArraySetGeneric {
                    arr: arr as u16,
                    idx: idx as u16,
                    val: val as u16,
                }
            }
        }
        ArrayLen { dst, arr } => BcOp::ArrayLen {
            dst: dst as u16,
            arr: arr as u16,
        },
        FieldGet {
            dst,
            obj,
            ic_ptr,
            name_idx,
        } => {
            let fname = unsafe { strs[name_idx as usize].as_str() };
            let is_len = u8::from(matches!(fname, "Length" | "Count"));
            BcOp::FieldGet {
                is_len_name: is_len,
                dst: dst as u16,
                obj: obj as u16,
                ic_ptr,
            }
        }
        FieldSet {
            obj, val, ic_ptr, ..
        } => BcOp::FieldSet {
            obj: obj as u16,
            val: val as u16,
            ic_ptr,
        },
        StaticGet { dst, .. } => BcOp::StaticGet {
            dst: dst as u16,
            abs_insn,
        },
        StaticSet { val, .. } => BcOp::StaticSet {
            val: val as u16,
            abs_insn,
        },
        ConstStr { dst, idx } => BcOp::ConstStr {
            dst: dst as u16,
            idx,
        },
        Call { dst, site } => {
            if let Ok(site_u16) = u16::try_from(site) {
                BcOp::Call {
                    dst: dst as u16,
                    site: site_u16,
                    block,
                    ii,
                }
            } else {
                BcOp::ExecIr {
                    block,
                    ii,
                    abs_insn,
                }
            }
        }
        VCall { dst, obj, site } => {
            if let Ok(site_u16) = u16::try_from(site) {
                BcOp::VCall {
                    dst: dst as u16,
                    obj: obj as u16,
                    site: site_u16,
                    block,
                    ii,
                }
            } else {
                BcOp::ExecIr {
                    block,
                    ii,
                    abs_insn,
                }
            }
        }
        _ => BcOp::ExecIr {
            block,
            ii,
            abs_insn,
        },
    };
    (op, None)
}

const COLD_RETURN: usize = usize::MAX;

#[inline(always)]
const fn pack_sp(rem: u32, init: u32) -> u64 {
    (rem as u64) | ((init as u64) << 32)
}

#[inline(always)]
const fn unpack_sp(packed: u64) -> (u32, u32) {
    (packed as u32, (packed >> 32) as u32)
}

#[inline(always)]
fn load_safepoint_batch(slot: &AtomicU32) -> (u32, u32) {
    let cur = slot.load(Ordering::Relaxed);
    let batch = cur.clamp(1, MAX_SAFEPOINT_BATCH);
    (batch, batch)
}

#[inline(always)]
fn flush_safepoint_batch(slot: &AtomicU32, local_rem: u32, initial_batch: u32) {
    let spent = initial_batch.saturating_sub(local_rem);
    if spent == 0 {
        return;
    }
    let cur = slot.load(Ordering::Relaxed);
    // Never clobber an external `force_safepoint` poke (`cur <= 1`).
    if cur > 1 {
        slot.store(cur.saturating_sub(spent).max(1), Ordering::Relaxed);
    }
}

struct ExecEnv<'a> {
    engine: &'a BaselineEngine,
    thread: ThreadHandle,
    module: ModuleHandle,
    plan: &'a PreparedPlan,
    ir: &'a IrFunction,
    frame: *mut InterpFrame,
    safepoint_slot: &'a AtomicU32,
    has_opt_engine: bool,
    outcome: core::cell::Cell<AbiExecOutcome>,
}

#[cold]
#[inline(never)]
unsafe fn refill_or_poll_safepoint(env: &ExecEnv<'_>, initial_batch: u32) -> u64 {
    let cur = env.safepoint_slot.load(Ordering::Relaxed);
    if cur <= initial_batch {
        unsafe { (env.engine.services.frame.check_safepoint_slow)(env.thread) };
        let fresh = env
            .safepoint_slot
            .load(Ordering::Relaxed)
            .clamp(1, MAX_SAFEPOINT_BATCH);
        return pack_sp(fresh, fresh);
    }
    let updated = cur - initial_batch;
    env.safepoint_slot.store(updated, Ordering::Relaxed);
    let next = updated.clamp(1, MAX_SAFEPOINT_BATCH);
    pack_sp(next, next)
}

#[cold]
#[inline(never)]
unsafe fn report_non_bool_branch(env: &ExecEnv<'_>, sp_rem: u32, sp_init: u32, tag: u8) {
    flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
    unsafe {
        report_error(
            env.engine,
            env.thread,
            &format!("BrCond expects bool, got tag {tag}"),
        );
    }
}

#[inline(always)]
unsafe fn eval_vcall_leaf_pic(
    layout: &z42_rs::engine::layout::VmLayout,
    pic: &VCallLeafPic,
    regs: *const AbiValue,
    obj: u16,
) -> Option<i64> {
    let w0 = pic.slots[0].load(Ordering::Relaxed);
    if w0 == VCALL_LEAF_PIC_EMPTY {
        return None;
    }
    let ov = unsafe { *regs.add(usize::from(obj)) };
    if ov.tag != value_tag::OBJECT {
        return None;
    }
    let tid = unsafe { fast_mem::object_type_id(layout, ov.payload) }?;
    let matched = if (w0 as u32) == tid {
        w0
    } else {
        let mut hit = 0u64;
        for slot in &pic.slots[1..] {
            let w = slot.load(Ordering::Relaxed);
            if (w as u32) == tid {
                hit = w;
                break;
            }
            if w == VCALL_LEAF_PIC_EMPTY {
                return None;
            }
        }
        if hit == 0 {
            return None;
        }
        hit
    };
    let (_, op, lit) = ScalarIntLeaf::decode_pic_word(matched);
    let arg = pic.arg;
    if arg == VCALL_ARG_NONE {
        (op == PIC_OP_CONST).then_some(lit)
    } else {
        let av = unsafe { *regs.add(usize::from(arg)) };
        if av.tag != value_tag::I64 {
            return None;
        }
        let x = av.payload as i64;
        match op {
            PIC_OP_ADD => Some(x.wrapping_add(lit)),
            PIC_OP_REVERSE_SUB => Some(lit.wrapping_sub(x)),
            PIC_OP_MUL => Some(x.wrapping_mul(lit)),
            PIC_OP_BIT_AND => Some(x & lit),
            PIC_OP_BIT_OR => Some(x | lit),
            PIC_OP_BIT_XOR => Some(x ^ lit),
            _ => None,
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
core::arch::global_asm!(".section .text.z42_execute,\"ax\",@progbits\n.p2align 6\n");

impl Program {
    #[inline(never)]
    #[cfg_attr(
        all(target_os = "linux", target_arch = "x86_64"),
        link_section = ".text.z42_execute"
    )]
    pub(crate) unsafe fn execute(
        &self,
        engine: &BaselineEngine,
        thread: ThreadHandle,
        module: ModuleHandle,
        plan: &PreparedPlan,
        frame: &mut InterpFrame,
        entry_block: usize,
    ) -> AbiExecOutcome {
        use fast_mem::{
            both_i64, both_tag, copy_reg_raw, reg_payload, reg_tag, write_reg_bool,
            write_reg_f64_bits, write_reg_i64, write_reg_raw,
        };

        let Some(&entry_pc) = self.starts.get(entry_block) else {
            unsafe {
                report_error(
                    engine,
                    thread,
                    &format!("block index {entry_block} out of range"),
                );
            }
            return AbiExecOutcome::INTERNAL_ERROR;
        };

        if self.min_regs > 0 && frame.native.regs.len < usize::from(self.min_regs) {
            frame.ensure_reg(u32::from(self.min_regs) - 1);
        }

        let ir = unsafe { plan.ir() };
        let layout = &engine.services.layout;
        let safepoint_slot = unsafe {
            &*(thread
                .cast::<u8>()
                .offset(layout.vm_safepoint_skip_offset as isize)
                .cast::<AtomicU32>())
        };
        let (mut sp_rem, mut sp_init) = load_safepoint_batch(safepoint_slot);
        let mut osr_threshold: u32 = frame.osr_threshold;
        let has_opt_engine = unsafe { engine.services.has_optimizing_engine(thread) };

        let env = ExecEnv {
            engine,
            thread,
            module,
            plan,
            ir,
            frame: core::ptr::from_mut(frame),
            safepoint_slot,
            has_opt_engine,
            outcome: core::cell::Cell::new(AbiExecOutcome::VOID),
        };
        let mut regs: *mut AbiValue = unsafe { (*env.frame).native.regs.ptr };

        let code_base = self.code.as_ptr();
        let mut pc = unsafe { code_base.add(entry_pc as usize) };

        macro_rules! on_backedge {
            ($target_pc:expr) => {{
                sp_rem -= 1;
                if sp_rem == 0 {
                    (sp_rem, sp_init) =
                        unpack_sp(unsafe { refill_or_poll_safepoint(&env, sp_init) });
                    regs = unsafe { (*env.frame).native.regs.ptr };
                }
                if osr_threshold != 0 {
                    if unsafe { self.poll_osr_backedge(&env, sp_rem, sp_init, $target_pc) } {
                        return env.outcome.get();
                    }
                    regs = unsafe { (*env.frame).native.regs.ptr };
                    osr_threshold = unsafe { (*env.frame).osr_threshold };
                }
                pc = unsafe { code_base.add($target_pc as usize) };
                continue;
            }};
        }

        macro_rules! cold_step {
            ($call:expr) => {{
                flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
                let next_idx = unsafe { $call };
                if next_idx == COLD_RETURN {
                    return env.outcome.get();
                }
                (sp_rem, sp_init) = load_safepoint_batch(env.safepoint_slot);
                regs = unsafe { (*env.frame).native.regs.ptr };
                osr_threshold = unsafe { (*env.frame).osr_threshold };
                pc = unsafe { code_base.add(next_idx) };
                continue;
            }};
        }

        loop {
            match unsafe { *pc } {
                BcOp::RetVoid => {
                    flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
                    let f = unsafe { &mut *env.frame };
                    if !f.ref_writebacks.is_empty()
                        && !unsafe { run_ref_writebacks_slow(env.engine, env.thread, env.module, f) }
                    {
                        return AbiExecOutcome::INTERNAL_ERROR;
                    }
                    return AbiExecOutcome::VOID;
                }
                BcOp::RetVal { reg } => {
                    let val = unsafe { *regs.add(usize::from(reg)) };
                    flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
                    let f = unsafe { &mut *env.frame };
                    if !f.ref_writebacks.is_empty()
                        && !unsafe { run_ref_writebacks_slow(env.engine, env.thread, env.module, f) }
                    {
                        return AbiExecOutcome::INTERNAL_ERROR;
                    }
                    return AbiExecOutcome::returned(val);
                }
                BcOp::Jump { target_pc } => {
                    pc = unsafe { code_base.add(target_pc as usize) };
                    continue;
                }
                BcOp::Backedge { target_pc } => {
                    on_backedge!(target_pc);
                }
                BcOp::Branch {
                    flags,
                    cond,
                    yes_pc,
                    no_pc,
                } => {
                    let ctag = unsafe { reg_tag(regs, cond) };
                    if ctag != value_tag::BOOL {
                        unsafe { report_non_bool_branch(&env, sp_rem, sp_init, ctag) };
                        return AbiExecOutcome::INTERNAL_ERROR;
                    }
                    let taken = (unsafe { reg_payload(regs, cond) } as u8) != 0;
                    let (target_pc, is_back) = if taken {
                        (yes_pc, (flags & BRANCH_YES_BACKEDGE) != 0)
                    } else {
                        (no_pc, (flags & BRANCH_NO_BACKEDGE) != 0)
                    };
                    if is_back {
                        on_backedge!(target_pc);
                    }
                    pc = unsafe { code_base.add(target_pc as usize) };
                    continue;
                }
                BcOp::CmpJumpI64 {
                    op_flags,
                    a,
                    b,
                    yes_pc,
                    no_pc,
                } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let c = eval_cmp_i64(
                            decode_cmp_op(op_flags),
                            unsafe { reg_payload(regs, a) } as i64,
                            unsafe { reg_payload(regs, b) } as i64,
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        let (target_pc, is_back) = if c {
                            (yes_pc, (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (no_pc, (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_cmp_regs_branch_cold(
                        &env, pc_idx, op_flags, u32::MAX, a, b, yes_pc, no_pc,
                    ));
                }
                BcOp::CmpImmJumpI64 {
                    op_flags,
                    src,
                    imm,
                    yes_pc,
                    no_pc,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let c = eval_cmp_i64(
                            decode_cmp_op(op_flags),
                            unsafe { reg_payload(regs, src) } as i64,
                            i64::from(imm),
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        let (target_pc, is_back) = if c {
                            (yes_pc, (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (no_pc, (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_cmp_imm_branch_cold(
                        &env, pc_idx, op_flags, src, imm, yes_pc, no_pc,
                    ));
                }
                BcOp::CmpJumpAny {
                    op_flags,
                    a,
                    b,
                    yes_pc,
                    no_pc,
                } => {
                    let va = AbiValue {
                        tag: unsafe { reg_tag(regs, a) },
                        _pad: [0; 7],
                        payload: unsafe { reg_payload(regs, a) },
                    };
                    let vb = AbiValue {
                        tag: unsafe { reg_tag(regs, b) },
                        _pad: [0; 7],
                        payload: unsafe { reg_payload(regs, b) },
                    };
                    if let Ok(c) = eval_cmp_primitive(
                        decode_cmp_op(op_flags),
                        va,
                        vb,
                        (op_flags & CMP_UNSIGNED) != 0,
                    ) {
                        let (target_pc, is_back) = if c {
                            (yes_pc, (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (no_pc, (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_cmp_regs_branch_cold(
                        &env, pc_idx, op_flags, u32::MAX, a, b, yes_pc, no_pc,
                    ));
                }
                BcOp::CmpSetJumpI64 {
                    op_flags,
                    dst,
                    a,
                    b,
                    yes_pc,
                    no_pc,
                } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let c = eval_cmp_i64(
                            decode_cmp_op(op_flags),
                            unsafe { reg_payload(regs, a) } as i64,
                            unsafe { reg_payload(regs, b) } as i64,
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        unsafe { write_reg_bool(regs, dst, c) };
                        let (target_pc, is_back) = if c {
                            (u32::from(yes_pc), (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (u32::from(no_pc), (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_cmp_regs_branch_cold(
                        &env,
                        pc_idx,
                        op_flags,
                        u32::from(dst),
                        a,
                        b,
                        u32::from(yes_pc),
                        u32::from(no_pc),
                    ));
                }
                BcOp::AddImmCmpJumpI64 {
                    op_flags,
                    idx,
                    step,
                    bound,
                    yes_pc,
                    no_pc,
                } => {
                    if unsafe { both_i64(regs, idx, bound) } {
                        let next = (unsafe { reg_payload(regs, idx) } as i64)
                            .wrapping_add(i64::from(step));
                        unsafe { write_reg_i64(regs, idx, next) };
                        let c = eval_cmp_i64(
                            decode_cmp_op(op_flags),
                            next,
                            unsafe { reg_payload(regs, bound) } as i64,
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        let (target_pc, is_back) = if c {
                            (u32::from(yes_pc), (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (u32::from(no_pc), (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_add_imm_cmp_branch_cold(
                        &env, pc_idx, op_flags, idx, step, bound, yes_pc, no_pc,
                    ));
                }

                BcOp::ConstI64 { dst, val } => {
                    unsafe { write_reg_i64(regs, dst, val) };
                    pc = unsafe { pc.add(1) };
                    continue;
                }
                BcOp::ConstF64 { dst, bits } => {
                    unsafe { write_reg_f64_bits(regs, dst, bits) };
                    pc = unsafe { pc.add(1) };
                    continue;
                }
                BcOp::ConstTag { tag, dst, payload } => {
                    unsafe { write_reg_raw(regs, dst, tag, payload) };
                    pc = unsafe { pc.add(1) };
                    continue;
                }
                BcOp::Copy { dst, src } => {
                    unsafe { copy_reg_raw(regs, dst, src) };
                    pc = unsafe { pc.add(1) };
                    continue;
                }

                BcOp::AddI64 { dst, a, b } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let res = (unsafe { reg_payload(regs, a) } as i64)
                            .wrapping_add(unsafe { reg_payload(regs, b) } as i64);
                        unsafe { write_reg_i64(regs, dst, res) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::SubI64 { dst, a, b } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let res = (unsafe { reg_payload(regs, a) } as i64)
                            .wrapping_sub(unsafe { reg_payload(regs, b) } as i64);
                        unsafe { write_reg_i64(regs, dst, res) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::MulI64 { dst, a, b } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let res = (unsafe { reg_payload(regs, a) } as i64)
                            .wrapping_mul(unsafe { reg_payload(regs, b) } as i64);
                        unsafe { write_reg_i64(regs, dst, res) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::AddImm {
                    add_flags,
                    dst,
                    src,
                    imm,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let res =
                            (unsafe { reg_payload(regs, src) } as i64).wrapping_add(i64::from(imm));
                        unsafe { write_reg_i64(regs, dst, res) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_add_imm_cold(
                        &env,
                        pc_idx,
                        dst,
                        src,
                        i64::from(imm),
                        add_flags,
                        usize::MAX,
                    ));
                }
                BcOp::SubImm {
                    any_u64,
                    dst,
                    src,
                    imm,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let res =
                            (unsafe { reg_payload(regs, src) } as i64).wrapping_sub(i64::from(imm));
                        unsafe { write_reg_i64(regs, dst, res) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_sub_imm_cold(
                        &env,
                        pc_idx,
                        dst,
                        src,
                        i64::from(imm),
                        any_u64 != 0,
                        usize::MAX,
                    ));
                }
                BcOp::AddImmBackedge {
                    add_flags,
                    dst,
                    src,
                    imm,
                    target_pc,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let res =
                            (unsafe { reg_payload(regs, src) } as i64).wrapping_add(i64::from(imm));
                        unsafe { write_reg_i64(regs, dst, res) };
                        on_backedge!(target_pc);
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_add_imm_cold(
                        &env,
                        pc_idx,
                        dst,
                        src,
                        i64::from(imm),
                        add_flags,
                        target_pc as usize,
                    ));
                }
                BcOp::SubImmBackedge {
                    any_u64,
                    dst,
                    src,
                    imm,
                    target_pc,
                } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let res =
                            (unsafe { reg_payload(regs, src) } as i64).wrapping_sub(i64::from(imm));
                        unsafe { write_reg_i64(regs, dst, res) };
                        on_backedge!(target_pc);
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_sub_imm_cold(
                        &env,
                        pc_idx,
                        dst,
                        src,
                        i64::from(imm),
                        any_u64 != 0,
                        target_pc as usize,
                    ));
                }
                BcOp::AddBackedge {
                    dst,
                    a,
                    b,
                    target_pc,
                } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let res = (unsafe { reg_payload(regs, a) } as i64)
                            .wrapping_add(unsafe { reg_payload(regs, b) } as i64);
                        unsafe { write_reg_i64(regs, dst, res) };
                        on_backedge!(target_pc);
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_then_jump_cold(&env, pc_idx, target_pc as usize));
                }
                BcOp::DivPow2I64 { shift, dst, src } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let x = unsafe { reg_payload(regs, src) } as i64;
                        let bias = (((x >> 63) as u64) >> (64 - shift)) as i64;
                        let q = x.wrapping_add(bias) >> shift;
                        unsafe { write_reg_i64(regs, dst, q) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_div_pow2_cold(&env, pc_idx, dst, src, shift));
                }
                BcOp::BitAndImm { dst, src, imm } => {
                    if unsafe { reg_tag(regs, src) } == value_tag::I64 {
                        let res = (unsafe { reg_payload(regs, src) } as i64) & i64::from(imm);
                        unsafe { write_reg_i64(regs, dst, res) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_bitand_imm_cold(&env, pc_idx));
                }
                BcOp::BinI64 { kind, dst, a, b } => {
                    if unsafe { both_i64(regs, a, b) } {
                        let x = unsafe { reg_payload(regs, a) } as i64;
                        let y = unsafe { reg_payload(regs, b) } as i64;
                        if let Some((cmp_op, unsigned)) = kind.as_cmp() {
                            let c = eval_cmp_i64(cmp_op, x, y, unsigned);
                            unsafe { write_reg_bool(regs, dst, c) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                        let z = match kind {
                            BinKind::BitAnd => x & y,
                            BinKind::BitOr => x | y,
                            BinKind::BitXor => x ^ y,
                            BinKind::Shl => shift_left(x, y),
                            BinKind::Shr => shift_right(x, y, false),
                            BinKind::ShrU => shift_right(x, y, true),
                            _ if y == 0 => {
                                let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                                cold_step!(self.exec_ir_cold(&env, pc_idx));
                            }
                            BinKind::Div => int_div(x, y),
                            BinKind::DivU => uint_div(x, y),
                            BinKind::Rem => int_rem(x, y),
                            BinKind::RemU => uint_rem(x, y),
                            _ => unreachable!(),
                        };
                        unsafe { write_reg_i64(regs, dst, z) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::CmpAny {
                    op_flags,
                    dst,
                    a,
                    b,
                } => {
                    let va = AbiValue {
                        tag: unsafe { reg_tag(regs, a) },
                        _pad: [0; 7],
                        payload: unsafe { reg_payload(regs, a) },
                    };
                    let vb = AbiValue {
                        tag: unsafe { reg_tag(regs, b) },
                        _pad: [0; 7],
                        payload: unsafe { reg_payload(regs, b) },
                    };
                    if let Ok(c) = eval_cmp_primitive(
                        decode_cmp_op(op_flags),
                        va,
                        vb,
                        (op_flags & CMP_UNSIGNED) != 0,
                    ) {
                        unsafe { write_reg_bool(regs, dst, c) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::BinF64 { kind, dst, a, b } => {
                    if unsafe { both_tag(regs, a, b, value_tag::F64) } {
                        let x = f64::from_bits(unsafe { reg_payload(regs, a) });
                        let y = f64::from_bits(unsafe { reg_payload(regs, b) });
                        let z = match kind {
                            FloatBinKind::Add => x + y,
                            FloatBinKind::Sub => x - y,
                            FloatBinKind::Mul => x * y,
                            FloatBinKind::Div => x / y,
                            FloatBinKind::Rem => x % y,
                        };
                        unsafe { write_reg_f64_bits(regs, dst, z.to_bits()) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::SelectOpI64 {
                    op_flags,
                    dst,
                    a,
                    b,
                    cmp_imm,
                    val_imm,
                } => {
                    const _: () = assert!(value_tag::I64 == 0);
                    let mode = op_flags & SELECT_MODE_MASK;
                    let is_reg = mode == SELECT_MODE_REG;
                    let val_reg = core::hint::select_unpredictable(is_reg, val_imm as u16, b);
                    if (unsafe {
                        reg_tag(regs, a)
                            | reg_tag(regs, b)
                            | reg_tag(regs, dst)
                            | reg_tag(regs, val_reg)
                    }) == 0
                    {
                        let lhs = unsafe { reg_payload(regs, a) } as i64;
                        let b_val = unsafe { reg_payload(regs, b) } as i64;
                        let rhs =
                            core::hint::select_unpredictable(is_reg, b_val, i64::from(cmp_imm));
                        let c = eval_cmp_i64_branchless(
                            op_flags,
                            lhs,
                            rhs,
                            (op_flags & CMP_UNSIGNED) != 0,
                        );
                        let old = unsafe { reg_payload(regs, dst) } as i64;
                        let val_reg_val = unsafe { reg_payload(regs, val_reg) } as i64;
                        let taken_non_imm = core::hint::select_unpredictable(
                            is_reg,
                            val_reg_val,
                            old.wrapping_add(b_val),
                        );
                        let taken = core::hint::select_unpredictable(
                            mode == SELECT_MODE_IMM,
                            i64::from(val_imm),
                            taken_non_imm,
                        );
                        let res = core::hint::select_unpredictable(c, taken, old);
                        // Fast path already proved `reg_tag(regs, dst) == value_tag::I64`.
                        unsafe { (*regs.add(usize::from(dst))).payload = res as u64 };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self
                        .exec_select_op_cold(&env, pc_idx, op_flags, dst, a, b, cmp_imm, val_imm,));
                }
                BcOp::Unary { kind, dst, src } => {
                    let stag = unsafe { reg_tag(regs, src) };
                    let spayload = unsafe { reg_payload(regs, src) };
                    match kind {
                        UnaryKind::Neg if stag == value_tag::I64 => {
                            unsafe { write_reg_i64(regs, dst, (spayload as i64).wrapping_neg()) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                        UnaryKind::Neg if stag == value_tag::F64 => {
                            let neg_bits = (-f64::from_bits(spayload)).to_bits();
                            unsafe { write_reg_f64_bits(regs, dst, neg_bits) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                        UnaryKind::Not if stag == value_tag::BOOL => {
                            unsafe { write_reg_bool(regs, dst, (spayload as u8) == 0) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                        UnaryKind::BitNot if stag == value_tag::I64 => {
                            unsafe { write_reg_i64(regs, dst, !(spayload as i64)) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                        _ => {
                            let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                            cold_step!(self.exec_ir_cold(&env, pc_idx));
                        }
                    }
                }

                BcOp::ConvertPrim { to_tag, dst, src } => {
                    let stag = unsafe { reg_tag(regs, src) };
                    let spayload = unsafe { reg_payload(regs, src) };
                    if stag == value_tag::I64 {
                        let x = spayload as i64;
                        let out = match to_tag {
                            type_tag::I32 => i64::from(x as i32),
                            type_tag::I64 | type_tag::U64 => x,
                            type_tag::I8 => i64::from(x as i8),
                            type_tag::I16 => i64::from(x as i16),
                            type_tag::U8 => i64::from(x as u8),
                            type_tag::U16 => i64::from(x as u16),
                            type_tag::U32 => i64::from(x as u32),
                            _ => {
                                let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                                cold_step!(self.exec_ir_cold(&env, pc_idx));
                            }
                        };
                        unsafe { write_reg_i64(regs, dst, out) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    if stag == value_tag::F64
                        && (to_tag == type_tag::F64 || to_tag == type_tag::F32)
                    {
                        unsafe { write_reg_f64_bits(regs, dst, spayload) };
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }

                BcOp::ArrayGetI32 { dst, arr, idx } => {
                    if unsafe { fast_mem::try_array_get_i32_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArrayGetI32AddI64 { dst, acc, arr, idx } => {
                    if unsafe { reg_tag(regs, acc) } == value_tag::I64 {
                        if let Some(elem) =
                            unsafe { fast_mem::try_load_array_i32_reg(layout, regs, arr, idx) }
                        {
                            let sum = (unsafe { reg_payload(regs, acc) } as i64).wrapping_add(elem);
                            unsafe { write_reg_i64(regs, dst, sum) };
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_array_get_pair_cold(&env, pc_idx));
                }
                BcOp::ArrayGetI32CmpJump {
                    op_flags,
                    arr,
                    idx,
                    other,
                    yes_pc,
                    no_pc,
                } => {
                    if unsafe { reg_tag(regs, other) } == value_tag::I64 {
                        if let Some(elem) =
                            unsafe { fast_mem::try_load_array_i32_reg(layout, regs, arr, idx) }
                        {
                            let c = eval_cmp_i64(
                                decode_cmp_op(op_flags),
                                elem,
                                unsafe { reg_payload(regs, other) } as i64,
                                false,
                            );
                            let (target_pc, is_back) = if c {
                                (u32::from(yes_pc), (op_flags & CMP_YES_BACKEDGE) != 0)
                            } else {
                                (u32::from(no_pc), (op_flags & CMP_NO_BACKEDGE) != 0)
                            };
                            if is_back {
                                on_backedge!(target_pc);
                            }
                            pc = unsafe { code_base.add(target_pc as usize) };
                            continue;
                        }
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_array_get_cmp_branch_cold(
                        &env,
                        pc_idx,
                        op_flags,
                        Some(other),
                        0,
                        yes_pc,
                        no_pc,
                    ));
                }
                BcOp::ArrayGetI32CmpImmJump {
                    op_flags,
                    arr,
                    idx,
                    imm,
                    yes_pc,
                    no_pc,
                } => {
                    if let Some(elem) =
                        unsafe { fast_mem::try_load_array_i32_reg(layout, regs, arr, idx) }
                    {
                        let c = eval_cmp_i64(decode_cmp_op(op_flags), elem, i64::from(imm), false);
                        let (target_pc, is_back) = if c {
                            (u32::from(yes_pc), (op_flags & CMP_YES_BACKEDGE) != 0)
                        } else {
                            (u32::from(no_pc), (op_flags & CMP_NO_BACKEDGE) != 0)
                        };
                        if is_back {
                            on_backedge!(target_pc);
                        }
                        pc = unsafe { code_base.add(target_pc as usize) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_array_get_cmp_branch_cold(
                        &env, pc_idx, op_flags, None, imm, yes_pc, no_pc,
                    ));
                }
                BcOp::ArrayGetI64 { dst, arr, idx } => {
                    if unsafe { fast_mem::try_array_get_i64_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArrayGetF64 { dst, arr, idx } => {
                    if unsafe { fast_mem::try_array_get_f64_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArrayGetRef { dst, arr, idx } => {
                    if unsafe { fast_mem::try_array_get_ref_reg(layout, regs, dst, arr, idx) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArrayGetGeneric {
                    erased,
                    dst,
                    arr,
                    idx,
                } => {
                    if erased == 0
                        && unsafe { fast_mem::try_array_get_reg(layout, regs, dst, arr, idx) }
                    {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArraySetI32 { arr, idx, val } => {
                    if unsafe { fast_mem::try_array_set_i32_reg(layout, regs, arr, idx, val) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArraySetGeneric { arr, idx, val } => {
                    if unsafe { fast_mem::try_array_set_prim_reg(layout, regs, arr, idx, val) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::ArrayLen { dst, arr } => {
                    if unsafe { fast_mem::try_array_len_reg(layout, regs, dst, arr) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::FieldGet {
                    is_len_name,
                    dst,
                    obj,
                    ic_ptr,
                } => {
                    if unsafe {
                        fast_mem::try_field_get_reg(layout, regs, dst, obj, ic_ptr, is_len_name != 0)
                    } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::FieldSet { obj, val, ic_ptr } => {
                    if unsafe { fast_mem::try_field_set_reg(layout, ir, regs, obj, val, ic_ptr) } {
                        pc = unsafe { pc.add(1) };
                        continue;
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::StaticGet { dst, abs_insn } => {
                    if let IrInsn::StaticGet {
                        cell_ptr,
                        epoch_ptr,
                        ..
                    } = unsafe { *ir.insns_ptr.add(abs_insn as usize) }
                    {
                        if unsafe {
                            fast_mem::try_static_get_reg(layout, regs, dst, cell_ptr, epoch_ptr)
                        } {
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_ir_cold(&env, pc_idx));
                }
                BcOp::StaticSet { val, abs_insn } => {
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_static_set_bc(&env, pc_idx, val, abs_insn));
                }
                BcOp::ConstStr { dst, idx } => {
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_const_str_bc(&env, pc_idx, dst, idx));
                }
                BcOp::Call {
                    dst,
                    site,
                    block,
                    ii,
                } => {
                    if let Some(cf) = self.call_fasts.get(usize::from(site)) {
                        let mono = cf.mono.load(Ordering::Acquire);
                        if mono != MONO_EMPTY
                            && unsafe { try_call_fast(layout, cf, mono, regs, dst) }
                        {
                            sp_rem -= 1;
                            if sp_rem == 0 {
                                (sp_rem, sp_init) = unpack_sp(unsafe {
                                    refill_or_poll_safepoint(&env, sp_init)
                                });
                            }
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    let (next_idx, packed_sp) = unsafe {
                        self.exec_call_bc(&env, pack_sp(sp_rem, sp_init), pc_idx, dst, site, block, ii)
                    };
                    if next_idx == COLD_RETURN {
                        return env.outcome.get();
                    }
                    (sp_rem, sp_init) = unpack_sp(packed_sp);
                    regs = unsafe { (*env.frame).native.regs.ptr };
                    osr_threshold = unsafe { (*env.frame).osr_threshold };
                    pc = unsafe { code_base.add(next_idx) };
                    continue;
                }
                BcOp::VCall {
                    dst,
                    obj,
                    site,
                    block,
                    ii,
                } => {
                    if let Some(pic) = self.vcall_leaf_pics.get(usize::from(site)) {
                        if let Some(res) = unsafe { eval_vcall_leaf_pic(layout, pic, regs, obj) } {
                            unsafe { write_reg_i64(regs, dst, res) };
                            sp_rem -= 1;
                            if sp_rem == 0 {
                                (sp_rem, sp_init) =
                                    unpack_sp(unsafe { refill_or_poll_safepoint(&env, sp_init) });
                                regs = unsafe { (*env.frame).native.regs.ptr };
                            }
                            pc = unsafe { pc.add(1) };
                            continue;
                        }
                    }
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    let (next_idx, packed_sp) = unsafe {
                        self.exec_vcall_bc(
                            &env,
                            pack_sp(sp_rem, sp_init),
                            pc_idx,
                            dst,
                            obj,
                            site,
                            block,
                            ii,
                        )
                    };
                    if next_idx == COLD_RETURN {
                        return env.outcome.get();
                    }
                    (sp_rem, sp_init) = unpack_sp(packed_sp);
                    regs = unsafe { (*env.frame).native.regs.ptr };
                    osr_threshold = unsafe { (*env.frame).osr_threshold };
                    pc = unsafe { code_base.add(next_idx) };
                    continue;
                }
                BcOp::ExecIr {
                    block,
                    ii,
                    abs_insn,
                } => {
                    let pc_idx = unsafe { pc.offset_from_unsigned(code_base) };
                    cold_step!(self.exec_abs_ir_cold(
                        &env,
                        pc_idx,
                        usize::from(block),
                        usize::from(ii),
                        abs_insn as usize,
                    ));
                }
                BcOp::Throw {
                    reg,
                    block,
                    linear_offset,
                } => {
                    cold_step!(self.exec_throw_cold(&env, usize::from(block), linear_offset, reg));
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn exec_ir_step_cold(
        env: &ExecEnv<'_>,
        block_idx: usize,
        insn_ii: usize,
    ) -> StepResult {
        let insns = unsafe { env.ir.insns() };
        let reg_types = unsafe { env.ir.reg_types() };
        let block_start = unsafe { env.ir.blocks() }[block_idx].insns_start as usize;
        unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                insn_ii,
                &insns[block_start + insn_ii],
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    unsafe fn exec_call_bc(
        &self,
        env: &ExecEnv<'_>,
        packed_sp: u64,
        pc_idx: usize,
        dst: u16,
        site: u16,
        block: u16,
        ii: u16,
    ) -> (usize, u64) {
        let cf_opt = self.call_fasts.get(usize::from(site));
        let has_add = cf_opt.is_some_and(CallFastSlot::has_add);
        let (call_dst, add_acc) = if has_add {
            let block_start =
                unsafe { env.ir.blocks() }[usize::from(block)].insns_start as usize;
            let IrInsn::Call { dst: orig_dst, .. } =
                unsafe { env.ir.insns() }[block_start + usize::from(ii)]
            else {
                unreachable!("fused Call+Add must point at IrInsn::Call");
            };
            (orig_dst as u16, dst)
        } else {
            (dst, 0)
        };
        let (next_idx, next_sp) =
            unsafe { self.exec_call_bc_inner(env, packed_sp, pc_idx, call_dst, site, block, ii) };
        if next_idx != pc_idx + 1 {
            return (next_idx, next_sp);
        }
        let Some(cf) = cf_opt else {
            return (next_idx, next_sp);
        };
        if cf.tail_flags == 0 {
            return (next_idx, next_sp);
        }
        let to_tag = cf.convert_to_tag();
        let block_idx = usize::from(block);

        let mut val_reg = call_dst;
        if to_tag != 0 {
            let conv_ii = usize::from(ii) + 1;
            let conv_dst = if has_add {
                let block_start = unsafe { env.ir.blocks() }[block_idx].insns_start as usize;
                let IrInsn::Convert { dst: d, .. } = unsafe { env.ir.insns() }[block_start + conv_ii] else {
                    unreachable!("fused Call+Convert+Add must point at IrInsn::Convert");
                };
                d as u16
            } else {
                cf.tail_dst
            };
            let regs = unsafe { (*env.frame).native.regs.ptr };
            let val = unsafe { *regs.add(usize::from(call_dst)) };
            if let Some((tag, payload)) = convert_prim_fast(val, to_tag) {
                unsafe { fast_mem::write_reg_raw(regs, conv_dst, tag, payload) };
            } else {
                let res = unsafe { Self::exec_ir_step_cold(env, block_idx, conv_ii) };
                if !matches!(res, StepResult::Continue) {
                    let after = unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) };
                    return (after, next_sp);
                }
            }
            val_reg = conv_dst;
        }

        if has_add {
            let regs = unsafe { (*env.frame).native.regs.ptr };
            if unsafe { fast_mem::both_i64(regs, add_acc, val_reg) } {
                let sum = (unsafe { fast_mem::reg_payload(regs, add_acc) } as i64)
                    .wrapping_add(unsafe { fast_mem::reg_payload(regs, val_reg) } as i64);
                unsafe { fast_mem::write_reg_i64(regs, cf.tail_dst, sum) };
                return (next_idx, next_sp);
            }
            let add_ii = usize::from(ii) + if to_tag != 0 { 2 } else { 1 };
            let res = unsafe { Self::exec_ir_step_cold(env, block_idx, add_ii) };
            let after = unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) };
            return (after, next_sp);
        }

        (next_idx, next_sp)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    unsafe fn exec_call_bc_inner(
        &self,
        env: &ExecEnv<'_>,
        packed_sp: u64,
        pc_idx: usize,
        dst: u16,
        site: u16,
        block: u16,
        ii: u16,
    ) -> (usize, u64) {
        let (mut sp_rem, mut sp_init) = unpack_sp(packed_sp);
        let cs = unsafe { &env.ir.call_sites()[usize::from(site)] };
        let layout = &env.engine.services.layout;

        // Zero-frame inline call fast path: avoids `safepoint_slot` flush/reload atomics,
        // `BoundMtaGuard` setup, and 16-arg `exec_call` dispatch on leaf `ScalarReturn`,
        // `GuardedAppend`, `GuardedIndexGet`, `str_intrinsic`, and `direct_reader` hits.
        if cs.has_forwarded_mta == 0 && cs.mta.len == 0 {
            let frame = unsafe { &mut *env.frame };
            let regs_slice = frame.regs();
            let args_slice = unsafe { cs.args.as_slice() };

            if cs.str_intrinsic != IrStrIntrinsic::None {
                let recv_ok = args_slice
                    .first()
                    .and_then(|&r| regs_slice.get(r as usize))
                    .copied();
                let idx_ok = match cs.str_intrinsic {
                    IrStrIntrinsic::Length => Some(AbiValue::NULL),
                    IrStrIntrinsic::CharAt => args_slice
                        .get(1)
                        .and_then(|&r| regs_slice.get(r as usize))
                        .copied(),
                    IrStrIntrinsic::None => None,
                };
                if let (Some(rv), Some(iv)) = (recv_ok, idx_ok) {
                    if let Some(val) = unsafe {
                        fast_mem::try_inline_str_intrinsic(
                            layout,
                            env.thread,
                            cs.str_intrinsic,
                            rv,
                            iv,
                            true,
                        )
                    } {
                        unsafe {
                            fast_mem::write_reg_raw(frame.native.regs.ptr, dst, val.tag, val.payload);
                        }
                        sp_rem -= 1;
                        let next_sp = if sp_rem == 0 {
                            unsafe { refill_or_poll_safepoint(env, sp_init) }
                        } else {
                            pack_sp(sp_rem, sp_init)
                        };
                        return (pc_idx + 1, next_sp);
                    }
                }
            }

            if args_slice.len() == 1 && !cs.direct_reader.entry.is_null() {
                let amb = unsafe {
                    (&*cs.direct_reader.ambiguous.cast::<AtomicU8>()).load(Ordering::Relaxed)
                };
                if amb == 0 {
                    let ready = unsafe {
                        (&*cs.direct_reader.ready.cast::<AtomicU32>()).load(Ordering::Relaxed)
                    };
                    let epoch = unsafe {
                        (&*cs.direct_reader.epoch.cast::<AtomicU32>()).load(Ordering::Relaxed)
                    };
                    if ready == epoch {
                        if let Some(&ov) = regs_slice.get(args_slice[0] as usize) {
                            if let Some(val) = unsafe {
                                fast_mem::try_inline_field_get_mono(
                                    layout,
                                    ov,
                                    cs.direct_reader.entry,
                                )
                            } {
                                unsafe {
                                    fast_mem::write_reg_raw(
                                        frame.native.regs.ptr,
                                        dst,
                                        val.tag,
                                        val.payload,
                                    );
                                }
                                sp_rem -= 1;
                                let next_sp = if sp_rem == 0 {
                                    unsafe { refill_or_poll_safepoint(env, sp_init) }
                                } else {
                                    pack_sp(sp_rem, sp_init)
                                };
                                return (pc_idx + 1, next_sp);
                            }
                        }
                    }
                }
            }

            let unresolved = layout.unresolved_token;
            let slot = self.call_plans.get(usize::from(site));
            let cached = slot
                .map(|s| s.load(Ordering::Relaxed))
                .unwrap_or(core::ptr::null_mut());
            let target_plan = if !cached.is_null() {
                Some(unsafe { &*cached })
            } else {
                let token = if !cs.token_ptr.is_null() {
                    unsafe { (&*cs.token_ptr.cast::<AtomicU32>()).load(Ordering::Relaxed) }
                } else {
                    cs.method_id
                };
                if token != unresolved {
                    let plan = unsafe { env.engine.plan_by_fn_id(env.thread, env.module, token) };
                    if let (Some(p), Some(s)) = (plan, slot) {
                        s.store(core::ptr::from_ref(p).cast_mut(), Ordering::Relaxed);
                    }
                    plan
                } else {
                    None
                }
            };
            if let Some(target_plan) = target_plan {
                if unsafe { target_plan.call_barriers_clear() }
                    && target_plan.has_direct_field_reader == 0
                    && target_plan.forward_token == unresolved
                {
                    if let Some(ret) = target_plan.scalar_return.as_deref() {
                        if let Some(val) = ret.evaluate(regs_slice, args_slice) {
                            unsafe {
                                fast_mem::write_reg_raw(
                                    frame.native.regs.ptr,
                                    dst,
                                    val.tag,
                                    val.payload,
                                );
                            }
                            sp_rem -= 1;
                            let next_sp = if sp_rem == 0 {
                                unsafe { refill_or_poll_safepoint(env, sp_init) }
                            } else {
                                pack_sp(sp_rem, sp_init)
                            };
                            return (pc_idx + 1, next_sp);
                        }
                    }
                    if let Some(append_site) = target_plan.append.as_deref() {
                        if unsafe { append_site.try_append(layout, regs_slice, args_slice) } {
                            if let Some(cf) = self.call_fasts.get(usize::from(site)) {
                                if cf.recv != CALL_FAST_INELIGIBLE
                                    && cf.mono.load(Ordering::Relaxed) == MONO_EMPTY
                                {
                                    let mono = append_site.fast_mono_word();
                                    let target_ir = unsafe { &*target_plan.ir };
                                    if mono != 0
                                        && mono != MONO_EMPTY
                                        && !target_ir.call_init_ready_ptr.is_null()
                                        && !target_ir.barrier_epoch_ptr.is_null()
                                        && !target_ir.symbol_ambiguity_ptr.is_null()
                                    {
                                        cf.ready_ptr.store(
                                            target_ir
                                                .call_init_ready_ptr
                                                .cast::<AtomicU32>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.epoch_ptr.store(
                                            target_ir
                                                .barrier_epoch_ptr
                                                .cast::<AtomicU32>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.amb_ptr.store(
                                            target_ir
                                                .symbol_ambiguity_ptr
                                                .cast::<AtomicBool>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.kind.store(CALL_FAST_APPEND, Ordering::Relaxed);
                                        cf.mono.store(mono, Ordering::Release);
                                    }
                                }
                            }
                            unsafe {
                                fast_mem::write_reg_raw(
                                    frame.native.regs.ptr,
                                    dst,
                                    value_tag::NULL,
                                    0,
                                );
                            }
                            sp_rem -= 1;
                            let next_sp = if sp_rem == 0 {
                                unsafe { refill_or_poll_safepoint(env, sp_init) }
                            } else {
                                pack_sp(sp_rem, sp_init)
                            };
                            return (pc_idx + 1, next_sp);
                        }
                    }
                    if let Some(index_get) = target_plan.index_get.as_deref() {
                        if let Some(val) =
                            unsafe { index_get.try_get(layout, regs_slice, args_slice) }
                        {
                            if let Some(cf) = self.call_fasts.get(usize::from(site)) {
                                if cf.recv != CALL_FAST_INELIGIBLE
                                    && cf.mono.load(Ordering::Relaxed) == MONO_EMPTY
                                {
                                    let mono = index_get.fast_mono_word();
                                    let target_ir = unsafe { &*target_plan.ir };
                                    if mono != 0
                                        && mono != MONO_EMPTY
                                        && !target_ir.call_init_ready_ptr.is_null()
                                        && !target_ir.barrier_epoch_ptr.is_null()
                                        && !target_ir.symbol_ambiguity_ptr.is_null()
                                    {
                                        cf.ready_ptr.store(
                                            target_ir
                                                .call_init_ready_ptr
                                                .cast::<AtomicU32>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.epoch_ptr.store(
                                            target_ir
                                                .barrier_epoch_ptr
                                                .cast::<AtomicU32>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.amb_ptr.store(
                                            target_ir
                                                .symbol_ambiguity_ptr
                                                .cast::<AtomicBool>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        cf.kind.store(CALL_FAST_INDEX_GET, Ordering::Relaxed);
                                        cf.mono.store(mono, Ordering::Release);
                                    }
                                }
                            }
                            unsafe {
                                fast_mem::write_reg_raw(
                                    frame.native.regs.ptr,
                                    dst,
                                    val.tag,
                                    val.payload,
                                );
                            }
                            sp_rem -= 1;
                            let next_sp = if sp_rem == 0 {
                                unsafe { refill_or_poll_safepoint(env, sp_init) }
                            } else {
                                pack_sp(sp_rem, sp_init)
                            };
                            return (pc_idx + 1, next_sp);
                        }
                    }
                    if !env.has_opt_engine {
                        flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
                        let outcome = unsafe {
                            exec_function_from_regs(
                                env.engine,
                                env.thread,
                                env.module,
                                target_plan,
                                regs_slice,
                                args_slice,
                                AbiOpaqueSpan::EMPTY,
                                cs.linear_offset,
                            )
                        };
                        let (fresh_rem, fresh_init) = load_safepoint_batch(env.safepoint_slot);
                        match outcome.kind {
                            AbiOutcomeKind::ReturnedValue => {
                                unsafe {
                                    fast_mem::write_reg_raw(
                                        frame.native.regs.ptr,
                                        dst,
                                        outcome.value.tag,
                                        outcome.value.payload,
                                    );
                                }
                                return (pc_idx + 1, pack_sp(fresh_rem, fresh_init));
                            }
                            AbiOutcomeKind::ReturnedVoid => {
                                unsafe {
                                    fast_mem::write_reg_raw(
                                        frame.native.regs.ptr,
                                        dst,
                                        value_tag::NULL,
                                        0,
                                    );
                                }
                                return (pc_idx + 1, pack_sp(fresh_rem, fresh_init));
                            }
                            _ => {
                                let step = apply_call_outcome(
                                    env.engine,
                                    env.thread,
                                    env.plan.func,
                                    env.ir,
                                    frame,
                                    usize::from(block),
                                    usize::from(ii),
                                    u32::from(dst),
                                    outcome,
                                );
                                let next_pc = match step {
                                    StepResult::Continue => pc_idx + 1,
                                    other => unsafe {
                                        self.finish_non_continue(
                                            env,
                                            usize::from(block),
                                            pc_idx,
                                            other,
                                        )
                                    },
                                };
                                return (next_pc, pack_sp(fresh_rem, fresh_init));
                            }
                        }
                    }
                }
            }
        }

        flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
        let res = unsafe {
            exec_call_site::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                &mut *env.frame,
                usize::from(block),
                usize::from(ii),
                u32::from(dst),
                u32::from(site),
            )
        };
        (sp_rem, sp_init) = load_safepoint_batch(env.safepoint_slot);
        let next_pc = match res {
            StepResult::Continue => pc_idx + 1,
            other => unsafe { self.finish_non_continue(env, usize::from(block), pc_idx, other) },
        };
        (next_pc, pack_sp(sp_rem, sp_init))
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    unsafe fn exec_vcall_bc(
        &self,
        env: &ExecEnv<'_>,
        packed_sp: u64,
        pc_idx: usize,
        dst: u16,
        obj: u16,
        site: u16,
        block: u16,
        ii: u16,
    ) -> (usize, u64) {
        let (sp_rem, sp_init) = unpack_sp(packed_sp);
        let vs = unsafe { &env.ir.vcall_sites()[usize::from(site)] };
        let layout = &env.engine.services.layout;

        if vs.has_forwarded_mta == 0 && vs.mta.len == 0 {
            let frame = unsafe { &mut *env.frame };
            let regs_slice = frame.regs();
            if let Some(&ov) = regs_slice.get(usize::from(obj)) {
                if vs.str_intrinsic != IrStrIntrinsic::None {
                    let args_slice = unsafe { vs.args.as_slice() };
                    let idx_ok = match vs.str_intrinsic {
                        IrStrIntrinsic::Length => Some(AbiValue::NULL),
                        IrStrIntrinsic::CharAt => args_slice
                            .first()
                            .and_then(|&r| regs_slice.get(r as usize))
                            .copied(),
                        IrStrIntrinsic::None => None,
                    };
                    if let Some(iv) = idx_ok {
                        if let Some(val) = unsafe {
                            fast_mem::try_inline_str_intrinsic(
                                layout,
                                env.thread,
                                vs.str_intrinsic,
                                ov,
                                iv,
                                false,
                            )
                        } {
                            unsafe {
                                fast_mem::write_reg_raw(
                                    frame.native.regs.ptr,
                                    dst,
                                    val.tag,
                                    val.payload,
                                );
                            }
                            return (pc_idx + 1, packed_sp);
                        }
                    }
                }
                if vs.args.len == 0
                    && ov.tag == value_tag::OBJECT
                    && !vs.field_reader_entry_ptr.is_null()
                {
                    if let Some(val) = unsafe {
                        fast_mem::try_inline_field_get_mono(layout, ov, vs.field_reader_entry_ptr)
                    } {
                        unsafe {
                            fast_mem::write_reg_raw(
                                frame.native.regs.ptr,
                                dst,
                                val.tag,
                                val.payload,
                            );
                        }
                        return (pc_idx + 1, packed_sp);
                    }
                }
                if ov.tag == value_tag::OBJECT && !vs.ic_ptr.is_null() {
                    if vs.args.len <= 1 && (vs.args.len == 0 || !vs.args.ptr.is_null()) {
                        if let Some(next_sp) = unsafe {
                            self.try_exec_vcall_leaf_bc(
                                env, vs, site, frame, ov, dst, sp_rem, sp_init,
                            )
                        } {
                            return (pc_idx + 1, next_sp);
                        }
                    }
                    if !env.has_opt_engine {
                        if let Some(fn_id) =
                            unsafe { z42_rs::engine::layout::try_inline_vcall_ic(layout, ov, vs.ic_ptr) }
                        {
                            if let Some(target_plan) =
                                unsafe { env.engine.plan_by_fn_id(env.thread, env.module, fn_id) }
                            {
                                let unresolved = layout.unresolved_token;
                                if target_plan.has_direct_field_reader == 0
                                    && (target_plan.method_flags & IR_METHOD_FLAG_VCALL_FORWARD)
                                        == 0
                                    && target_plan.forward_token == unresolved
                                {
                                    let args_slice = unsafe { vs.args.as_slice() };
                                    flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
                                    let outcome = unsafe {
                                        exec_function_from_receiver_regs(
                                            env.engine,
                                            env.thread,
                                            env.module,
                                            target_plan,
                                            ov,
                                            frame.regs(),
                                            args_slice,
                                            AbiOpaqueSpan::EMPTY,
                                            vs.linear_offset,
                                        )
                                    };
                                    let (fresh_rem, fresh_init) =
                                        load_safepoint_batch(env.safepoint_slot);
                                    match outcome.kind {
                                        AbiOutcomeKind::ReturnedValue => {
                                            unsafe {
                                                fast_mem::write_reg_raw(
                                                    frame.native.regs.ptr,
                                                    dst,
                                                    outcome.value.tag,
                                                    outcome.value.payload,
                                                );
                                            }
                                            return (pc_idx + 1, pack_sp(fresh_rem, fresh_init));
                                        }
                                        AbiOutcomeKind::ReturnedVoid => {
                                            unsafe {
                                                fast_mem::write_reg_raw(
                                                    frame.native.regs.ptr,
                                                    dst,
                                                    value_tag::NULL,
                                                    0,
                                                );
                                            }
                                            return (pc_idx + 1, pack_sp(fresh_rem, fresh_init));
                                        }
                                        _ => {
                                            let step = apply_call_outcome(
                                                env.engine,
                                                env.thread,
                                                env.plan.func,
                                                env.ir,
                                                frame,
                                                usize::from(block),
                                                usize::from(ii),
                                                u32::from(dst),
                                                outcome,
                                            );
                                            let next_pc = match step {
                                                StepResult::Continue => pc_idx + 1,
                                                other => unsafe {
                                                    self.finish_non_continue(
                                                        env,
                                                        usize::from(block),
                                                        pc_idx,
                                                        other,
                                                    )
                                                },
                                            };
                                            return (next_pc, pack_sp(fresh_rem, fresh_init));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
        let res = unsafe {
            exec_vcall_site(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                &mut *env.frame,
                usize::from(block),
                usize::from(ii),
                u32::from(dst),
                u32::from(obj),
                u32::from(site),
                false,
            )
        };
        let (fresh_rem, fresh_init) = load_safepoint_batch(env.safepoint_slot);
        let next_pc = match res {
            StepResult::Continue => pc_idx + 1,
            other => unsafe { self.finish_non_continue(env, usize::from(block), pc_idx, other) },
        };
        (next_pc, pack_sp(fresh_rem, fresh_init))
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    unsafe fn try_exec_vcall_leaf_bc(
        &self,
        env: &ExecEnv<'_>,
        vs: &z42_rs::engine::ir::IrVCallSite,
        site: u16,
        frame: &mut InterpFrame,
        ov: AbiValue,
        dst: u16,
        mut sp_rem: u32,
        sp_init: u32,
    ) -> Option<u64> {
        let layout = &env.engine.services.layout;
        let fn_id = unsafe { z42_rs::engine::layout::try_inline_vcall_ic(layout, ov, vs.ic_ptr) }?;
        let target_plan = unsafe { env.engine.plan_by_fn_id(env.thread, env.module, fn_id) }?;
        let leaf = target_plan.scalar_return.as_deref()?.vcall_leaf()?;
        let res = if vs.args.len == 0 {
            leaf.is_nullary().then_some(leaf.literal)?
        } else {
            if leaf.is_nullary() {
                return None;
            }
            let arg_reg = unsafe { *vs.args.ptr };
            let av = *frame.regs().get(arg_reg as usize)?;
            if av.tag != value_tag::I64 {
                return None;
            }
            leaf.eval(av.payload as i64)
        };
        if let Some(pic) = self.vcall_leaf_pics.get(usize::from(site)) {
            if pic.arg != VCALL_ARG_INELIGIBLE {
                if let Some(tid) = unsafe { fast_mem::object_type_id(layout, ov.payload) } {
                    if let Some(word) = leaf.pack_pic_word(tid) {
                        for slot in &pic.slots {
                            let cur = slot.load(Ordering::Relaxed);
                            if (cur as u32) == tid {
                                break;
                            }
                            if cur == VCALL_LEAF_PIC_EMPTY
                                && slot
                                    .compare_exchange(
                                        VCALL_LEAF_PIC_EMPTY,
                                        word,
                                        Ordering::Relaxed,
                                        Ordering::Relaxed,
                                    )
                                    .is_ok()
                            {
                                break;
                            }
                        }
                    }
                }
            }
        }
        unsafe {
            fast_mem::write_reg_raw(frame.native.regs.ptr, dst, value_tag::I64, res as u64);
        }
        sp_rem -= 1;
        let next_sp = if sp_rem == 0 {
            unsafe { refill_or_poll_safepoint(env, sp_init) }
        } else {
            pack_sp(sp_rem, sp_init)
        };
        Some(next_sp)
    }

    #[cold]
    #[inline(never)]
    unsafe fn poll_osr_backedge(
        &self,
        env: &ExecEnv<'_>,
        sp_rem: u32,
        sp_init: u32,
        target_pc: u32,
    ) -> bool {
        let frame = unsafe { &mut *env.frame };
        if frame.osr_threshold == OSR_THRESHOLD_UNSET {
            frame.osr_threshold = unsafe { init_osr_threshold_cold(env.engine, env.thread) };
            if frame.osr_threshold == 0 {
                return false;
            }
        }
        frame.back_edge_count = frame.back_edge_count.wrapping_add(1);
        if frame.back_edge_count == frame.osr_threshold {
            flush_safepoint_batch(env.safepoint_slot, sp_rem, sp_init);
            if let Ok(loop_header) = self.starts.binary_search(&target_pc) {
                if let Some(outcome) =
                    unsafe { try_osr_cold(env.engine, env.thread, env.plan, frame, loop_header) }
                {
                    env.outcome.set(outcome);
                    return true;
                }
            }
            frame.osr_threshold = 0;
        }
        false
    }

    #[cold]
    #[inline(never)]
    unsafe fn finish_non_continue(
        &self,
        env: &ExecEnv<'_>,
        block_idx: usize,
        pc_idx: usize,
        res: StepResult,
    ) -> usize {
        match res {
            StepResult::Continue => pc_idx + 1,
            StepResult::Thrown(exc) => {
                match unsafe {
                    callee_threw(
                        env.engine,
                        env.thread,
                        env.module,
                        env.plan,
                        &mut *env.frame,
                        block_idx,
                        exc,
                    )
                } {
                    Ok(Unwind::Catch(target_blk)) => self.starts[target_blk] as usize,
                    Ok(Unwind::Propagate(val)) => {
                        env.outcome.set(AbiExecOutcome::thrown(val));
                        COLD_RETURN
                    }
                    Err(()) => {
                        env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
                        COLD_RETURN
                    }
                }
            }
            StepResult::Suspended => {
                env.outcome.set(AbiExecOutcome::SUSPENDED);
                COLD_RETURN
            }
            StepResult::InternalError => {
                env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
                COLD_RETURN
            }
        }
    }

    #[inline(never)]
    unsafe fn exec_static_set_bc(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        val: u16,
        abs_insn: u32,
    ) -> usize {
        let layout = &env.engine.services.layout;
        if let IrInsn::StaticSet {
            cell_ptr,
            epoch_ptr,
            ..
        } = unsafe { *env.ir.insns_ptr.add(abs_insn as usize) }
        {
            let regs = unsafe { (*env.frame).native.regs.ptr };
            let vv = unsafe { *regs.add(usize::from(val)) };
            if unsafe { fast_mem::try_inline_static_set(layout, cell_ptr, epoch_ptr, vv) } {
                return pc_idx + 1;
            }
        }
        unsafe { self.exec_ir_cold(env, pc_idx) }
    }

    #[inline(never)]
    unsafe fn exec_const_str_bc(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        dst: u16,
        idx: u32,
    ) -> usize {
        let mut out = AbiValue::NULL;
        let st = unsafe {
            (env.engine.services.object.const_str)(env.thread, env.module, idx, &mut out)
        };
        if st == ComponentStatus::OK {
            let regs = unsafe { (*env.frame).native.regs.ptr };
            unsafe { fast_mem::write_reg_raw(regs, dst, out.tag, out.payload) };
            return pc_idx + 1;
        }
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let res = unsafe {
            take_exception_or_fatal(env.engine, env.thread, env.plan.func, block_idx, ii, st)
        };
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn exec_ir_cold(&self, env: &ExecEnv<'_>, pc_idx: usize) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let abs_insn = (unsafe { env.ir.blocks() }[block_idx].insns_start as usize) + ii;
        unsafe { self.exec_abs_ir_cold(env, pc_idx, block_idx, ii, abs_insn) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn exec_abs_ir_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        block_idx: usize,
        ii: usize,
        abs_insn: usize,
    ) -> usize {
        let insn = unsafe { &env.ir.insns()[abs_insn] };
        let reg_types = unsafe { env.ir.reg_types() };
        let res = unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                ii,
                insn,
            )
        };
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn exec_ir_then_jump_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        target_pc: usize,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let abs_insn = (unsafe { env.ir.blocks() }[block_idx].insns_start as usize) + ii;
        let insn = unsafe { &env.ir.insns()[abs_insn] };
        let reg_types = unsafe { env.ir.reg_types() };
        let res = unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                ii,
                insn,
            )
        };
        if matches!(res, StepResult::Continue) {
            unsafe { env.engine.services.check_safepoint(env.thread) };
            return target_pc;
        }
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, res) }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    unsafe fn exec_add_imm_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        dst: u16,
        src: u16,
        imm: i64,
        add_flags: u8,
        backedge_target: usize,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let vsrc = unsafe { *frame.native.regs.ptr.add(usize::from(src)) };
        let vimm = AbiValue::from_i64(imm);
        let (va, vb) = if (add_flags & ADD_FLAG_IMM_LHS) != 0 {
            (vimm, vsrc)
        } else {
            (vsrc, vimm)
        };
        let any_u64 = (add_flags & (ADD_FLAG_A_U64 | ADD_FLAG_B_U64)) != 0;
        let step = match add_numeric(va, vb, any_u64) {
            Ok(res) => {
                frame.set(u32::from(dst), res);
                StepResult::Continue
            }
            Err(ScalarError::FallbackToRuntime) => {
                let flags = add_flags & (ADD_FLAG_A_U64 | ADD_FLAG_B_U64);
                let mut out = AbiValue::NULL;
                let st = unsafe {
                    (env.engine.services.object.str_add)(
                        env.thread, env.module, va, vb, flags, &mut out,
                    )
                };
                if st == z42_abi::component::ComponentStatus::OK {
                    frame.set(u32::from(dst), out);
                    StepResult::Continue
                } else {
                    unsafe {
                        take_exception_or_fatal(
                            env.engine,
                            env.thread,
                            env.plan.func,
                            block_idx,
                            ii,
                            st,
                        )
                    }
                }
            }
            Err(e) => unsafe {
                raise_scalar_error(
                    env.engine,
                    env.thread,
                    env.module,
                    env.plan.func,
                    block_idx,
                    ii,
                    e,
                    false,
                )
            },
        };
        if matches!(step, StepResult::Continue) {
            if backedge_target != usize::MAX {
                unsafe { env.engine.services.check_safepoint(env.thread) };
                return backedge_target;
            }
            return pc_idx + 1;
        }
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, step) }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    unsafe fn exec_sub_imm_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        dst: u16,
        src: u16,
        imm: i64,
        a_u64: bool,
        backedge_target: usize,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let va = unsafe { *frame.native.regs.ptr.add(usize::from(src)) };
        let vb = AbiValue::from_i64(imm);
        let step = match sub_numeric(va, vb, a_u64) {
            Ok(res) => {
                frame.set(u32::from(dst), res);
                StepResult::Continue
            }
            Err(e) => unsafe {
                raise_scalar_error(
                    env.engine,
                    env.thread,
                    env.module,
                    env.plan.func,
                    block_idx,
                    ii,
                    e,
                    false,
                )
            },
        };
        if matches!(step, StepResult::Continue) {
            if backedge_target != usize::MAX {
                unsafe { env.engine.services.check_safepoint(env.thread) };
                return backedge_target;
            }
            return pc_idx + 1;
        }
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, step) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn exec_div_pow2_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        dst: u16,
        src: u16,
        shift: u8,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let va = unsafe { *frame.native.regs.ptr.add(usize::from(src)) };
        let vb = AbiValue::from_i64(1_i64 << shift);
        let step = match z42_rs::engine::scalar::div_numeric(va, vb, false) {
            Ok(res) => {
                frame.set(u32::from(dst), res);
                StepResult::Continue
            }
            Err(e) => unsafe {
                raise_scalar_error(
                    env.engine,
                    env.thread,
                    env.module,
                    env.plan.func,
                    block_idx,
                    ii,
                    e,
                    false,
                )
            },
        };
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, step) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn exec_bitand_imm_cold(&self, env: &ExecEnv<'_>, pc_idx: usize) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let _ = unsafe {
            raise_scalar_error(
                env.engine,
                env.thread,
                env.module,
                env.plan.func,
                usize::from(block_u16),
                usize::from(ii_u16),
                ScalarError::TypeMismatch,
                false,
            )
        };
        env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
        COLD_RETURN
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    unsafe fn exec_cmp_regs_branch_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        write_dst: u32,
        a: u16,
        b: u16,
        yes_pc: u32,
        no_pc: u32,
    ) -> usize {
        let regs = unsafe { (*env.frame).native.regs.ptr };
        let va = unsafe { *regs.add(usize::from(a)) };
        let vb = unsafe { *regs.add(usize::from(b)) };
        unsafe {
            self.exec_cmp_branch_cold(env, pc_idx, op_flags, write_dst, va, vb, yes_pc, no_pc)
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    unsafe fn exec_cmp_imm_branch_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        src: u16,
        imm: i16,
        yes_pc: u32,
        no_pc: u32,
    ) -> usize {
        let regs = unsafe { (*env.frame).native.regs.ptr };
        let vs = unsafe { *regs.add(usize::from(src)) };
        let imm_val = AbiValue::from_i64(i64::from(imm));
        let (orig_op, lhs, rhs) = if (op_flags & CMP_IMM_SWAPPED) != 0 {
            (flip_cmp_op(decode_cmp_op(op_flags)), imm_val, vs)
        } else {
            (decode_cmp_op(op_flags), vs, imm_val)
        };
        let unswapped_flags = (op_flags & !CMP_OP_MASK) | encode_cmp_op(orig_op);
        unsafe {
            self.exec_cmp_branch_cold(
                env,
                pc_idx,
                unswapped_flags,
                u32::MAX,
                lhs,
                rhs,
                yes_pc,
                no_pc,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    unsafe fn exec_cmp_branch_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        write_dst: u32,
        va: AbiValue,
        vb: AbiValue,
        yes_pc: u32,
        no_pc: u32,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let cond = match unsafe {
            eval_cmp_val(
                env.engine,
                env.thread,
                env.module,
                frame,
                decode_cmp_op(op_flags),
                va,
                vb,
                (op_flags & CMP_UNSIGNED) != 0,
            )
        } {
            Ok(c) => c,
            Err(msg) => {
                unsafe { locate_error(env.engine, env.thread, env.plan.func, block_idx, ii, &msg) };
                env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
                return COLD_RETURN;
            }
        };
        if write_dst != u32::MAX {
            frame.set(write_dst, AbiValue::from_bool(cond));
        }
        let (target_pc, is_back) = if cond {
            (yes_pc as usize, (op_flags & CMP_YES_BACKEDGE) != 0)
        } else {
            (no_pc as usize, (op_flags & CMP_NO_BACKEDGE) != 0)
        };
        if is_back {
            unsafe { env.engine.services.check_safepoint(env.thread) };
        }
        target_pc
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    unsafe fn exec_select_op_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        dst: u16,
        a: u16,
        b: u16,
        cmp_imm: i32,
        val_imm: i32,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let mode = op_flags & SELECT_MODE_MASK;
        let (orig_op, lhs, cmp_rhs) = if mode == SELECT_MODE_REG {
            let va = unsafe { *frame.native.regs.ptr.add(usize::from(a)) };
            let vb = unsafe { *frame.native.regs.ptr.add(usize::from(b)) };
            (decode_cmp_op(op_flags), va, vb)
        } else {
            let vs = unsafe { *frame.native.regs.ptr.add(usize::from(a)) };
            let imm_val = AbiValue::from_i64(i64::from(cmp_imm));
            if (op_flags & CMP_IMM_SWAPPED) != 0 {
                (flip_cmp_op(decode_cmp_op(op_flags)), imm_val, vs)
            } else {
                (decode_cmp_op(op_flags), vs, imm_val)
            }
        };
        let cond = match unsafe {
            eval_cmp_val(
                env.engine,
                env.thread,
                env.module,
                frame,
                orig_op,
                lhs,
                cmp_rhs,
                (op_flags & CMP_UNSIGNED) != 0,
            )
        } {
            Ok(c) => c,
            Err(msg) => {
                unsafe { locate_error(env.engine, env.thread, env.plan.func, block_idx, ii, &msg) };
                env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
                return COLD_RETURN;
            }
        };
        if !cond {
            return pc_idx + 1;
        }
        if mode == SELECT_MODE_IMM {
            frame.set(u32::from(dst), AbiValue::from_i64(i64::from(val_imm)));
            return pc_idx + 1;
        }
        if mode == SELECT_MODE_REG {
            let v = unsafe { *frame.native.regs.ptr.add(usize::from(val_imm as u16)) };
            frame.set(u32::from(dst), v);
            return pc_idx + 1;
        }
        let va = unsafe { *frame.native.regs.ptr.add(usize::from(dst)) };
        let vb = unsafe { *frame.native.regs.ptr.add(usize::from(b)) };
        let step = match add_numeric(va, vb, false) {
            Ok(res) => {
                frame.set(u32::from(dst), res);
                StepResult::Continue
            }
            Err(ScalarError::FallbackToRuntime) => {
                let mut out = AbiValue::NULL;
                let st = unsafe {
                    (env.engine.services.object.str_add)(
                        env.thread, env.module, va, vb, 0, &mut out,
                    )
                };
                if st == z42_abi::component::ComponentStatus::OK {
                    frame.set(u32::from(dst), out);
                    StepResult::Continue
                } else {
                    unsafe {
                        take_exception_or_fatal(
                            env.engine,
                            env.thread,
                            env.plan.func,
                            block_idx,
                            ii,
                            st,
                        )
                    }
                }
            }
            Err(e) => unsafe {
                raise_scalar_error(
                    env.engine,
                    env.thread,
                    env.module,
                    env.plan.func,
                    block_idx,
                    ii,
                    e,
                    false,
                )
            },
        };
        if matches!(step, StepResult::Continue) {
            return pc_idx + 1;
        }
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, step) }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    unsafe fn exec_add_imm_cmp_branch_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        idx: u16,
        step: i16,
        bound: u16,
        yes_pc: u16,
        no_pc: u16,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let frame = unsafe { &mut *env.frame };
        let va = unsafe { *frame.native.regs.ptr.add(usize::from(idx)) };
        let vb = AbiValue::from_i64(i64::from(step));
        let res = match add_numeric(va, vb, false) {
            Ok(v) => v,
            Err(e) => {
                let sr = unsafe {
                    raise_scalar_error(
                        env.engine,
                        env.thread,
                        env.module,
                        env.plan.func,
                        block_idx,
                        ii,
                        e,
                        false,
                    )
                };
                return unsafe { self.finish_non_continue(env, block_idx, pc_idx, sr) };
            }
        };
        frame.set(u32::from(idx), res);
        let vbound = unsafe { *frame.native.regs.ptr.add(usize::from(bound)) };
        unsafe {
            self.exec_cmp_branch_cold(
                env,
                pc_idx,
                op_flags,
                u32::MAX,
                res,
                vbound,
                u32::from(yes_pc),
                u32::from(no_pc),
            )
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn exec_array_get_pair_cold(&self, env: &ExecEnv<'_>, pc_idx: usize) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let abs_insn = (unsafe { env.ir.blocks() }[block_idx].insns_start as usize) + ii;
        let insns = unsafe { env.ir.insns() };
        let reg_types = unsafe { env.ir.reg_types() };
        let res1 = unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                ii,
                &insns[abs_insn],
            )
        };
        if !matches!(res1, StepResult::Continue) {
            return unsafe { self.finish_non_continue(env, block_idx, pc_idx, res1) };
        }
        let res2 = unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                ii + 1,
                &insns[abs_insn + 1],
            )
        };
        unsafe { self.finish_non_continue(env, block_idx, pc_idx, res2) }
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    unsafe fn exec_array_get_cmp_branch_cold(
        &self,
        env: &ExecEnv<'_>,
        pc_idx: usize,
        op_flags: u8,
        other_reg: Option<u16>,
        imm: i16,
        yes_pc: u16,
        no_pc: u16,
    ) -> usize {
        let (block_u16, ii_u16) = self.locs[pc_idx];
        let block_idx = usize::from(block_u16);
        let ii = usize::from(ii_u16);
        let abs_insn = (unsafe { env.ir.blocks() }[block_idx].insns_start as usize) + ii;
        let insns = unsafe { env.ir.insns() };
        let reg_types = unsafe { env.ir.reg_types() };
        let arr_get = &insns[abs_insn];
        let res1 = unsafe {
            exec_instr::<false>(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                env.ir,
                reg_types,
                &mut *env.frame,
                block_idx,
                ii,
                arr_get,
            )
        };
        if !matches!(res1, StepResult::Continue) {
            return unsafe { self.finish_non_continue(env, block_idx, pc_idx, res1) };
        }
        let IrInsn::ArrayGet { dst: t_reg, .. } = *arr_get else {
            unreachable!()
        };
        let frame = unsafe { &*env.frame };
        let va = unsafe { *frame.native.regs.ptr.add(t_reg as usize) };
        let vb = match other_reg {
            Some(r) => unsafe { *frame.native.regs.ptr.add(usize::from(r)) },
            None => AbiValue::from_i64(i64::from(imm)),
        };
        unsafe {
            self.exec_cmp_branch_cold(
                env,
                pc_idx,
                op_flags,
                u32::MAX,
                va,
                vb,
                u32::from(yes_pc),
                u32::from(no_pc),
            )
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn exec_throw_cold(
        &self,
        env: &ExecEnv<'_>,
        block_idx: usize,
        linear_offset: u32,
        reg: u16,
    ) -> usize {
        let frame = unsafe { &mut *env.frame };
        let val = unsafe { *frame.native.regs.ptr.add(usize::from(reg)) };
        match unsafe {
            throw_here(
                env.engine,
                env.thread,
                env.module,
                env.plan,
                frame,
                block_idx,
                linear_offset,
                val,
            )
        } {
            Ok(Unwind::Catch(target_blk)) => self.starts[target_blk] as usize,
            Ok(Unwind::Propagate(v)) => {
                env.outcome.set(AbiExecOutcome::thrown(v));
                COLD_RETURN
            }
            Err(()) => {
                env.outcome.set(AbiExecOutcome::INTERNAL_ERROR);
                COLD_RETURN
            }
        }
    }
}

#[cfg(test)]
#[path = "bytecode_tests.rs"]
mod bytecode_tests;
