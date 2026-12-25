//! Native inline `VCall` field-reader IC and 4-slot scalar-leaf PIC (0-arg & 1-arg).

use super::ctx::TxCtx;
use super::field_ic::{FIELD_IC_SUPPORTED, InlineCell};
use super::reg_access::TAG_OBJECT;
use super::*;
use core::ffi::c_void;
use cranelift_codegen::ir::{Block, BlockArg, Value as CValue};
use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span, IrType};

impl<'a, 'b> TxCtx<'a, 'b> {
    /// Emit inline monomorphic field-reader and/or 4-slot scalar-leaf PIC for `VCall`.
    ///
    /// - 0-arg (`args.len == 0`): checks the monomorphic field reader first (zero extra cost
    ///   for field getters), then probes the 4-slot `Const` leaf PIC reusing the loaded `tid`.
    /// - 1-arg (`args.len == 1`): probes the 4-slot unary integer leaf PIC (`Add`/normalized `Sub`
    ///   on the fast branch, other pure integer ops out-of-line) without entering `jit_vcall`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_virtual_call_ic(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        mta: AbiOpaqueSpan,
        ic_ptr: *const c_void,
        field_reader_entry_ptr: *const c_void,
        linear_offset: u32,
    ) {
        if !FIELD_IC_SUPPORTED || mta.len != 0 {
            return self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        }
        let args_slice = unsafe { args.as_slice() };
        match args_slice {
            [] => self.emit_nullary_vcall_ic(
                dst,
                obj,
                method,
                args,
                mta,
                ic_ptr,
                field_reader_entry_ptr,
                linear_offset,
            ),
            [arg0] => self.emit_unary_vcall_leaf_pic(
                dst,
                obj,
                *arg0,
                method,
                args,
                mta,
                ic_ptr,
                linear_offset,
            ),
            _ => {
                if !ic_ptr.is_null() && self.can_emit_vcall_direct_ic(dst, obj, args_slice) {
                    self.emit_vcall_direct_ic(dst, obj, method, args, ic_ptr, linear_offset);
                } else {
                    self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
                }
            }
        }
    }

    fn alloc_vcall_leaf_pic(&mut self) -> *const core::sync::atomic::AtomicU64 {
        use core::sync::atomic::AtomicU64;
        use z42_rs::engine::scalar::{VCALL_LEAF_PIC_EMPTY, VCALL_LEAF_PIC_SLOTS};
        let pic = Box::new([const { AtomicU64::new(VCALL_LEAF_PIC_EMPTY) }; VCALL_LEAF_PIC_SLOTS]);
        let ptr = pic.as_ptr();
        self.ics.vcall_leaf_pics.push(pic);
        ptr
    }

    pub(super) fn emit_store_i64_dst(&mut self, dst_reg: u32, payload: CValue) {
        if self.promoted.get(dst_reg as usize).copied().unwrap_or(false) {
            write_promoted(self.builder, self.reg_types, dst_reg, payload);
        } else {
            let dst_addr = reg_addr(self.builder, self.regs_base, dst_reg);
            store_const_tag(self.builder, dst_addr, TAG_I64, payload);
        }
    }

    fn emit_vcall_leaf_pic_probe(
        &mut self,
        tid32: CValue,
        pic_ptr: *const core::sync::atomic::AtomicU64,
        hit_blk: Block,
        miss_blk: Block,
    ) {
        use z42_rs::engine::scalar::VCALL_LEAF_PIC_SLOTS;
        const _: () = assert!(VCALL_LEAF_PIC_SLOTS == 4);
        let flags = MemFlagsData::trusted();
        let pic_val = self.builder.ins().iconst(self.ptr, pic_ptr as i64);
        let check_23 = self.builder.create_block();
        self.builder.set_cold_block(check_23);

        // Hot fast path covers 1-type (monomorphic) and 2-type (bimorphic) sites with
        // a single branchless `select` over slots 0..2 (same 16B line, zero per-slot
        // branch mispredictions on 2-type sites). Slots are populated 0→1→2→3 and every
        // populated word has a non-zero opcode in bits 32..35, so `w != 0` guards against
        // `tid32 == 0` matching an empty slot (`VCALL_LEAF_PIC_EMPTY == 0`).
        let w0 = self.builder.ins().load(types::I64, flags, pic_val, 0);
        let w1 = self.builder.ins().load(types::I64, flags, pic_val, 8);
        let t0 = self.builder.ins().ireduce(types::I32, w0);
        let t1 = self.builder.ins().ireduce(types::I32, w1);
        let m0 = self.builder.ins().icmp(IntCC::Equal, t0, tid32);
        let m1 = self.builder.ins().icmp(IntCC::Equal, t1, tid32);
        let w01 = self.builder.ins().select(m0, w0, w1);
        let any01 = self.builder.ins().bor(m0, m1);
        let nz01 = self.builder.ins().icmp_imm_u(IntCC::NotEqual, w01, 0);
        let hit01 = self.builder.ins().band(any01, nz01);
        self.builder
            .ins()
            .brif(hit01, hit_blk, &[BlockArg::Value(w01)], check_23, &[]);

        // Cold 3-4 type polymorphic path: branchless `select` over slots 2..4.
        self.builder.switch_to_block(check_23);
        let w2 = self.builder.ins().load(types::I64, flags, pic_val, 16);
        let w3 = self.builder.ins().load(types::I64, flags, pic_val, 24);
        let t2 = self.builder.ins().ireduce(types::I32, w2);
        let t3 = self.builder.ins().ireduce(types::I32, w3);
        let m2 = self.builder.ins().icmp(IntCC::Equal, t2, tid32);
        let m3 = self.builder.ins().icmp(IntCC::Equal, t3, tid32);
        let w23 = self.builder.ins().select(m2, w2, w3);
        let any23 = self.builder.ins().bor(m2, m3);
        let nz23 = self.builder.ins().icmp_imm_u(IntCC::NotEqual, w23, 0);
        let hit23 = self.builder.ins().band(any23, nz23);
        self.builder
            .ins()
            .brif(hit23, hit_blk, &[BlockArg::Value(w23)], miss_blk, &[]);
    }

    /// Fast 1-compare 4-slot PIC probe when the expected 64-bit packed PIC word is a
    /// compile-time constant (e.g. primitive `i64` `PIC_OP_IDENTITY` or `PIC_OP_EQ_I64`,
    /// both with `literal == 0`). Checks slot 0 inline and falls back to a cold polymorphic
    /// scan over slots `1..4` before branching to `miss_blk`.
    fn emit_vcall_leaf_pic_exact_word(
        &mut self,
        want_word: u64,
        pic_ptr: *const core::sync::atomic::AtomicU64,
        hit_blk: Block,
        miss_blk: Block,
    ) {
        use z42_rs::engine::scalar::VCALL_LEAF_PIC_SLOTS;
        const _: () = assert!(VCALL_LEAF_PIC_SLOTS == 4);
        let flags = MemFlagsData::trusted();
        let pic_val = self.builder.ins().iconst(self.ptr, pic_ptr as i64);
        let want = self.builder.ins().iconst(types::I64, want_word as i64);
        let poly_blk = self.builder.create_block();
        self.builder.set_cold_block(poly_blk);

        let w0 = self.builder.ins().load(types::I64, flags, pic_val, 0);
        let m0 = self.builder.ins().icmp(IntCC::Equal, w0, want);
        self.builder.ins().brif(m0, hit_blk, &[], poly_blk, &[]);

        self.builder.switch_to_block(poly_blk);
        let w1 = self.builder.ins().load(types::I64, flags, pic_val, 8);
        let w2 = self.builder.ins().load(types::I64, flags, pic_val, 16);
        let w3 = self.builder.ins().load(types::I64, flags, pic_val, 24);
        let m1 = self.builder.ins().icmp(IntCC::Equal, w1, want);
        let m2 = self.builder.ins().icmp(IntCC::Equal, w2, want);
        let m3 = self.builder.ins().icmp(IntCC::Equal, w3, want);
        let m12 = self.builder.ins().bor(m1, m2);
        let any_poly = self.builder.ins().bor(m12, m3);
        self.builder
            .ins()
            .brif(any_poly, hit_blk, &[], miss_blk, &[]);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_nullary_vcall_ic(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        mta: AbiOpaqueSpan,
        ic_ptr: *const c_void,
        field_reader_entry_ptr: *const c_void,
        linear_offset: u32,
    ) {
        let cell = InlineCell::of_reg(self.reg_types, dst, self.layout);
        let has_field_ic = !field_reader_entry_ptr.is_null() && cell.is_some();
        let has_const_pic = !ic_ptr.is_null()
            && self
                .reg_types
                .get(dst as usize)
                .copied()
                .is_some_and(IrType::is_integer);
        if !has_field_ic && !has_const_pic {
            return self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        }
        let pic_ptr = has_const_pic.then(|| self.alloc_vcall_leaf_pic());

        let prim_tid = self.layout.vcall_prim_i64_id;
        let has_prim_i64_pic =
            pic_ptr.is_some() && prim_tid != 0 && prim_tid != self.layout.unresolved_token;
        let prim_id_word =
            (prim_tid as u64) | (z42_rs::engine::scalar::PIC_OP_IDENTITY << 32);

        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        let flags = MemFlagsData::trusted();

        let obj_prom_int = self.is_promoted(obj)
            && self
                .reg_types
                .get(obj as usize)
                .copied()
                .is_some_and(IrType::is_integer);
        if obj_prom_int {
            if let Some(pic_ptr) = pic_ptr.filter(|_| has_prim_i64_pic) {
                let recv_pay = read_promoted(self.builder, obj);
                let hit_blk = self.builder.create_block();
                self.emit_vcall_leaf_pic_exact_word(prim_id_word, pic_ptr, hit_blk, slow);

                self.builder.switch_to_block(hit_blk);
                self.emit_store_i64_dst(dst, recv_pay);
                self.builder.ins().jump(done, &[]);

                self.builder.switch_to_block(slow);
                self.builder.set_cold_block(slow);
                self.emit_vcall_leaf_helper(dst, obj, method, args, ic_ptr, linear_offset, pic_ptr);
                self.builder.ins().jump(done, &[]);
                self.builder.switch_to_block(done);
                return;
            }
            return self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        }

        let forwarded = self.prev_tagged_reg.filter(|&(r, _, _)| r == obj);
        let (tag, fwd_payload) = if let Some((_, fwd_tag, fwd_pay)) = forwarded {
            (fwd_tag, Some(fwd_pay))
        } else {
            let obj_addr = reg_addr(self.builder, self.regs_base, obj);
            (load_tag(self.builder, obj_addr), None)
        };
        let is_obj = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, tag, TAG_OBJECT as i64);
        let obj_blk = self.builder.create_block();
        let non_obj_blk = if has_prim_i64_pic {
            self.builder.create_block()
        } else {
            slow
        };
        self.builder
            .ins()
            .brif(is_obj, obj_blk, &[], non_obj_blk, &[]);
        self.builder.switch_to_block(obj_blk);

        let bits = match fwd_payload {
            Some(pay) => pay,
            None => {
                let obj_addr = reg_addr(self.builder, self.regs_base, obj);
                load_payload_i64(self.builder, obj_addr)
            }
        };
        let hdr = super::object_layout::mask_object_header(self.builder, &self.layout, bits);
        let tid64 = super::object_layout::load_object_type_id_u64(self.builder, &self.layout, hdr);

        let use_direct_ic = !ic_ptr.is_null() && self.can_emit_vcall_direct_ic(dst, obj, &[]);
        let can_guarded_field = use_direct_ic
            && self.in_loop[self.block_idx]
            && self
                .reg_types
                .get(dst as usize)
                .copied()
                .is_some_and(|t| {
                    matches!(
                        t,
                        IrType::Bool | IrType::I32 | IrType::I64 | IrType::F64 | IrType::Str
                    )
                });
        let has_after_field = pic_ptr.is_some() || use_direct_ic;

        if let (true, Some(cell)) = (has_field_ic, cell) {
            let icp = self
                .builder
                .ins()
                .iconst(self.ptr, field_reader_entry_ptr as i64);
            let entry_word = self.builder.ins().load(types::I64, flags, icp, 0);
            let masked = self
                .builder
                .ins()
                .band_imm_s(entry_word, self.layout.field_ic_guard_mask as i64);
            let tid_hi = self.builder.ins().ishl_imm_u(tid64, 32);
            let want = self
                .builder
                .ins()
                .bor_imm_u(tid_hi, cell.ic_kind(self.layout) as i64);
            let ok = self.builder.ins().icmp(IntCC::Equal, masked, want);
            let field_hit = self.builder.create_block();
            let field_miss = if has_after_field {
                self.builder.create_block()
            } else {
                slow
            };
            self.builder
                .ins()
                .brif(ok, field_hit, &[], field_miss, &[]);

            self.builder.switch_to_block(field_hit);
            let shifted = self
                .builder
                .ins()
                .ushr_imm_u(entry_word, self.layout.field_loc_offset_shift as i64);
            let off = self.builder.ins().band_imm_u(shifted, 0xFFFF);
            let addr = self.builder.ins().iadd(hdr, off);
            match cell {
                InlineCell::Prim(fk) => self.emit_primitive_field_load(fk, addr, dst),
                InlineCell::Ref => {
                    let _ = self.emit_ref_field_load(addr, dst, slow);
                }
            }
            self.builder.ins().jump(done, &[]);

            if has_after_field {
                self.builder.switch_to_block(field_miss);
            }
        }

        let guarded_ic_ptr = if can_guarded_field {
            let g_miss = self.builder.create_block();
            let gic = self.emit_guarded_field_probe_from_hdr(dst, hdr, tid64, g_miss, done);
            self.builder.switch_to_block(g_miss);
            gic
        } else {
            core::ptr::null()
        };

        if let Some(pic_ptr) = pic_ptr {
            let tid32 = self.builder.ins().ireduce(types::I32, tid64);
            let hit_blk = self.builder.create_block();
            self.builder.append_block_param(hit_blk, types::I64);
            let leaf_miss = if use_direct_ic {
                self.builder.create_block()
            } else {
                slow
            };
            self.emit_vcall_leaf_pic_probe(tid32, pic_ptr, hit_blk, leaf_miss);
            if use_direct_ic {
                self.builder.set_cold_block(leaf_miss);
                self.builder.switch_to_block(leaf_miss);
                let dst_int = self
                    .reg_types
                    .get(dst as usize)
                    .copied()
                    .is_some_and(IrType::is_integer);
                let (expr_pic_ptr, direct_miss) = if dst_int {
                    let dm = self.builder.create_block();
                    let ep = self.emit_vcall_field_expr_pic_probe(dst, hdr, tid32, None, dm, done);
                    (ep, dm)
                } else {
                    (core::ptr::null(), leaf_miss)
                };
                if dst_int {
                    self.builder.set_cold_block(direct_miss);
                    self.builder.switch_to_block(direct_miss);
                }
                self.emit_vcall_direct_ic_with_tid(
                    dst,
                    obj,
                    method,
                    args,
                    ic_ptr,
                    linear_offset,
                    tid32,
                    pic_ptr,
                    expr_pic_ptr,
                    guarded_ic_ptr,
                    done,
                    true,
                );
            }

            self.builder.switch_to_block(hit_blk);
            let w = self.builder.block_params(hit_blk)[0];
            let lit = self.builder.ins().sshr_imm_s(w, 36);
            self.emit_store_i64_dst(dst, lit);
            self.builder.ins().jump(done, &[]);

            if has_prim_i64_pic {
                self.builder.switch_to_block(non_obj_blk);
                let is_i64 = self
                    .builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, tag, TAG_I64 as i64);
                self.continue_if(is_i64, slow);
                let recv_pay = match fwd_payload {
                    Some(pay) => pay,
                    None => {
                        let obj_addr = reg_addr(self.builder, self.regs_base, obj);
                        load_payload_i64(self.builder, obj_addr)
                    }
                };
                let prim_hit = self.builder.create_block();
                self.emit_vcall_leaf_pic_exact_word(prim_id_word, pic_ptr, prim_hit, slow);

                self.builder.switch_to_block(prim_hit);
                self.emit_store_i64_dst(dst, recv_pay);
                self.builder.ins().jump(done, &[]);
            }
        } else if use_direct_ic {
            let tid32 = self.builder.ins().ireduce(types::I32, tid64);
            self.emit_vcall_direct_ic_with_tid(
                dst,
                obj,
                method,
                args,
                ic_ptr,
                linear_offset,
                tid32,
                core::ptr::null(),
                core::ptr::null(),
                guarded_ic_ptr,
                done,
                false,
            );
        }

        self.builder.switch_to_block(slow);
        self.builder.set_cold_block(slow);
        if let Some(pic_ptr) = pic_ptr {
            self.emit_vcall_leaf_helper(dst, obj, method, args, ic_ptr, linear_offset, pic_ptr);
        } else {
            self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        }
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_unary_vcall_eq_pic(
        &mut self,
        dst: u32,
        obj: u32,
        arg0: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
    ) {
        let forward = self.local_i + 1 == self.slice_len
            && is_typed(self.reg_types, dst, IrType::Bool);
        let store_mem = !forward
            || self
                .bool_mem_needed
                .get(dst as usize)
                .copied()
                .unwrap_or(true);

        let prim_tid = self.layout.vcall_prim_i64_id;
        let prim_eq_word = (prim_tid as u64) | (z42_rs::engine::scalar::PIC_OP_EQ_I64 << 32);
        let pic_ptr = self.alloc_vcall_leaf_pic();
        let slow = self.builder.create_block();
        let done = self.builder.create_block();
        if forward {
            self.builder.append_block_param(done, types::I8);
        }

        const _: () = assert!(TAG_I64 == 0);
        let obj_prom_int = self.is_promoted(obj)
            && self
                .reg_types
                .get(obj as usize)
                .copied()
                .is_some_and(IrType::is_integer);
        let arg_prom_int = self.is_promoted(arg0)
            && self
                .reg_types
                .get(arg0 as usize)
                .copied()
                .is_some_and(IrType::is_integer);

        let (obj_tag_opt, obj_pay) = if obj_prom_int {
            (None, read_promoted(self.builder, obj))
        } else if let Some((_, fwd_tag, fwd_pay)) = self.prev_tagged_reg.filter(|&(r, _, _)| r == obj)
        {
            (Some(fwd_tag), fwd_pay)
        } else {
            let addr = reg_addr(self.builder, self.regs_base, obj);
            (Some(load_tag(self.builder, addr)), load_payload_i64(self.builder, addr))
        };

        let (arg_tag_opt, arg_pay) = if arg_prom_int {
            (None, read_promoted(self.builder, arg0))
        } else {
            let addr = reg_addr(self.builder, self.regs_base, arg0);
            (Some(load_tag(self.builder, addr)), load_payload_i64(self.builder, addr))
        };

        match (obj_tag_opt, arg_tag_opt) {
            (Some(ot), Some(at)) => {
                let both = self.builder.ins().bor(ot, at);
                let ok = self.builder.ins().icmp_imm_s(IntCC::Equal, both, 0);
                self.continue_if(ok, slow);
            }
            (Some(t), None) | (None, Some(t)) => {
                let ok = self.builder.ins().icmp_imm_s(IntCC::Equal, t, 0);
                self.continue_if(ok, slow);
            }
            (None, None) => {}
        }

        let hit_blk = self.builder.create_block();
        self.emit_vcall_leaf_pic_exact_word(prim_eq_word, pic_ptr, hit_blk, slow);

        self.builder.switch_to_block(hit_blk);
        let eq = self.builder.ins().icmp(IntCC::Equal, obj_pay, arg_pay);
        if store_mem {
            let eq64 = self.builder.ins().uextend(types::I64, eq);
            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
            store_const_tag(self.builder, dst_addr, TAG_BOOL, eq64);
        }
        if forward {
            self.builder.ins().jump(done, &[BlockArg::Value(eq)]);
        } else {
            self.builder.ins().jump(done, &[]);
        }

        self.builder.switch_to_block(slow);
        self.builder.set_cold_block(slow);
        self.emit_vcall_leaf_helper(dst, obj, method, args, ic_ptr, linear_offset, pic_ptr);
        if forward {
            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
            let slow_b = load_payload(self.builder, dst_addr, types::I8);
            self.builder.ins().jump(done, &[BlockArg::Value(slow_b)]);
        } else {
            self.builder.ins().jump(done, &[]);
        }
        self.builder.switch_to_block(done);
        if forward {
            let res = self.builder.block_params(done)[0];
            self.pending_br_cond = Some((dst, res));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_unary_vcall_leaf_pic(
        &mut self,
        dst: u32,
        obj: u32,
        arg0: u32,
        method: AbiStr,
        args: AbiU32Span,
        mta: AbiOpaqueSpan,
        ic_ptr: *const c_void,
        linear_offset: u32,
    ) {
        use z42_rs::engine::scalar::{
            PIC_OP_ADD, PIC_OP_BIT_AND, PIC_OP_BIT_OR, PIC_OP_BIT_XOR, PIC_OP_MUL,
            PIC_OP_REVERSE_SUB,
        };
        let dst_ty = self.reg_types.get(dst as usize).copied();
        let arg_ty = self.reg_types.get(arg0 as usize).copied();
        if !ic_ptr.is_null()
            && dst_ty == Some(IrType::Bool)
            && arg_ty.is_some_and(|t| t.is_integer() || t == IrType::Unknown)
            && self.layout.vcall_prim_i64_id != 0
            && self.layout.vcall_prim_i64_id != self.layout.unresolved_token
        {
            return self.emit_unary_vcall_eq_pic(
                dst,
                obj,
                arg0,
                method,
                args,
                ic_ptr,
                linear_offset,
            );
        }
        let args_slice = unsafe { args.as_slice() };
        if !ic_ptr.is_null() && self.can_emit_vcall_direct_ic(dst, obj, args_slice) {
            if dst_ty == Some(IrType::F64) && arg_ty == Some(IrType::F64) {
                return self.emit_vcall_expr_specialized_pic(
                    dst,
                    obj,
                    arg0,
                    method,
                    args,
                    ic_ptr,
                    linear_offset,
                    super::call::VCallExprKind::F64Leaf,
                );
            }
            if dst_ty.is_some_and(IrType::is_integer) && arg_ty == Some(IrType::Str) {
                return self.emit_vcall_expr_specialized_pic(
                    dst,
                    obj,
                    arg0,
                    method,
                    args,
                    ic_ptr,
                    linear_offset,
                    super::call::VCallExprKind::StrLenConst,
                );
            }
            if self.in_loop[self.block_idx]
                && self.layout.str_handle_addr_mask != 0
                && self.layout.str_data_offset >= 0
                && arg_ty == Some(IrType::Str)
                && dst_ty.is_none_or(|t| matches!(t, IrType::Unknown | IrType::Ref))
            {
                return self.emit_guarded_key_vcall_ic(
                    dst,
                    obj,
                    arg0,
                    method,
                    args,
                    ic_ptr,
                    linear_offset,
                );
            }
            if dst_ty.is_some_and(IrType::is_integer)
                && matches!(arg_ty, Some(IrType::Ref | IrType::Unknown))
            {
                return self.emit_vcall_expr_specialized_pic(
                    dst,
                    obj,
                    arg0,
                    method,
                    args,
                    ic_ptr,
                    linear_offset,
                    super::call::VCallExprKind::ArgFieldConst,
                );
            }
        }
        if ic_ptr.is_null()
            || !dst_ty.is_some_and(IrType::is_integer)
            || !arg_ty.is_some_and(IrType::is_integer)
        {
            if !ic_ptr.is_null() && self.can_emit_vcall_direct_ic(dst, obj, args_slice) {
                if arg_ty.is_some_and(IrType::is_integer)
                    && matches!(dst_ty, Some(IrType::Ref | IrType::Str))
                {
                    return self.emit_vcall_guarded_index_get_ref_ic(
                        dst,
                        obj,
                        arg0,
                        method,
                        args,
                        ic_ptr,
                        linear_offset,
                    );
                }
                return self.emit_vcall_direct_ic(dst, obj, method, args, ic_ptr, linear_offset);
            }
            return self.emit_vcall_helper(dst, obj, method, args, mta, ic_ptr, linear_offset);
        }

        let pic_ptr = self.alloc_vcall_leaf_pic();
        let slow = self.builder.create_block();
        let done = self.builder.create_block();

        const _: () = assert!(TAG_I64 == 0);
        let arg_prom = self.is_promoted(arg0);
        let forwarded = self.prev_tagged_reg.filter(|&(r, _, _)| r == obj);
        let (obj_tag, fwd_payload, obj_addr_opt) = if let Some((_, fwd_tag, fwd_pay)) = forwarded {
            (fwd_tag, Some(fwd_pay), None)
        } else {
            let obj_addr = reg_addr(self.builder, self.regs_base, obj);
            (load_tag(self.builder, obj_addr), None, Some(obj_addr))
        };
        let (tags_ok, x) = if arg_prom {
            let ok = self
                .builder
                .ins()
                .icmp_imm_s(IntCC::Equal, obj_tag, TAG_OBJECT as i64);
            self.continue_if(ok, slow);
            (ok, read_promoted(self.builder, arg0))
        } else {
            let arg_addr = reg_addr(self.builder, self.regs_base, arg0);
            let arg_tag = load_tag(self.builder, arg_addr);
            let obj_diff = self.builder.ins().bxor_imm_s(obj_tag, TAG_OBJECT as i64);
            let tag_mismatch = self.builder.ins().bor(obj_diff, arg_tag);
            let ok = self.builder.ins().icmp_imm_s(IntCC::Equal, tag_mismatch, 0);
            self.continue_if(ok, slow);
            (ok, load_payload_i64(self.builder, arg_addr))
        };
        let _ = tags_ok;

        let bits = match fwd_payload {
            Some(pay) => pay,
            None => load_payload_i64(
                self.builder,
                obj_addr_opt.expect("obj_addr loaded when not forwarded"),
            ),
        };
        let hdr = super::object_layout::mask_object_header(self.builder, &self.layout, bits);
        let tid32 = super::object_layout::load_object_type_id_i32(self.builder, &self.layout, hdr);

        let hit_blk = self.builder.create_block();
        self.builder.append_block_param(hit_blk, types::I64);
        let use_direct_ic = self.can_emit_vcall_direct_ic(dst, obj, args_slice);
        let leaf_miss = if use_direct_ic {
            self.builder.create_block()
        } else {
            slow
        };
        self.emit_vcall_leaf_pic_probe(tid32, pic_ptr, hit_blk, leaf_miss);
        if use_direct_ic {
            self.builder.set_cold_block(leaf_miss);
            self.builder.switch_to_block(leaf_miss);
            let direct_miss = self.builder.create_block();
            let expr_pic_ptr =
                self.emit_vcall_field_expr_pic_probe(dst, hdr, tid32, Some(x), direct_miss, done);
            self.builder.set_cold_block(direct_miss);
            self.builder.switch_to_block(direct_miss);
            self.emit_vcall_direct_ic_with_tid(
                dst,
                obj,
                method,
                args,
                ic_ptr,
                linear_offset,
                tid32,
                pic_ptr,
                expr_pic_ptr,
                core::ptr::null(),
                done,
                true,
            );
        }

        self.builder.switch_to_block(hit_blk);
        let w = self.builder.block_params(hit_blk)[0];
        let lit = self.builder.ins().sshr_imm_s(w, 36);
        let op_shifted = self.builder.ins().ushr_imm_u(w, 32);
        let width = z42_rs::engine::scalar::PIC_ARITH_I32 as i64;
        let op = self.builder.ins().band_imm_u(op_shifted, width - 1);
        let is_add = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_ADD as i64);
        let add_blk = self.builder.create_block();
        let other_blk = self.builder.create_block();
        let store_blk = self.builder.create_block();
        self.builder.append_block_param(store_blk, types::I64);
        self.builder
            .ins()
            .brif(is_add, add_blk, &[], other_blk, &[]);

        self.builder.switch_to_block(add_blk);
        let sum = self.builder.ins().iadd(x, lit);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(sum)]);

        self.builder.switch_to_block(other_blk);
        self.builder.set_cold_block(other_blk);
        let is_rsub = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_REVERSE_SUB as i64);
        let rsub_blk = self.builder.create_block();
        let chk_mul = self.builder.create_block();
        self.builder.set_cold_block(rsub_blk);
        self.builder.set_cold_block(chk_mul);
        self.builder
            .ins()
            .brif(is_rsub, rsub_blk, &[], chk_mul, &[]);
        self.builder.switch_to_block(rsub_blk);
        let rsub_v = self.builder.ins().isub(lit, x);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(rsub_v)]);

        self.builder.switch_to_block(chk_mul);
        let is_mul = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_MUL as i64);
        let mul_blk = self.builder.create_block();
        let chk_and = self.builder.create_block();
        self.builder.set_cold_block(mul_blk);
        self.builder.set_cold_block(chk_and);
        self.builder
            .ins()
            .brif(is_mul, mul_blk, &[], chk_and, &[]);
        self.builder.switch_to_block(mul_blk);
        let mul_v = self.builder.ins().imul(x, lit);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(mul_v)]);

        self.builder.switch_to_block(chk_and);
        let is_and = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_BIT_AND as i64);
        let and_blk = self.builder.create_block();
        let chk_or = self.builder.create_block();
        self.builder.set_cold_block(and_blk);
        self.builder.set_cold_block(chk_or);
        self.builder
            .ins()
            .brif(is_and, and_blk, &[], chk_or, &[]);
        self.builder.switch_to_block(and_blk);
        let and_v = self.builder.ins().band(x, lit);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(and_v)]);

        self.builder.switch_to_block(chk_or);
        let is_or = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_BIT_OR as i64);
        let or_blk = self.builder.create_block();
        let chk_xor = self.builder.create_block();
        self.builder.set_cold_block(or_blk);
        self.builder.set_cold_block(chk_xor);
        self.builder
            .ins()
            .brif(is_or, or_blk, &[], chk_xor, &[]);
        self.builder.switch_to_block(or_blk);
        let or_v = self.builder.ins().bor(x, lit);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(or_v)]);

        self.builder.switch_to_block(chk_xor);
        let is_xor = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, op, PIC_OP_BIT_XOR as i64);
        let xor_blk = self.builder.create_block();
        self.builder.set_cold_block(xor_blk);
        self.builder
            .ins()
            .brif(is_xor, xor_blk, &[], slow, &[]);
        self.builder.switch_to_block(xor_blk);
        let xor_v = self.builder.ins().bxor(x, lit);
        self.builder
            .ins()
            .jump(store_blk, &[BlockArg::Value(xor_v)]);

        self.builder.switch_to_block(store_blk);
        let res = self.builder.block_params(store_blk)[0];
        let narrow = self.builder.ins().band_imm_u(op_shifted, width);
        let lo = sign_extend_int32(self.builder, res);
        let res = self.builder.ins().select(narrow, lo, res);
        self.emit_store_i64_dst(dst, res);
        self.builder.ins().jump(done, &[]);

        self.builder.switch_to_block(slow);
        self.builder.set_cold_block(slow);
        self.emit_vcall_leaf_helper(dst, obj, method, args, ic_ptr, linear_offset, pic_ptr);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }

    /// Inline monomorphic `GuardedIndexGet` (with optional `tag_guard`) for 1-arg `VCall`
    /// methods returning `Ref` or `Str` (e.g. `JsonValue.At(i)`), falling through to
    /// `emit_vcall_direct_ic_with_tid` on miss.
    #[allow(clippy::too_many_arguments)]
    fn emit_vcall_guarded_index_get_ref_ic(
        &mut self,
        dst: u32,
        obj: u32,
        idx: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
    ) {
        let gic_box = Box::new(crate::compiler::JitAppendIc::new(
            crate::compiler::CALL_IC_INDEX_GET,
        ));
        let gic_ptr: *const crate::compiler::JitAppendIc = &*gic_box;
        self.ics.append_ics.push(gic_box);

        let flags = MemFlagsData::trusted();
        let slow_tag = self.builder.create_block();
        let direct_miss = self.builder.create_block();
        let done = self.builder.create_block();
        self.builder.set_cold_block(slow_tag);

        const _: () = assert!(TAG_I64 == 0);
        let idx_prom = self.is_promoted(idx);
        let obj_addr = reg_addr(self.builder, self.regs_base, obj);
        let obj_tag = load_tag(self.builder, obj_addr);
        let is_obj = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::Equal, obj_tag, TAG_OBJECT as i64);
        self.continue_if(is_obj, slow_tag);

        let bits = load_payload_i64(self.builder, obj_addr);
        let hdr = super::object_layout::mask_object_header(self.builder, &self.layout, bits);
        let tid64 = super::object_layout::load_object_type_id_u64(self.builder, &self.layout, hdr);
        let tid32 = self.builder.ins().ireduce(types::I32, tid64);

        let ic_addr = self.builder.ins().iconst(self.ptr, gic_ptr as i64);
        let mono = self.builder.ins().atomic_load(types::I64, flags, ic_addr);
        let is_empty = self.builder.ins().icmp_imm_s(
            IntCC::Equal,
            mono,
            z42_rs::engine::append::MONO_EMPTY as i64,
        );
        self.continue_unless(is_empty, direct_miss);

        let idx_s64 = if idx_prom {
            read_promoted(self.builder, idx)
        } else {
            let idx_addr = reg_addr(self.builder, self.regs_base, idx);
            let idx_tag = load_tag(self.builder, idx_addr);
            let is_i64 = self
                .builder
                .ins()
                .icmp_imm_s(IntCC::Equal, idx_tag, TAG_I64 as i64);
            self.continue_if(is_i64, direct_miss);
            load_payload_i64(self.builder, idx_addr)
        };

        let cached_tid = self.builder.ins().ushr_imm_u(mono, 32);
        let tid_ok = self.builder.ins().icmp(IntCC::Equal, cached_tid, tid64);
        self.continue_if(tid_ok, direct_miss);

        let ready_ptr = self.builder.ins().load(
            self.ptr,
            flags,
            ic_addr,
            crate::compiler::JitAppendIc::READY_PTR_OFFSET,
        );
        let epoch_ptr = self.builder.ins().load(
            self.ptr,
            flags,
            ic_addr,
            crate::compiler::JitAppendIc::EPOCH_PTR_OFFSET,
        );
        let ready = self.builder.ins().atomic_load(types::I32, flags, ready_ptr);
        let epoch = self.builder.ins().atomic_load(types::I32, flags, epoch_ptr);
        let settled = self.builder.ins().icmp(IntCC::Equal, ready, epoch);
        self.continue_if(settled, direct_miss);

        let fields = self
            .builder
            .ins()
            .iadd_imm_s(hdr, self.layout.obj_fields_offset as i64);
        let tag_word = self.builder.ins().load(
            types::I64,
            flags,
            ic_addr,
            crate::compiler::JitAppendIc::TAG_GUARD_OFFSET,
        );
        let has_tag = self.builder.ins().icmp_imm_u(IntCC::NotEqual, tag_word, 0);
        let chk_tag = self.builder.create_block();
        let after_tag = self.builder.create_block();
        self.builder
            .ins()
            .brif(has_tag, chk_tag, &[], after_tag, &[]);
        self.builder.switch_to_block(chk_tag);
        let tag_shift = self.builder.ins().ushr_imm_u(tag_word, 32);
        let tag_off = self.builder.ins().band_imm_u(tag_shift, 0xFFFF);
        let tag_addr = self.builder.ins().iadd(fields, tag_off);
        let actual_tag = self.builder.ins().load(types::I32, flags, tag_addr, 0);
        let expected_tag = self.builder.ins().ireduce(types::I32, tag_word);
        let tag_ok = self
            .builder
            .ins()
            .icmp(IntCC::Equal, actual_tag, expected_tag);
        self.builder
            .ins()
            .brif(tag_ok, after_tag, &[], direct_miss, &[]);
        self.builder.switch_to_block(after_tag);

        let count_shift = self.builder.ins().ushr_imm_u(mono, 16);
        let count_off = self.builder.ins().band_imm_u(count_shift, 0xFFFF);
        let arr_off = self.builder.ins().band_imm_u(mono, 0xFFFF);
        let count_addr = self.builder.ins().iadd(fields, count_off);
        let count_s64 = self.builder.ins().sload32(flags, count_addr, 0);
        let count_nonneg = self
            .builder
            .ins()
            .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, count_s64, 0);
        let in_range = self
            .builder
            .ins()
            .icmp(IntCC::UnsignedLessThan, idx_s64, count_s64);
        let bounds_ok = self.builder.ins().band(count_nonneg, in_range);
        self.continue_if(bounds_ok, direct_miss);

        let arr_field_addr = self.builder.ins().iadd(fields, arr_off);
        let arr_raw = self
            .builder
            .ins()
            .atomic_load(types::I64, flags, arr_field_addr);
        let arr_rk = self
            .builder
            .ins()
            .band_imm_u(arr_raw, self.layout.ref_word_kind_mask as i64);
        let is_arr = self.builder.ins().icmp_imm_u(
            IntCC::Equal,
            arr_rk,
            self.layout.ref_word_rk_array as i64,
        );
        self.continue_if(is_arr, direct_miss);

        let arr_handle = self
            .builder
            .ins()
            .band_imm_s(arr_raw, !(self.layout.ref_word_kind_mask as i64));
        let arr_hdr = self
            .builder
            .ins()
            .band_imm_s(arr_handle, self.layout.arr_handle_addr_mask as i64);
        let expected_gen = self
            .builder
            .ins()
            .ushr_imm_u(arr_handle, self.layout.arr_handle_gen_shift as i64);
        let actual_gen = self
            .builder
            .ins()
            .uload16(types::I64, flags, arr_hdr, self.layout.arr_gen_offset);
        let gen_ok = self.builder.ins().icmp(IntCC::Equal, actual_gen, expected_gen);
        self.continue_if(gen_ok, direct_miss);

        let kind_word = self
            .builder
            .ins()
            .load(types::I64, flags, arr_hdr, self.layout.arr_kind_offset);
        let mode = self
            .builder
            .ins()
            .band_imm_u(kind_word, self.layout.arr_mode_mask_bits as i64);
        let is_ref_mode = self
            .builder
            .ins()
            .icmp_imm_u(IntCC::Equal, mode, self.layout.arr_mode_ref as i64);
        self.continue_if(is_ref_mode, direct_miss);

        let size = self
            .builder
            .ins()
            .uload32(flags, arr_hdr, self.layout.arr_size_offset);
        let data = self
            .builder
            .ins()
            .iadd_imm_s(arr_hdr, self.layout.arr_data_offset as i64);
        self.emit_index_get_ref(size, data, idx_s64, dst, done, direct_miss);

        self.builder.switch_to_block(direct_miss);
        self.emit_vcall_direct_ic_with_tid(
            dst,
            obj,
            method,
            args,
            ic_ptr,
            linear_offset,
            tid32,
            core::ptr::null(),
            core::ptr::null(),
            gic_ptr,
            done,
            false,
        );

        self.builder.switch_to_block(slow_tag);
        self.emit_vcall_helper(dst, obj, method, args, AbiOpaqueSpan::EMPTY, ic_ptr, linear_offset);
        self.builder.ins().jump(done, &[]);
        self.builder.switch_to_block(done);
    }
}
