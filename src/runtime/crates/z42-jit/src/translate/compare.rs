//! Comparison (Eq/Ne/Lt/Le/Gt/Ge) translation.

use super::ctx::TxCtx;
use super::*;
use z42_rs::engine::ir::{IrInsn, IrType};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_compare(&mut self, instr: &IrInsn) -> Result<(), String> {
        let (kind, dst, a, b) = match *instr {
            IrInsn::Eq { dst, a, b } => (CmpKind::Eq, dst, a, b),
            IrInsn::Ne { dst, a, b } => (CmpKind::Ne, dst, a, b),
            IrInsn::Lt { dst, a, b } => (CmpKind::Lt, dst, a, b),
            IrInsn::Le { dst, a, b } => (CmpKind::Le, dst, a, b),
            IrInsn::Gt { dst, a, b } => (CmpKind::Gt, dst, a, b),
            IrInsn::Ge { dst, a, b } => (CmpKind::Ge, dst, a, b),
            _ => return Err("tr_compare: unexpected opcode in category dispatch".to_string()),
        };
        let forward = self.local_i + 1 == self.slice_len
            && is_typed(self.reg_types, dst, IrType::Bool);
        let store_mem = !forward
            || self
                .bool_mem_needed
                .get(dst as usize)
                .copied()
                .unwrap_or(true);
        if is_int_cmp(self.reg_types, a, b) {
            let unsigned = pair_u64(self.reg_types, a, b);
            let res = emit_i64_cmp(
                self.builder,
                self.regs_base,
                self.cache,
                self.promoted,
                dst,
                a,
                b,
                kind,
                unsigned,
                store_mem,
            );
            if forward {
                self.pending_br_cond = Some((dst, res));
            }
        } else if is_f64_cmp(self.reg_types, a, b) {
            let res = emit_f64_cmp(
                self.builder,
                self.regs_base,
                self.promoted,
                dst,
                a,
                b,
                kind,
                store_mem,
            );
            if forward {
                self.pending_br_cond = Some((dst, res));
            }
        } else if is_typed(self.reg_types, a, IrType::Char)
            && is_typed(self.reg_types, b, IrType::Char)
        {
            let res = self.emit_char_cmp(kind, dst, a, b, store_mem);
            if forward {
                self.pending_br_cond = Some((dst, res));
            }
        } else {
            let res = self.emit_cmp_guarded(kind, dst, a, b, store_mem);
            if forward {
                self.pending_br_cond = Some((dst, res));
            }
        }
        Ok(())
    }

    fn emit_cmp_guarded(
        &mut self,
        kind: CmpKind,
        dst: u32,
        a: u32,
        b: u32,
        store_mem: bool,
    ) -> cranelift_codegen::ir::Value {
        use cranelift_codegen::ir::BlockArg;

        self.spill_promoted_regs_slice(&[a, b]);
        let a_addr = reg_addr(self.builder, self.regs_base, a);
        let b_addr = reg_addr(self.builder, self.regs_base, b);
        let d_addr = reg_addr(self.builder, self.regs_base, dst);
        let ta = load_tag(self.builder, a_addr);
        let tb = load_tag(self.builder, b_addr);
        let done_blk = self.builder.create_block();
        self.builder.append_block_param(done_blk, types::I8);

        let a_is_str = is_typed(self.reg_types, a, IrType::Str);
        let b_is_str = is_typed(self.reg_types, b, IrType::Str);
        let a_is_ref = is_typed(self.reg_types, a, IrType::Ref);
        let b_is_ref = is_typed(self.reg_types, b, IrType::Ref);
        let is_eq_ne = matches!(kind, CmpKind::Eq | CmpKind::Ne);
        let skip_i64 = is_eq_ne && (a_is_str || b_is_str || a_is_ref || b_is_ref);

        if !skip_i64 {
            let fast_i64 = self.builder.create_block();
            let next_blk = self.builder.create_block();
            let a_i64 = self.builder.ins().icmp_imm_s(IntCC::Equal, ta, TAG_I64 as i64);
            let b_i64 = self.builder.ins().icmp_imm_s(IntCC::Equal, tb, TAG_I64 as i64);
            let both_i64 = self.builder.ins().band(a_i64, b_i64);
            self.builder.ins().brif(both_i64, fast_i64, &[], next_blk, &[]);
            self.builder.switch_to_block(fast_i64);
            let ai = load_payload_i64(self.builder, a_addr);
            let bi = load_payload_i64(self.builder, b_addr);
            let unsigned = pair_u64(self.reg_types, a, b);
            let r = self.builder.ins().icmp(int_cc_for_cmp(kind, unsigned), ai, bi);
            self.builder.ins().jump(done_blk, &[BlockArg::Value(r)]);

            self.builder.switch_to_block(next_blk);
            // The dynamic helper sees tags only. Widen the U64 payload here while
            // the static domain is still known, after checking both runtime tags.
            if unsigned {
                let left = reg_is_u64(self.reg_types, a);
                let (int_addr, int_ok, float_addr, float_tag) = if left {
                    (a_addr, a_i64, b_addr, tb)
                } else {
                    (b_addr, b_i64, a_addr, ta)
                };
                let mixed = self.builder.create_block();
                let fallback = self.builder.create_block();
                let float_ok = self.builder.ins().icmp_imm_s(IntCC::Equal, float_tag, TAG_F64 as i64);
                let valid = self.builder.ins().band(int_ok, float_ok);
                self.builder.ins().brif(valid, mixed, &[], fallback, &[]);
                self.builder.switch_to_block(mixed);
                let bits = load_payload_i64(self.builder, int_addr);
                let wide = self.builder.ins().fcvt_from_uint(types::F64, bits);
                let float = load_payload(self.builder, float_addr, types::F64);
                let (x, y) = if left { (wide, float) } else { (float, wide) };
                let result = self.builder.ins().fcmp(float_cc_for_cmp(kind), x, y);
                self.builder.ins().jump(done_blk, &[BlockArg::Value(result)]);
                self.builder.switch_to_block(fallback);
            }
        }

        if is_eq_ne {
            let prefer_null_first = (a_is_ref || b_is_ref) && !a_is_str && !b_is_str;
            if prefer_null_first {
                self.emit_null_eq_ne_check(kind, ta, tb, done_blk);
                self.emit_str_eq_ne_check(kind, ta, tb, a_addr, b_addr, done_blk);
            } else {
                self.emit_str_eq_ne_check(kind, ta, tb, a_addr, b_addr, done_blk);
                self.emit_null_eq_ne_check(kind, ta, tb, done_blk);
            }
        }

        self.emit_cmp_helper(kind, dst, a, b);
        let slow_r = load_payload(self.builder, d_addr, types::I8);
        self.builder.ins().jump(done_blk, &[BlockArg::Value(slow_r)]);
        self.builder.switch_to_block(done_blk);
        let res = self.builder.block_params(done_blk)[0];
        if store_mem {
            store_const_tag(self.builder, d_addr, TAG_BOOL, res);
        }
        res
    }

    fn emit_null_eq_ne_check(
        &mut self,
        kind: CmpKind,
        ta: cranelift_codegen::ir::Value,
        tb: cranelift_codegen::ir::Value,
        done_blk: cranelift_codegen::ir::Block,
    ) {
        use cranelift_codegen::ir::BlockArg;

        let fast_null = self.builder.create_block();
        let next_blk = self.builder.create_block();
        let a_null = self.builder.ins().icmp_imm_s(IntCC::Equal, ta, TAG_NULL as i64);
        let b_null = self.builder.ins().icmp_imm_s(IntCC::Equal, tb, TAG_NULL as i64);
        let any_null = self.builder.ins().bor(a_null, b_null);
        self.builder.ins().brif(any_null, fast_null, &[], next_blk, &[]);
        self.builder.switch_to_block(fast_null);
        let v = if kind == CmpKind::Eq {
            self.builder.ins().icmp(IntCC::Equal, a_null, b_null)
        } else {
            self.builder.ins().icmp(IntCC::NotEqual, a_null, b_null)
        };
        self.builder.ins().jump(done_blk, &[BlockArg::Value(v)]);
        self.builder.switch_to_block(next_blk);
    }

    fn emit_str_eq_ne_check(
        &mut self,
        kind: CmpKind,
        ta: cranelift_codegen::ir::Value,
        tb: cranelift_codegen::ir::Value,
        a_addr: cranelift_codegen::ir::Value,
        b_addr: cranelift_codegen::ir::Value,
        done_blk: cranelift_codegen::ir::Block,
    ) {
        use cranelift_codegen::ir::BlockArg;

        let fast_str = self.builder.create_block();
        let next_blk = self.builder.create_block();
        let a_str = self.builder.ins().icmp_imm_s(IntCC::Equal, ta, TAG_STR as i64);
        let b_str = self.builder.ins().icmp_imm_s(IntCC::Equal, tb, TAG_STR as i64);
        let both_str = self.builder.ins().band(a_str, b_str);
        self.builder.ins().brif(both_str, fast_str, &[], next_blk, &[]);
        self.builder.switch_to_block(fast_str);

        // Identical string handles need neither a helper call nor a Core lookup.
        let same = self.builder.create_block();
        let compare_contents = self.builder.create_block();
        let lhs = load_payload_i64(self.builder, a_addr);
        let rhs = load_payload_i64(self.builder, b_addr);
        let identical = self.builder.ins().icmp(IntCC::Equal, lhs, rhs);
        self.builder.ins().brif(identical, same, &[], compare_contents, &[]);

        self.builder.switch_to_block(same);
        let eq_const = self.builder.ins().iconst(types::I8, i64::from(kind == CmpKind::Eq));
        self.builder.ins().jump(done_blk, &[BlockArg::Value(eq_const)]);

        self.builder.switch_to_block(compare_contents);
        let eq_cc = if kind == CmpKind::Eq {
            IntCC::Equal
        } else {
            IntCC::NotEqual
        };
        if cfg!(target_pointer_width = "64") && self.layout.str_handle_addr_mask != 0 {
            let flags = MemFlagsData::trusted();
            let mask = self.layout.str_handle_addr_mask as i64;
            let ha = self.builder.ins().band_imm_s(lhs, mask);
            let hb = self.builder.ins().band_imm_s(rhs, mask);
            let la = self.builder.ins().uload32(flags, ha, self.layout.str_len_offset);
            let lb = self.builder.ins().uload32(flags, hb, self.layout.str_len_offset);
            let same_len = self.builder.ins().icmp(IntCC::Equal, la, lb);
            let same_len_blk = self.builder.create_block();
            let diff_len = self.builder.create_block();
            self.builder.ins().brif(same_len, same_len_blk, &[], diff_len, &[]);

            self.builder.switch_to_block(diff_len);
            let ne_const = self.builder.ins().iconst(types::I8, i64::from(kind == CmpKind::Ne));
            self.builder.ins().jump(done_blk, &[BlockArg::Value(ne_const)]);

            self.builder.switch_to_block(same_len_blk);
            if self.layout.str_data_offset >= 0 {
                // Inline UTF-8 byte equality for 0..=16 bytes via overlapping loads (zero
                // out-of-bounds reads, zero FFI), plus first/last 8-byte pre-filter for >16B.
                let unaligned = MemFlagsData::new().with_notrap();
                let data_off = self.layout.str_data_offset as i64;
                let da = self.builder.ins().iadd_imm_s(ha, data_off);
                let db = self.builder.ins().iadd_imm_s(hb, data_off);
                let len_zero = self.builder.ins().icmp_imm_u(IntCC::Equal, la, 0);
                let nonzero_blk = self.builder.create_block();
                self.builder.ins().brif(len_zero, same, &[], nonzero_blk, &[]);

                self.builder.switch_to_block(nonzero_blk);
                let le8 = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::UnsignedLessThanOrEqual, la, 8);
                let le8_blk = self.builder.create_block();
                let gt8_blk = self.builder.create_block();
                self.builder.ins().brif(le8, le8_blk, &[], gt8_blk, &[]);

                // 1..=8 bytes
                self.builder.switch_to_block(le8_blk);
                let ge4 = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, la, 4);
                let len_4_8 = self.builder.create_block();
                let len_1_3 = self.builder.create_block();
                self.builder.ins().brif(ge4, len_4_8, &[], len_1_3, &[]);

                // 4..=8 bytes: two overlapping uload32 at offset 0 and la - 4
                self.builder.switch_to_block(len_4_8);
                let off4 = self.builder.ins().iadd_imm_s(la, -4);
                let a0 = self.builder.ins().uload32(unaligned, da, 0);
                let b0 = self.builder.ins().uload32(unaligned, db, 0);
                let da4 = self.builder.ins().iadd(da, off4);
                let db4 = self.builder.ins().iadd(db, off4);
                let a1 = self.builder.ins().uload32(unaligned, da4, 0);
                let b1 = self.builder.ins().uload32(unaligned, db4, 0);
                let x0 = self.builder.ins().bxor(a0, b0);
                let x1 = self.builder.ins().bxor(a1, b1);
                let diff = self.builder.ins().bor(x0, x1);
                let r4 = self.builder.ins().icmp_imm_u(eq_cc, diff, 0);
                self.builder.ins().jump(done_blk, &[BlockArg::Value(r4)]);

                // 1..=3 bytes
                self.builder.switch_to_block(len_1_3);
                let ge2 = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, la, 2);
                let len_2_3 = self.builder.create_block();
                let len_1 = self.builder.create_block();
                self.builder.ins().brif(ge2, len_2_3, &[], len_1, &[]);

                // 2..=3 bytes: two overlapping uload16 at offset 0 and la - 2
                self.builder.switch_to_block(len_2_3);
                let off2 = self.builder.ins().iadd_imm_s(la, -2);
                let a0 = self.builder.ins().uload16(types::I32, unaligned, da, 0);
                let b0 = self.builder.ins().uload16(types::I32, unaligned, db, 0);
                let da2 = self.builder.ins().iadd(da, off2);
                let db2 = self.builder.ins().iadd(db, off2);
                let a1 = self.builder.ins().uload16(types::I32, unaligned, da2, 0);
                let b1 = self.builder.ins().uload16(types::I32, unaligned, db2, 0);
                let x0 = self.builder.ins().bxor(a0, b0);
                let x1 = self.builder.ins().bxor(a1, b1);
                let diff = self.builder.ins().bor(x0, x1);
                let r2 = self.builder.ins().icmp_imm_u(eq_cc, diff, 0);
                self.builder.ins().jump(done_blk, &[BlockArg::Value(r2)]);

                // 1 byte
                self.builder.switch_to_block(len_1);
                let a0 = self.builder.ins().uload8(types::I32, unaligned, da, 0);
                let b0 = self.builder.ins().uload8(types::I32, unaligned, db, 0);
                let r1 = self.builder.ins().icmp(eq_cc, a0, b0);
                self.builder.ins().jump(done_blk, &[BlockArg::Value(r1)]);

                // > 8 bytes: compare first 8 bytes and last 8 bytes; exact for 9..=16B,
                // fast mismatch reject for >16B.
                self.builder.switch_to_block(gt8_blk);
                let off8 = self.builder.ins().iadd_imm_s(la, -8);
                let a0 = self.builder.ins().load(types::I64, unaligned, da, 0);
                let b0 = self.builder.ins().load(types::I64, unaligned, db, 0);
                let da8 = self.builder.ins().iadd(da, off8);
                let db8 = self.builder.ins().iadd(db, off8);
                let a1 = self.builder.ins().load(types::I64, unaligned, da8, 0);
                let b1 = self.builder.ins().load(types::I64, unaligned, db8, 0);
                let x0 = self.builder.ins().bxor(a0, b0);
                let x1 = self.builder.ins().bxor(a1, b1);
                let diff = self.builder.ins().bor(x0, x1);
                let ends_eq = self.builder.ins().icmp_imm_u(IntCC::Equal, diff, 0);
                let check_long = self.builder.create_block();
                self.builder.ins().brif(ends_eq, check_long, &[], diff_len, &[]);

                self.builder.switch_to_block(check_long);
                let le16 = self
                    .builder
                    .ins()
                    .icmp_imm_u(IntCC::UnsignedLessThanOrEqual, la, 16);
                let call_eq = self.builder.create_block();
                self.builder.set_cold_block(call_eq);
                self.builder.ins().brif(le16, same, &[], call_eq, &[]);

                self.builder.switch_to_block(call_eq);
            }
        }
        let inst = self
            .builder
            .ins()
            .call(self.hr_eq_str, &[self.ctx_val, a_addr, b_addr]);
        let mut r = self.builder.inst_results(inst)[0];
        if kind == CmpKind::Ne {
            let one = self.builder.ins().iconst(types::I8, 1);
            r = self.builder.ins().bxor(r, one);
        }
        self.builder.ins().jump(done_blk, &[BlockArg::Value(r)]);

        self.builder.switch_to_block(next_blk);
    }

    fn emit_cmp_helper(&mut self, kind: CmpKind, dst: u32, a: u32, b: u32) {
        let (hr, can_throw) = match kind {
            CmpKind::Eq => (self.hr_eq, false),
            CmpKind::Ne => (self.hr_ne, false),
            CmpKind::Lt => (self.hr_lt, true),
            CmpKind::Le => (self.hr_le, true),
            CmpKind::Gt => (self.hr_gt, true),
            CmpKind::Ge => (self.hr_ge, true),
        };
        let (d, av, bv) = (self.ri(dst), self.ri(a), self.ri(b));
        let inst = self
            .builder
            .ins()
            .call(hr, &[self.frame_val, self.ctx_val, d, av, bv]);
        if can_throw {
            let ret = self.builder.inst_results(inst)[0];
            self.check(ret);
        }
    }

    fn emit_char_cmp(
        &mut self,
        kind: CmpKind,
        dst: u32,
        a: u32,
        b: u32,
        store_mem: bool,
    ) -> cranelift_codegen::ir::Value {
        use cranelift_codegen::ir::BlockArg;

        let slow_blk = self.builder.create_block();
        self.builder.set_cold_block(slow_blk);
        let fast_blk = self.builder.create_block();
        let done_blk = self.builder.create_block();
        self.builder.append_block_param(done_blk, types::I8);
        let a_addr = reg_addr(self.builder, self.regs_base, a);
        let b_addr = reg_addr(self.builder, self.regs_base, b);
        let d_addr = reg_addr(self.builder, self.regs_base, dst);
        let ta = load_tag(self.builder, a_addr);
        let tb = load_tag(self.builder, b_addr);
        let a_ok = self.builder.ins().icmp_imm_s(IntCC::Equal, ta, TAG_CHAR as i64);
        let b_ok = self.builder.ins().icmp_imm_s(IntCC::Equal, tb, TAG_CHAR as i64);
        let both = self.builder.ins().band(a_ok, b_ok);
        self.builder.ins().brif(both, fast_blk, &[], slow_blk, &[]);

        self.builder.switch_to_block(fast_blk);
        let ca = load_payload(self.builder, a_addr, types::I32);
        let cb = load_payload(self.builder, b_addr, types::I32);
        let cc = match kind {
            CmpKind::Eq => IntCC::Equal,
            CmpKind::Ne => IntCC::NotEqual,
            CmpKind::Lt => IntCC::UnsignedLessThan,
            CmpKind::Le => IntCC::UnsignedLessThanOrEqual,
            CmpKind::Gt => IntCC::UnsignedGreaterThan,
            CmpKind::Ge => IntCC::UnsignedGreaterThanOrEqual,
        };
        let r = self.builder.ins().icmp(cc, ca, cb);
        self.builder.ins().jump(done_blk, &[BlockArg::Value(r)]);

        self.builder.switch_to_block(slow_blk);
        self.emit_cmp_helper(kind, dst, a, b);
        let slow_r = load_payload(self.builder, d_addr, types::I8);
        self.builder.ins().jump(done_blk, &[BlockArg::Value(slow_r)]);
        self.builder.switch_to_block(done_blk);
        let res = self.builder.block_params(done_blk)[0];
        if store_mem {
            store_const_tag(self.builder, d_addr, TAG_BOOL, res);
        }
        res
    }
}
