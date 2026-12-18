//! Block terminator translation (RetVoid/RetVal/Br/BrCond/Throw) + pre-terminator flush.

use super::ctx::TxCtx;
use super::reg_access::{PAYLOAD_OFFSET, TAG_OFFSET};
use super::*;
use z42_abi::layout::GET_BOOL_ERR;
use z42_abi::ir::{IrType, IrTerm};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_terminator(&mut self, term: IrTerm) -> Result<(), String> {
        let forwarded_br_cond = self.pending_br_cond.take();
        self.cache.flush(self.builder, self.regs_base);
        match term {
            IrTerm::RetVoid => {
                let zero = self.builder.ins().iconst(types::I8, 0);
                self.builder.ins().return_(&[zero]);
            }
            IrTerm::RetVal { reg } => {
                let flags = MemFlagsData::trusted();
                let ret_off = self.layout.jit_frame_ret_offset;
                if self.promoted.get(reg as usize).copied().unwrap_or(false) {
                    let v = self.builder.use_var(Variable::from_u32(reg));
                    let tag = if self.reg_types.get(reg as usize).copied() == Some(IrType::F64) {
                        TAG_F64
                    } else {
                        TAG_I64
                    };
                    let tag = self.builder.ins().iconst(types::I8, tag as i64);
                    self.builder
                        .ins()
                        .store(flags, tag, self.frame_val, ret_off + TAG_OFFSET);
                    self.builder
                        .ins()
                        .store(flags, v, self.frame_val, ret_off + PAYLOAD_OFFSET);
                } else {
                    let addr = reg_addr(self.builder, self.regs_base, reg);
                    let lo = self.builder.ins().load(types::I64, flags, addr, 0);
                    let hi = self.builder.ins().load(types::I64, flags, addr, 8);
                    self.builder.ins().store(flags, lo, self.frame_val, ret_off);
                    self.builder
                        .ins()
                        .store(flags, hi, self.frame_val, ret_off + 8);
                }
                let one = self.builder.ins().iconst(types::I8, 1);
                self.builder.ins().store(
                    flags,
                    one,
                    self.frame_val,
                    self.layout.jit_frame_has_ret_offset,
                );
                let zero = self.builder.ins().iconst(types::I8, 0);
                self.builder.ins().return_(&[zero]);
            }
            IrTerm::Br { target } => {
                let target = target as usize;
                let Some(&target_blk) = self.cl_blocks.get(target) else {
                    return Err(format!("JIT: Br target block {target} out of range"));
                };
                if target <= self.block_idx {
                    emit_safepoint_check_to(
                        self.builder,
                        self.layout,
                        self.ctx_val,
                        self.frame_val,
                        self.hr_check_safepoint_slow,
                        target_blk,
                    );
                } else {
                    self.builder.ins().jump(target_blk, &[]);
                }
            }
            IrTerm::BrCond {
                cond,
                true_target,
                false_target,
            } => {
                let true_idx = true_target as usize;
                let false_idx = false_target as usize;
                let (Some(&true_blk), Some(&false_blk)) =
                    (self.cl_blocks.get(true_idx), self.cl_blocks.get(false_idx))
                else {
                    return Err(format!(
                        "JIT: BrCond target blocks ({true_idx}, {false_idx}) out of range"
                    ));
                };
                // Place back-edge safepoints on the back-edge target rather than before `brif`,
                // so a preceding forwarded `icmp` stays in the same Cranelift block as `brif`
                // (preserving flag fusion and avoiding keeping the bool live across `hr_slow`)
                // and loop exits skip the safepoint check.
                let true_back = true_idx <= self.block_idx;
                let false_back = false_idx <= self.block_idx;
                let true_edge = if true_back {
                    self.builder.create_block()
                } else {
                    true_blk
                };
                let false_edge = if false_back {
                    self.builder.create_block()
                } else {
                    false_blk
                };
                if let Some((_, b)) = forwarded_br_cond.filter(|&(r, _)| r == cond) {
                    self.builder.ins().brif(b, true_edge, &[], false_edge, &[]);
                } else if self.reg_types.get(cond as usize).copied() == Some(IrType::Bool) {
                    let addr = reg_addr(self.builder, self.regs_base, cond);
                    let b = load_payload(self.builder, addr, types::I8);
                    self.builder.ins().brif(b, true_edge, &[], false_edge, &[]);
                } else {
                    let cv = self.ri(cond);
                    let inst = self
                        .builder
                        .ins()
                        .call(self.hr_get_bool, &[self.frame_val, self.ctx_val, cv]);
                    let b = self.builder.inst_results(inst)[0];
                    let is_err = self
                        .builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, b, GET_BOOL_ERR as i64);
                    self.check(is_err);
                    self.builder.ins().brif(b, true_edge, &[], false_edge, &[]);
                }
                if true_back {
                    self.builder.switch_to_block(true_edge);
                    emit_safepoint_check_to(
                        self.builder,
                        self.layout,
                        self.ctx_val,
                        self.frame_val,
                        self.hr_check_safepoint_slow,
                        true_blk,
                    );
                }
                if false_back {
                    self.builder.switch_to_block(false_edge);
                    emit_safepoint_check_to(
                        self.builder,
                        self.layout,
                        self.ctx_val,
                        self.frame_val,
                        self.hr_check_safepoint_slow,
                        false_blk,
                    );
                }
            }
            IrTerm::Throw { reg, linear_offset } => {
                let rv = self.ri(reg);
                let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
                self.builder
                    .ins()
                    .call(self.hr_throw, &[self.frame_val, self.ctx_val, rv, off_val]);
                self.dispatch_to_catch_or_return(self.hr_install_local_catch);
            }
        }
        Ok(())
    }
}
