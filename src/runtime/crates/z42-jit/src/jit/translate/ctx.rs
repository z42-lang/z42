//! `TxCtx` — the per-block translation context threaded through every
//! instruction handler.
//!
//! `translate_function` (mod.rs) builds one `TxCtx` per z42 block after the
//! function-wide prologue, then dispatches each instruction to a `tr_*` method
//! (in the category submodules `value` / `arith` / `compare` / `convert` /
//! `call` / `array` / `object` / `structs` / `control`). Splitting a single
//! 1770-line function into per-opcode methods needs the shared Cranelift state
//! (the `builder`, the block-local `cache`, the imported helper `FuncRef`s, the
//! hoisted loop-invariant maps, the per-block catch chain) carried in one place;
//! `TxCtx` is that place. The six former local macros (`ri!` / `str_val!` /
//! `regs_val!` / `check!` / `emit_dispatch_to_catch_or_return!` /
//! `emit_int_divrem!`) become inherent methods here — they can't move as free
//! macros because `macro_rules!` resolves captured identifiers at the definition
//! site, not the call site.

use super::*;
use cranelift_codegen::ir::{Block, FuncRef, Value};

/// Per-block translation context. `'a` bounds the borrows of function-wide state
/// (helper refs, promotion whitelist, hoisted maps) and the per-block catch
/// chain; `'b` is the Cranelift `FunctionBuilder`'s frontend lifetime.
pub(super) struct TxCtx<'a, 'b> {
    pub(super) builder: &'a mut FunctionBuilder<'b>,
    /// jit-unbox-regalloc Phase 2B block-local integer-scalar cache.
    pub(super) cache: &'a mut RegCache,
    pub(super) func: &'a Function,
    pub(super) layout: &'a z42_abi::jit::JitVmLayout,
    pub(super) promoted: &'a [bool],
    pub(super) cl_blocks: &'a [Block],
    pub(super) regs_base: Value,
    pub(super) frame_val: Value,
    pub(super) ctx_val: Value,
    pub(super) ptr: cranelift_codegen::ir::Type,
    pub(super) block_idx: usize,
    pub(super) instr_idx: usize,
    /// Wildcard single-covering-entry shortcut (unconditional jump on throw).
    pub(super) catch_info: Option<(Block, u32)>,
    /// All covering exception-table entries for this block, in source order.
    pub(super) catch_chain: &'a [(Block, u32, Option<(&'a str, *const core::ffi::c_void)>)],
    /// jit-inline-fastpaths: loop-invariant array (data_ptr, len, width).
    pub(super) hoisted_arrays: &'a std::collections::HashMap<u32, (Value, Value, Value)>,
    /// P1-4: field-IC guards hoisted into the entry block (`field_ic`).
    pub(super) hoisted_fields: &'a super::field_ic::HoistedFields,
    /// R3: loop-invariant REF / MIXED array (data_ptr, len, stride).
    pub(super) hoisted_ref_arrays: &'a std::collections::HashMap<u32, (Value, Value, Value)>,
    pub(super) hr_array_ref_data: FuncRef,
    /// perf-str-jit-intrinsics: translate-time view of call targets (`str_intrinsics`).
    pub(super) callees: &'a dyn crate::jit::compile::lookup::ForwardLookup,
    // ── imported helper FuncRefs (per-function; named identically to the
    //    `let hr_x = imp!(..)` locals so mod.rs constructs via field shorthand) ──
    pub(super) hr_const_i32: FuncRef,
    pub(super) hr_const_i64: FuncRef,
    pub(super) hr_const_f64: FuncRef,
    pub(super) hr_const_bool: FuncRef,
    pub(super) hr_const_char: FuncRef,
    pub(super) hr_const_null: FuncRef,
    pub(super) hr_const_str: FuncRef,
    pub(super) hr_copy: FuncRef,
    pub(super) hr_add: FuncRef,
    pub(super) hr_sub: FuncRef,
    pub(super) hr_mul: FuncRef,
    pub(super) hr_div: FuncRef,
    pub(super) hr_rem: FuncRef,
    pub(super) hr_eq: FuncRef,
    pub(super) hr_ne: FuncRef,
    pub(super) hr_lt: FuncRef,
    pub(super) hr_le: FuncRef,
    pub(super) hr_gt: FuncRef,
    pub(super) hr_ge: FuncRef,
    pub(super) hr_and: FuncRef,
    pub(super) hr_or: FuncRef,
    pub(super) hr_not: FuncRef,
    pub(super) hr_neg: FuncRef,
    pub(super) hr_bit_and: FuncRef,
    pub(super) hr_bit_or: FuncRef,
    pub(super) hr_bit_xor: FuncRef,
    pub(super) hr_bit_not: FuncRef,
    pub(super) hr_shl: FuncRef,
    pub(super) hr_shr: FuncRef,
    pub(super) hr_eq_str: FuncRef,
    pub(super) hr_add_str: FuncRef,
    pub(super) hr_to_str_u64: FuncRef,
    pub(super) hr_add_str_u64: FuncRef,
    pub(super) hr_str_concat: FuncRef,
    pub(super) hr_to_str: FuncRef,
    pub(super) hr_call: FuncRef,
    pub(super) hr_call_mta: FuncRef,
    pub(super) hr_builtin: FuncRef,
    pub(super) hr_native_module: FuncRef,
    pub(super) hr_array_new: FuncRef,
    pub(super) hr_array_new_lit: FuncRef,
    pub(super) hr_array_get: FuncRef,
    pub(super) hr_array_data: FuncRef,
    pub(super) hr_array_set: FuncRef,
    pub(super) hr_array_len: FuncRef,
    pub(super) hr_obj_new: FuncRef,
    pub(super) hr_typeof: FuncRef,
    pub(super) hr_field_get: FuncRef,
    pub(super) hr_field_set: FuncRef,
    pub(super) hr_vcall: FuncRef,
    pub(super) hr_vcall_mta: FuncRef,
    pub(super) hr_is_instance: FuncRef,
    pub(super) hr_as_cast: FuncRef,
    pub(super) hr_static_get: FuncRef,
    pub(super) hr_static_set: FuncRef,
    pub(super) hr_struct_alloc: FuncRef,
    pub(super) hr_struct_copy: FuncRef,
    pub(super) hr_struct_copy_dynamic: FuncRef,
    pub(super) hr_struct_field_get_prim: FuncRef,
    pub(super) hr_struct_field_set_prim: FuncRef,
    pub(super) hr_get_bool: FuncRef,
    pub(super) hr_throw: FuncRef,
    pub(super) hr_install_catch: FuncRef,
    pub(super) hr_match_catch_type: FuncRef,
    pub(super) hr_load_fn: FuncRef,
    pub(super) hr_mk_clos: FuncRef,
    pub(super) hr_call_indirect: FuncRef,
    pub(super) hr_default_of: FuncRef,
    pub(super) hr_method_type_arg: FuncRef,
    pub(super) hr_load_method_witness: FuncRef,
    pub(super) hr_method_struct_alloc: FuncRef,
    pub(super) hr_method_default: FuncRef,
    pub(super) hr_convert: FuncRef,
    pub(super) hr_check_safepoint_slow: FuncRef,
    pub(super) hr_fatal_pending: FuncRef,
}

