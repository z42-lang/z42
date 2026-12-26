//! Slow-path runtime helper emitters shared by call translation.

use super::ctx::TxCtx;
use core::ffi::c_void;
use cranelift_codegen::ir::{types, InstBuilder};
use z42_rs::engine::ir::{AbiStr, AbiU32Span};

impl<'a, 'b> TxCtx<'a, 'b> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_vcall_direct_helper_raw(
        &mut self,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args: AbiU32Span,
        ic_ptr: *const c_void,
        linear_offset: u32,
        leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
        direct_ic_ptr: *const crate::compiler::JitVCallDirectIc,
        field_expr_pic_ptr: *const crate::compiler::JitVCallFieldExprPic,
        guarded_ic_ptr: *const crate::compiler::JitAppendIc,
    ) -> cranelift_codegen::ir::Value {
        self.spill_promoted_reg(obj);
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let o = self.ri(obj);
        let (mp, ml) = self.span_val(method);
        let (ap, al) = self.reg_span_val(args);
        let ic_val = self.builder.ins().iconst(self.ptr, ic_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let pic_val = self.builder.ins().iconst(self.ptr, leaf_pic_ptr as i64);
        let dic_val = self.builder.ins().iconst(self.ptr, direct_ic_ptr as i64);
        let epic_val = self
            .builder
            .ins()
            .iconst(self.ptr, field_expr_pic_ptr as i64);
        let gic_val = self.builder.ins().iconst(self.ptr, guarded_ic_ptr as i64);
        let inst = self.builder.ins().call(
            self.hr_vcall_direct,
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
                dic_val,
                epic_val,
                gic_val,
            ],
        );
        self.builder.inst_results(inst)[0]
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_call_direct_helper_raw(
        &mut self,
        dst: u32,
        func: AbiStr,
        args: AbiU32Span,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
        direct_ic_ptr: *const crate::compiler::JitDirectCallIc,
    ) -> cranelift_codegen::ir::Value {
        self.spill_promoted_regs_slice(unsafe { args.as_slice() });
        let d = self.ri(dst);
        let (np, nl) = self.span_val(func);
        let (ap, al) = self.reg_span_val(args);
        let mid_val = self.builder.ins().iconst(types::I32, method_id as i64);
        let ic_val = self.builder.ins().iconst(self.ptr, token_ptr as i64);
        let off_val = self.builder.ins().iconst(types::I32, linear_offset as i64);
        let dic_val = self.builder.ins().iconst(self.ptr, direct_ic_ptr as i64);
        let inst = self.builder.ins().call(
            self.hr_call_direct,
            &[
                self.frame_val,
                self.ctx_val,
                d,
                mid_val,
                np,
                nl,
                ap,
                al,
                ic_val,
                off_val,
                dic_val,
            ],
        );
        self.builder.inst_results(inst)[0]
    }
}
