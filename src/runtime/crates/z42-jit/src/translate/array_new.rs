//! `ArrayNew` translation with per-site `ArrayDesc` IC fast path.

use super::ctx::TxCtx;
use super::*;
use z42_rs::engine::ir::IrAuxSite;

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_array_new(&mut self, dst: u32, size: u32, site: u32) -> Result<(), String> {
        let IrAuxSite::ArrayNew {
            elem_tag,
            type_param_kind,
            type_param_index,
            array_type_raw,
            ..
        } = self.aux_sites[site as usize]
        else {
            return Err("tr_array: invalid ArrayNew site".to_string());
        };
        if type_param_kind == 0 && !array_type_raw.is_null() && idx_int_ok(self.reg_types, size) {
            let cache_box = Box::new(std::sync::atomic::AtomicPtr::new(core::ptr::null_mut()));
            let cache_ptr: *const core::ffi::c_void =
                (&*cache_box as *const std::sync::atomic::AtomicPtr<core::ffi::c_void>).cast();
            self.ics.array_desc_ics.push(cache_box);
            let len_v = if self.promoted.get(size as usize).copied().unwrap_or(false) {
                read_promoted(self.builder, size)
            } else {
                let size_addr = reg_addr(self.builder, self.regs_base, size);
                load_payload_i64(self.builder, size_addr)
            };
            let et = self.builder.ins().iconst(self.ptr, array_type_raw as i64);
            let t = self.builder.ins().iconst(types::I8, elem_tag as i64);
            let cp = self.builder.ins().iconst(self.ptr, cache_ptr as i64);
            let dst_addr = reg_addr(self.builder, self.regs_base, dst);
            let inst = self.builder.ins().call(
                self.hr_array_new_zeroed_fast,
                &[self.ctx_val, len_v, et, t, cp, dst_addr],
            );
            let rc = self.builder.inst_results(inst)[0];
            let ok = self.builder.ins().icmp_imm_u(IntCC::Equal, rc, 0);
            let slow = self.builder.create_block();
            let done = self.builder.create_block();
            self.builder.set_cold_block(slow);
            self.builder.ins().brif(ok, done, &[], slow, &[]);
            self.builder.switch_to_block(slow);
            self.spill_promoted_int(size, len_v);
            let d = self.ri(dst);
            let s = self.ri(size);
            let tp = self.builder.ins().iconst(types::I32, type_param_index as i64);
            let tpk = self.builder.ins().iconst(types::I8, 0);
            let op = self.builder.ins().iconst(self.ptr, 0);
            let ol = self.builder.ins().iconst(types::I64, 0);
            let sinst = self.builder.ins().call(
                self.hr_array_new,
                &[self.frame_val, self.ctx_val, d, s, t, et, tp, tpk, op, ol],
            );
            let ret = self.builder.inst_results(sinst)[0];
            self.check(ret);
            self.builder.ins().jump(done, &[]);
            self.builder.switch_to_block(done);
            return Ok(());
        }
        self.spill_promoted_reg(size);
        let d = self.ri(dst);
        let s = self.ri(size);
        let t = self.builder.ins().iconst(types::I8, elem_tag as i64);
        let et = self.builder.ins().iconst(self.ptr, array_type_raw as i64);
        let tp = self.builder.ins().iconst(types::I32, type_param_index as i64);
        let tpk = self.builder.ins().iconst(types::I8, type_param_kind as i64);
        let owner = if type_param_kind == 2 && type_param_index >= 0 {
            owner_type(self.func_name).unwrap_or("")
        } else {
            ""
        };
        let owner_ptr = self.builder.ins().iconst(self.ptr, owner.as_ptr() as i64);
        let owner_len = self.builder.ins().iconst(types::I64, owner.len() as i64);
        let inst = self.builder.ins().call(
            self.hr_array_new,
            &[
                self.frame_val,
                self.ctx_val,
                d,
                s,
                t,
                et,
                tp,
                tpk,
                owner_ptr,
                owner_len,
            ],
        );
        let ret = self.builder.inst_results(inst)[0];
        self.check(ret);
        Ok(())
    }
}
