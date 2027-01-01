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

use z42_abi::component::ComponentStatus;
use z42_abi::types::{
    type_tag, value_tag, AbiExecOutcome, AbiOutcomeKind, AbiValue, ModuleHandle, ThreadHandle,
};
use z42_rs::engine::append::{GuardedAppend, MONO_EMPTY};
use z42_rs::engine::guarded_hash::GuardedHashLookup;
use z42_rs::engine::index_get::GuardedIndexGet;
use z42_rs::engine::ir::{
    IrAuxSite, IrBlock, IrFunction, IrInsn, IrStrIntrinsic, IrTerm, IrType, IR_METHOD_FLAG_SRET,
    IR_METHOD_FLAG_VCALL_FORWARD,
};
use z42_rs::engine::scalar::{
    add_numeric, eval_cmp_i64, eval_cmp_primitive, int_div, int_rem, int_result, numeric_result, pair_u64, reg_is_u64,
    shift_left, shift_right, sub_numeric, uint_div, uint_rem, wrap_int, CmpOp, IntLeafOp, ScalarError,
    ScalarIntLeaf, PIC_OP_ADD, PIC_OP_BIT_AND, PIC_OP_BIT_OR, PIC_OP_BIT_XOR, PIC_OP_CONST,
    PIC_OP_EQ_I64, PIC_OP_IDENTITY, PIC_OP_MUL, PIC_OP_REVERSE_SUB, VCALL_LEAF_PIC_EMPTY,
    VCALL_LEAF_PIC_SLOTS,
};

use crate::fusion::SuperInsn;
use crate::runtime::frame::InterpFrame;
#[cfg(not(target_arch = "wasm32"))]
use crate::runtime::frame::OSR_THRESHOLD_UNSET;
use crate::runtime::{BaselineEngine, PreparedPlan};

use super::instr::{apply_call_outcome, exec_call_site, exec_instr, exec_vcall_site, StepResult};
use super::{
    callee_threw, eval_cmp_val, exec_function_from_receiver_regs_nested,
    exec_function_from_regs_nested,
    fast_mem, locate_error, raise_scalar_error, report_error,
    run_ref_writebacks_slow, take_exception_or_fatal, throw_here, Unwind,
};
#[cfg(not(target_arch = "wasm32"))]
use super::{init_osr_threshold_cold, try_osr_cold};

mod analysis;
mod block_tail;
mod flow;
mod dom;
mod if_convert;
mod lower;
mod call_ic;
mod call_tail;
mod cold;
mod counted_loop;
mod counted_loop_call;
mod counted_loop_ext;
mod counted_loop_wave3;
mod dispatch;
mod dispatch_helpers;
mod obj_new_ic;
mod op;
mod self_rec;
mod self_rec_meta;
#[cfg(feature = "opcode-profile")]
mod profile;
mod prepare;
mod prepare_helpers;
mod relocation;

use dispatch_helpers::{load_safepoint_batch, pack_sp, unpack_sp};
pub(super) use dispatch_helpers::flush_packed_safepoint;
use op::*;
pub(crate) use op::Program;

#[cfg(test)]
#[path = "../bytecode_tests.rs"]
mod bytecode_tests;