impl<'a, 'b> TxCtx<'a, 'b> {
    /// Emit an i32 constant for a register index (former `ri!` macro).
    #[inline]
    pub(super) fn ri(&mut self, r: u32) -> Value {
        self.builder.ins().iconst(types::I32, r as i64)
    }

    /// Embed a `&str` as (ptr, len: i64) Cranelift constants (former `str_val!`).
    /// SAFETY: the string is 'static from the bytecode module (lives for the
    /// whole life of the code that bakes it).
    #[inline]
    pub(super) fn str_val(&mut self, s: &str) -> (Value, Value) {
        let bytes: &'static [u8] = unsafe {
            std::slice::from_raw_parts(s.as_ptr(), s.len())
        };
        let sptr = self.builder.ins().iconst(self.ptr, bytes.as_ptr() as i64);
        let slen = self.builder.ins().iconst(types::I64, bytes.len() as i64);
        (sptr, slen)
    }

    /// symbolic-struct-field-access P2：把字段序号路径 `&[u16]` 打成 (ptr, len) 常量。
    /// SAFETY: 同 `str_val` —— 指向的是模块函数体里的解码结果，其生命周期覆盖 JIT 代码。
    #[inline]
    pub(super) fn path_val(&mut self, path: &[u16]) -> (Value, Value) {
        let slice: &'static [u16] = unsafe {
            std::slice::from_raw_parts(path.as_ptr(), path.len())
        };
        let pptr = self.builder.ins().iconst(self.ptr, slice.as_ptr() as i64);
        let plen = self.builder.ins().iconst(types::I64, slice.len() as i64);
        (pptr, plen)
    }

    /// Pack a `&[u32]` of register indices into (ptr, len) constants (former
    /// `regs_val!`). SAFETY: as `str_val`.
    #[inline]
    pub(super) fn regs_val(&mut self, regs: &[u32]) -> (Value, Value) {
        let slice: &'static [u32] = unsafe {
            std::slice::from_raw_parts(regs.as_ptr(), regs.len())
        };
        let rptr = self.builder.ins().iconst(self.ptr, slice.as_ptr() as i64);
        let rlen = self.builder.ins().iconst(types::I64, slice.len() as i64);
        (rptr, rlen)
    }

    /// Continue in a fresh block if the guard succeeds.
    pub(super) fn continue_if(&mut self, cond: Value, otherwise: cranelift_codegen::ir::Block) {
        let next = self.builder.create_block();
        self.builder.ins().brif(cond, next, &[], otherwise, &[]);
        self.builder.switch_to_block(next);
    }

    /// After a helper call returning u8: branch to catch dispatch or return 1 on
    /// error (former `check!`). Blocks are NOT sealed here; `seal_all_blocks()`
    /// runs once after all edges are established.
    #[inline]
    pub(super) fn check(&mut self, ret: Value) {
        let ok_blk  = self.builder.create_block();
        let exc_blk = self.builder.create_block();
        self.builder.ins().brif(ret, exc_blk, &[], ok_blk, &[]);
        self.builder.switch_to_block(exc_blk);
        self.dispatch_to_catch_or_return();
        self.builder.switch_to_block(ok_blk);
    }

    /// Emit the exception dispatch: wildcard fast-path jump, typed/multi-catch
    /// probe chain, or return-1 propagation (former
    /// `emit_dispatch_to_catch_or_return!`). catch-by-generic-type .
    pub(super) fn dispatch_to_catch_or_return(&mut self) {
        if self.catch_info.is_some() || !self.catch_chain.is_empty() {
            // A fatal VM error (stack overflow) unwinds past every handler,
            // `finally` included — see `stack_guard`.
            let inst = self.builder.ins().call(self.hr_fatal_pending, &[self.frame_val, self.ctx_val]);
            let fatal = self.builder.inst_results(inst)[0];
            let out_blk = self.builder.create_block();
            let go_blk = self.builder.create_block();
            self.builder.ins().brif(fatal, out_blk, &[], go_blk, &[]);
            self.builder.switch_to_block(out_blk);
            let one = self.builder.ins().iconst(types::I8, 1);
            self.builder.ins().return_(&[one]);
            self.builder.switch_to_block(go_blk);
        }
        if let Some((catch_cl, catch_reg)) = self.catch_info {
            let creg = self.ri(catch_reg);
            self.builder.ins().call(self.hr_install_catch, &[self.frame_val, self.ctx_val, creg]);
            self.builder.ins().jump(catch_cl, &[]);
        } else if !self.catch_chain.is_empty() {
            let mut closed_by_wildcard = false;
            // Clone the (Copy) entries out first so the loop doesn't hold a borrow
            // of `self.catch_chain` while calling `&mut self` methods.
            let chain: Vec<(Block, u32, Option<(&str, *const core::ffi::c_void)>)> = self.catch_chain.to_vec();
            for (catch_cl, catch_reg, ty) in chain {
                match ty {
                    None => {
                        let creg = self.ri(catch_reg);
                        self.builder.ins().call(self.hr_install_catch, &[self.frame_val, self.ctx_val, creg]);
                        self.builder.ins().jump(catch_cl, &[]);
                        closed_by_wildcard = true;
                        break;
                    }
                    Some((t, key)) => {
                        let (tptr, tlen) = self.str_val(t);
                        // The row's key cell lives in the function's exception table, as long as the code.
                        let kp = self.builder.ins().iconst(self.ptr, key as i64);
                        let inst = self.builder.ins().call(self.hr_match_catch_type, &[self.frame_val, self.ctx_val, tptr, tlen, kp]);
                        let m = self.builder.inst_results(inst)[0];
                        let take_blk = self.builder.create_block();
                        let next_blk = self.builder.create_block();
                        self.builder.ins().brif(m, take_blk, &[], next_blk, &[]);
                        self.builder.switch_to_block(take_blk);
                        let creg = self.ri(catch_reg);
                        self.builder.ins().call(self.hr_install_catch, &[self.frame_val, self.ctx_val, creg]);
                        self.builder.ins().jump(catch_cl, &[]);
                        self.builder.switch_to_block(next_blk);
                    }
                }
            }
            if !closed_by_wildcard {
                let one = self.builder.ins().iconst(types::I8, 1);
                self.builder.ins().return_(&[one]);
            }
        } else {
            let one = self.builder.ins().iconst(types::I8, 1);
            self.builder.ins().return_(&[one]);
        }
    }

    /// Emit native integer `sdiv`/`srem` with a cold guard routing `b ∈ {0,-1}`
    /// to the scalar helper (former `emit_int_divrem!`). `hr_fn` is `hr_div` or
    /// `hr_rem`. SEMANTICS anchor: see mod.rs / `crate::exec::ops::scalar` (INT_DIV_ZERO,
    /// INT_DIV_GUARD).
    pub(super) fn emit_int_divrem(&mut self, dst: u32, a: u32, b: u32, hr_fn: FuncRef, is_div: bool, unsigned: bool) {
        let a_addr = reg_addr(self.builder, self.regs_base, a);
        let b_addr = reg_addr(self.builder, self.regs_base, b);
        let ai = load_payload_i64(self.builder, a_addr);
        let bi = load_payload_i64(self.builder, b_addr);
        // fix-u64-semantics: u64 域除法没有 `MIN / -1` 问题（u64::MAX / u64::MAX
        // wrapping 无溢出），危险 divisor 只剩 `0`；signed 域维持 `b ∈ {0,-1}`
        // （`b + 1 <=u 1` 一条比较覆盖两值）。冷路由都交给 helper（u64 域除零
        // 由 `jit_div`/`jit_rem` 的零检查抛同一 `Std.DivideByZeroException`）。
        let danger = if unsigned {
            self.builder.ins().icmp_imm_s(IntCC::Equal, bi, 0)
        } else {
            let bp1 = self.builder.ins().iadd_imm_s(bi, 1);
            self.builder.ins().icmp_imm_s(IntCC::UnsignedLessThanOrEqual, bp1, 1)
        };
        let cold_blk = self.builder.create_block();
        let fast_blk = self.builder.create_block();
        let done_blk = self.builder.create_block();
        self.builder.ins().brif(danger, cold_blk, &[], fast_blk, &[]);
        // cold: reuse the helper (throw on 0 / interp-parity on -1).
        self.builder.switch_to_block(cold_blk);
        let d = self.ri(dst); let av = self.ri(a); let bv = self.ri(b);
        let cinst = self.builder.ins().call(hr_fn, &[self.frame_val, self.ctx_val, d, av, bv]);
        let cret = self.builder.inst_results(cinst)[0];
        self.check(cret);
        self.builder.ins().jump(done_blk, &[]);
        // fast: native div/rem at i64 width — SEMANTICS: `scalar::int_div` /
        // `int_rem`（signed）或 `scalar::uint_div` / `uint_rem`（fix-u64-semantics，
        // u64 位域）。
        self.builder.switch_to_block(fast_blk);
        let q = match (is_div, unsigned) {
            (true,  false) => self.builder.ins().sdiv(ai, bi),
            (false, false) => self.builder.ins().srem(ai, bi),
            (true,  true)  => self.builder.ins().udiv(ai, bi),
            (false, true)  => self.builder.ins().urem(ai, bi),
        };
        let d_addr = reg_addr(self.builder, self.regs_base, dst);
        store_const_tag(self.builder, d_addr, TAG_I64, q);
        self.builder.ins().jump(done_blk, &[]);
        self.builder.switch_to_block(done_blk);
    }
}
