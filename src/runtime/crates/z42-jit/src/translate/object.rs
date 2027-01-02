//! Object new/typeof/field/vcall/is-instance/as-cast/static translation.

use super::ctx::TxCtx;
use super::*;
use core::ffi::c_void;
use z42_rs::engine::ir::{AbiOpaqueSpan, AbiStr, AbiU32Span, IrAuxSite, IrInsn};

impl<'a, 'b> TxCtx<'a, 'b> {
    pub(super) fn tr_object(&mut self, instr: &IrInsn) -> Result<(), String> {
        match *instr {
            IrInsn::ObjNew { dst, site } => return self.tr_obj_new(dst, site),
            IrInsn::Typeof { dst, site } => {
                let IrAuxSite::Typeof {
                    type_name,
                    type_args,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_object: invalid Typeof site".to_string());
                };
                let d = self.ri(dst);
                let (np, nl) = self.span_val(type_name);
                let (tap, tac) = self.opaque_span_val(type_args);
                self.builder.ins().call(
                    self.hr_typeof,
                    &[self.frame_val, self.ctx_val, d, np, nl, tap, tac],
                );
            }
            IrInsn::FieldGet {
                dst,
                obj,
                ic_ptr,
                name_idx,
            } => {
                let field_name = self.strs[name_idx as usize];
                self.emit_field_get(dst, obj, field_name, ic_ptr);
            }
            IrInsn::FieldSet {
                obj,
                val,
                ic_ptr,
                name_idx,
            } => {
                let field_name = self.strs[name_idx as usize];
                self.emit_field_set(obj, val, field_name, ic_ptr);
            }
            IrInsn::VCall { dst, obj, site } => {
                let vs = self.vcall_sites[site as usize];
                let args_slice = unsafe { vs.args.as_slice() };
                if let Some(k) =
                    self.str_intrinsic_of_vcall(vs.str_intrinsic, obj, vs.mta, args_slice)
                {
                    let mut recv_args: Vec<u32> = Vec::with_capacity(args_slice.len() + 1);
                    recv_args.push(obj);
                    recv_args.extend_from_slice(args_slice);
                    self.emit_str_intrinsic(k, dst, &recv_args, false, |cx| {
                        cx.emit_vcall_helper(
                            dst,
                            obj,
                            vs.method,
                            vs.args,
                            vs.mta,
                            vs.ic_ptr,
                            vs.linear_offset,
                        );
                    });
                } else if self.is_aot() {
                    self.emit_vcall_helper(
                        dst,
                        obj,
                        vs.method,
                        vs.args,
                        vs.mta,
                        vs.ic_ptr,
                        vs.linear_offset,
                    );
                } else {
                    self.emit_virtual_call_ic(
                        dst,
                        obj,
                        vs.method,
                        vs.args,
                        vs.mta,
                        vs.ic_ptr,
                        vs.field_reader_entry_ptr,
                        vs.linear_offset,
                    );
                }
            }
            IrInsn::IsInstance { dst, obj, site } => {
                let IrAuxSite::TypeCheck {
                    class_name,
                    type_key_ptr,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_object: invalid IsInstance site".to_string());
                };
                self.spill_promoted_reg(obj);
                let cls_str = unsafe { class_name.as_str() };
                if !self.is_aot()
                    && cfg!(target_pointer_width = "64")
                    && !has_type_param_markers(cls_str)
                {
                    self.emit_is_instance_ic(dst, obj, class_name, type_key_ptr);
                } else {
                    let d = self.ri(dst);
                    let o = self.ri(obj);
                    let (cp, cl) = self.span_val(class_name);
                    let kp = self.builder.ins().iconst(self.ptr, type_key_ptr as i64);
                    self.builder.ins().call(
                        self.hr_is_instance,
                        &[self.frame_val, self.ctx_val, d, o, cp, cl, kp],
                    );
                }
            }
            IrInsn::AsCast { dst, obj, site } => {
                let IrAuxSite::TypeCheck {
                    class_name,
                    type_key_ptr,
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_object: invalid AsCast site".to_string());
                };
                self.spill_promoted_reg(obj);
                let cls_str = unsafe { class_name.as_str() };
                if !self.is_aot()
                    && cfg!(target_pointer_width = "64")
                    && !has_type_param_markers(cls_str)
                {
                    self.emit_as_cast_ic(dst, obj, class_name, type_key_ptr);
                } else {
                    let d = self.ri(dst);
                    let o = self.ri(obj);
                    let (cp, cl) = self.span_val(class_name);
                    let kp = self.builder.ins().iconst(self.ptr, type_key_ptr as i64);
                    let inst = self.builder.ins().call(
                        self.hr_as_cast,
                        &[self.frame_val, self.ctx_val, d, o, cp, cl, kp],
                    );
                    let status = self.builder.inst_results(inst)[0];
                    self.check(status);
                }
            }
            IrInsn::StaticGet {
                dst,
                site,
                cell_ptr,
                epoch_ptr,
            } => {
                let IrAuxSite::StaticField {
                    field, field_id, ..
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_object: invalid StaticGet site".to_string());
                };
                self.emit_static_get(dst, field, field_id, cell_ptr, epoch_ptr);
            }
            IrInsn::StaticSet {
                val,
                site,
                cell_ptr,
                epoch_ptr,
            } => {
                let IrAuxSite::StaticField {
                    field, field_id, ..
                } = self.aux_sites[site as usize]
                else {
                    return Err("tr_object: invalid StaticSet site".to_string());
                };
                self.emit_static_set(val, field, field_id, cell_ptr, epoch_ptr);
            }
            _ => return Err("tr_object: unexpected opcode in category dispatch".to_string()),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_helper(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        mta: AbiOpaqueSpan,
        ic_ptr: *const c_void,
        linear_offset: u32,
    ) {
        self.spill_promoted_reg(obj);
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let o = self.ri(obj);
        let (mp, ml) = self.span_val(method);
        let (ap, al) = self.reg_span_val(args);
        let ic_val = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let inst = if mta.len == 0 {
            self.builder.ins().call(
                self.hr_vcall,
                &[
                    self.frame_val,
                    self.ctx_val,
                    d,
                    o,
                    mp,
                    ml,
                    ap,
                    al,
                    ic_val,
                    off_val,
                ],
            )
        } else {
            let (tap, tal) = self.opaque_span_val(mta);
            self.builder.ins().call(
                self.hr_vcall_mta,
                &[
                    self.frame_val,
                    self.ctx_val,
                    d,
                    o,
                    mp,
                    ml,
                    ap,
                    al,
                    ic_val,
                    off_val,
                    tap,
                    tal,
                ],
            )
        };
        let ret = self.builder.inst_results(inst)[0];
        self.check_call_site(ret, dst);
        self.reload_promoted_dst(dst);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_leaf_helper(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
        leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
    ) {
        self.spill_promoted_reg(obj);
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let o = self.ri(obj);
        let (mp, ml) = self.span_val(method);
        let (ap, al) = self.reg_span_val(args);
        let ic_val = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let pic_val = self.builder.ins().iconst(self.ptr, leaf_pic_ptr as i64);
        let inst = self.builder.ins().call(
            self.hr_vcall_leaf,
            &[
                self.frame_val,
                self.ctx_val,
                d,
                o,
                mp,
                ml,
                ap,
                al,
                ic_val,
                off_val,
                pic_val,
            ],
        );
        let ret = self.builder.inst_results(inst)[0];
        self.check_call_site(ret, dst);
        self.reload_promoted_dst(dst);
    }
}
