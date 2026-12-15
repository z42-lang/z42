//! VM services for decoded register operations.
use super::{Frame, exec_address, exec_array, exec_call, exec_object, exec_struct, exec_value, exec_vcall};
#[cfg(feature = "native-interop")]
use super::exec_ffi;
use crate::exec::async_cont::Suspension;
use crate::metadata::{Function, Module, resolve::ResolvedTokens};
use crate::object::{Value, tokens::UNRESOLVED};
use crate::vm::VmContext;
use crate::zpkg::ir::*;
use anyhow::Result;

macro_rules! site_idx_of {
    ($resolved:expr, $block_idx:expr, $instr_idx:expr) => {
        $resolved
            .and_then(|r| r.site_index.get($block_idx))
            .and_then(|b| b.get($instr_idx).copied())
            .unwrap_or(UNRESOLVED)
    };
}

macro_rules! cached_token_of {
    ($resolved:expr, $site:expr, $field:ident) => {
        $resolved
            .filter(|_| $site != UNRESOLVED)
            .and_then(|r| r.$field.get($site as usize))
    };
}

/// Capture a suspended call or task await outside the dispatch loop.
#[cold]
#[inline(never)]
fn capture_async_suspend(
    ctx: &VmContext,
    frame: &Frame,
    func: &Function,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    suspension: Suspension<'_>,
) -> Result<Option<Value>> {
    let stamp = match suspension {
        Suspension::Call(_) => ctx.exec().top_vm_frame_site().map_or(u32::MAX, |(_, pc)| pc),
        Suspension::AwaitTask => u32::MAX,
    };
    crate::exec::async_cont::capture_frame(
        ctx, func, block_idx, instr_idx, stamp, dst, suspension, &frame.regs, frame.method_type_args,
    )?;
    Ok(Some(Value::Null))
}

#[inline(always)]
pub fn exec_instr(
    ctx: &VmContext, module: &Module, frame: &mut Frame,
    func: &Function, resolved: Option<&ResolvedTokens>, block_idx: usize, instr_idx: usize,
    instr: &Instruction,
) -> Result<Option<Value>> {
    z42_interp::dispatch::execute(&mut Site { ctx, module, frame, func, resolved, block_idx, instr_idx }, instr)
}

struct Site<'a, 'args> {
    ctx: &'a VmContext,
    module: &'a Module,
    frame: &'a mut Frame<'args>,
    func: &'a Function,
    resolved: Option<&'a ResolvedTokens>,
    block_idx: usize,
    instr_idx: usize,
}

impl z42_interp::dispatch::Operations for Site<'_, '_> {
    type Output = Result<Option<Value>>;

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn const_str(&mut self, dst: Reg, idx: u32) -> Self::Output {
        exec_value::const_str(self.ctx, self.module, self.frame, dst, idx)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn const_i32(&mut self, dst: Reg, val: i32) -> Self::Output {
        exec_value::const_i32(self.frame, dst, val);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn const_i64(&mut self, dst: Reg, val: i64) -> Self::Output {
        exec_value::const_i64(self.frame, dst, val);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn const_f64(&mut self, dst: Reg, val: f64) -> Self::Output {
        exec_value::const_f64(self.frame, dst, val);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn const_bool(&mut self, dst: Reg, val: bool) -> Self::Output {
        exec_value::const_bool(self.frame, dst, val);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn const_char(&mut self, dst: Reg, val: char) -> Self::Output {
        exec_value::const_char(self.frame, dst, val);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn const_null(&mut self, dst: Reg) -> Self::Output {
        exec_value::const_null(self.frame, dst);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn copy(&mut self, dst: Reg, src: Reg) -> Self::Output {
        exec_value::copy(self.frame, dst, src)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn add(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        let a_u64 = crate::exec::ops::scalar::reg_is_u64(&self.func.reg_types, a);
        let b_u64 = crate::exec::ops::scalar::reg_is_u64(&self.func.reg_types, b);
        if let Err(e) = exec_value::add(self.ctx, self.module, self.frame, dst, a, b, a_u64, b_u64) {
            return crate::exec::ops::stringify::thrown(e).map(Some);
        }
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn sub(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::sub(self.frame, dst, a, b, &self.func.reg_types)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn mul(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::mul(self.frame, dst, a, b, &self.func.reg_types)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn div(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        use crate::exec::ops::scalar::{DivRem, pair_u64};
        let op = DivRem::Div;
        let unsigned = pair_u64(&self.func.reg_types, a, b);
        exec_value::div_rem(self.ctx, self.module, self.frame, dst, a, b, op, unsigned)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn rem(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        use crate::exec::ops::scalar::{DivRem, pair_u64};
        let op = DivRem::Rem;
        let unsigned = pair_u64(&self.func.reg_types, a, b);
        exec_value::div_rem(self.ctx, self.module, self.frame, dst, a, b, op, unsigned)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn eq(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::compare(self.frame, dst, a, b, crate::metadata::CmpOp::Eq, &self.func.reg_types)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn ne(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::compare(self.frame, dst, a, b, crate::metadata::CmpOp::Ne, &self.func.reg_types)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn lt(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::compare(self.frame, dst, a, b, crate::metadata::CmpOp::Lt, &self.func.reg_types)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn le(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::compare(self.frame, dst, a, b, crate::metadata::CmpOp::Le, &self.func.reg_types)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn gt(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::compare(self.frame, dst, a, b, crate::metadata::CmpOp::Gt, &self.func.reg_types)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn ge(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::compare(self.frame, dst, a, b, crate::metadata::CmpOp::Ge, &self.func.reg_types)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn and(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::and(self.frame, dst, a, b)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn or(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::or(self.frame, dst, a, b)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn not(&mut self, dst: Reg, src: Reg) -> Self::Output {
        exec_value::not(self.frame, dst, src)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn neg(&mut self, dst: Reg, src: Reg) -> Self::Output {
        exec_value::neg(self.frame, dst, src)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn bit_and(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::bit_and(self.frame, dst, a, b)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn bit_or(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::bit_or(self.frame, dst, a, b)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn bit_xor(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::bit_xor(self.frame, dst, a, b)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn bit_not(&mut self, dst: Reg, src: Reg) -> Self::Output {
        exec_value::bit_not(self.frame, dst, src)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn shl(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::shl(self.frame, dst, a, b)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn shr(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::shr(self.frame, dst, a, b, crate::exec::ops::scalar::reg_is_u64(&self.func.reg_types, a))?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn str_concat(&mut self, dst: Reg, a: Reg, b: Reg) -> Self::Output {
        exec_value::str_concat(self.ctx, self.frame, dst, a, b)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn to_str(&mut self, dst: Reg, src: Reg) -> Self::Output {
        let u64src = crate::exec::ops::scalar::reg_is_u64(&self.func.reg_types, src);
        if let Err(e) = exec_value::to_str(self.ctx, self.module, self.frame, dst, src, u64src) {
            return crate::exec::ops::stringify::thrown(e).map(Some);
        }
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn load_local_addr(&mut self, dst: Reg, slot: Reg) -> Self::Output {
        exec_address::load_local_addr(self.ctx, self.frame, dst, slot);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn load_elem_addr(&mut self, dst: Reg, arr: Reg, idx: Reg) -> Self::Output {
        exec_address::load_elem_addr(self.ctx, self.module, self.frame, dst, arr, idx)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn load_field_addr(&mut self, insn: &LoadFieldAddrInsn) -> Self::Output {
        exec_address::load_field_addr(self.ctx, self.module, self.frame, insn.dst, insn.obj, &insn.field_name)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn default_of(&mut self, dst: Reg, param_index: u8) -> Self::Output {
        exec_address::default_of(self.ctx, self.frame, dst, param_index);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn method_type_arg(&mut self, dst: Reg, param_index: u8) -> Self::Output {
        exec_address::method_type_arg(self.ctx, self.frame, dst, param_index);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn load_method_witness(&mut self, dst: Reg, slot: u16) -> Self::Output {
        match crate::exec::ops::call::load_method_witness(self.ctx, self.module, self.frame.method_type_args, usize::from(slot)) {
            Ok(function) => self.frame.regs[dst as usize] = function,
            Err(thrown) => return Ok(Some(thrown)),
        }
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn method_struct_alloc(&mut self, dst: Reg, param_index: u16) -> Self::Output {
        let frame_id = self.frame.frame_id(self.ctx.exec());
        match crate::exec::ops::structs::method_struct_alloc(self.ctx, self.module, frame_id, self.frame.method_type_args, usize::from(param_index)) {
            Ok(value) => self.frame.set(dst, value),
            Err(thrown) => return Ok(Some(thrown)),
        }
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn method_default(&mut self, dst: Reg, param_index: u8) -> Self::Output {
        exec_address::method_default(self.ctx, self.frame, dst, param_index);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn convert(&mut self, dst: Reg, src: Reg, to_tag: u8) -> Self::Output {
        let u64src = crate::exec::ops::scalar::reg_is_u64(&self.func.reg_types, src);
        exec_value::convert(self.ctx, self.module, self.frame, dst, src, to_tag, u64src)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn call(&mut self, insn: &CallInsn) -> Self::Output {
        let CallInsn { dst, func: fname, args, method_type_args } = insn;
        let site_idx = site_idx_of!(self.resolved, self.block_idx, self.instr_idx);
        stamp_call_site(self.ctx, self.func, self.block_idx, self.instr_idx);
        let method_token = cached_token_of!(self.resolved, site_idx, method_tokens);
        if let Some(thrown) = exec_call::call(self.ctx, self.module, self.frame, *dst, fname, args, method_token, method_type_args)? {
            return Ok(Some(thrown));
        }
        crate::threads::safepoint::check_safepoint(self.ctx);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn builtin(&mut self, insn: &BuiltinInsn) -> Self::Output {
        let BuiltinInsn { dst, name, args } = insn;
        if self.ctx.exec().has_async_cont() && name == "__async_suspend" {
            return capture_async_suspend(self.ctx, self.frame, self.func, self.block_idx, self.instr_idx, *dst, Suspension::Call(args));
        }
        let site_idx = site_idx_of!(self.resolved, self.block_idx, self.instr_idx);
        let builtin_id = cached_token_of!(self.resolved, site_idx, builtin_tokens).copied();
        let res = exec_call::builtin(self.ctx, self.module, self.frame, *dst, name, args, builtin_id)?;
        if name == "__await_task" && res.is_none() && self.ctx.exec().has_async_cont() {
            return capture_async_suspend(self.ctx, self.frame, self.func, self.block_idx, self.instr_idx, *dst, Suspension::AwaitTask);
        }
        Ok(res)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn load_fn(&mut self, insn: &LoadFnInsn) -> Self::Output {
        let _site_idx = site_idx_of!(self.resolved, self.block_idx, self.instr_idx);
        let token = cached_token_of!(self.resolved, _site_idx, fn_ref_tokens);
        if let Some(thrown) = exec_call::load_fn(self.ctx, self.module, self.frame, insn.dst, &insn.func, token) {
            return Ok(Some(thrown));
        }
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn call_indirect(&mut self, dst: Reg, callee: Reg, args: &[Reg]) -> Self::Output {
        stamp_call_site(self.ctx, self.func, self.block_idx, self.instr_idx);
        if let Some(thrown) = exec_call::call_indirect(self.ctx, self.module, self.frame, dst, callee, args)? {
            return Ok(Some(thrown));
        }
        crate::threads::safepoint::check_safepoint(self.ctx);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn mk_clos(&mut self, insn: &MkClosInsn) -> Self::Output {
        let MkClosInsn { dst, fn_name, captures } = insn;
        let _site_idx = site_idx_of!(self.resolved, self.block_idx, self.instr_idx);
        let token = cached_token_of!(self.resolved, _site_idx, fn_ref_tokens);
        exec_call::mk_clos(self.ctx, self.module, self.frame, *dst, fn_name, captures, token)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn array_new(&mut self, insn: &ArrayNewInsn) -> Self::Output {
        let owner = (insn.type_param_kind == 2).then(|| crate::exec::forward::owner_type(&self.func.name)).flatten();
        exec_array::array_new(self.ctx, self.module, self.frame, insn.dst, insn.size, insn.elem_tag, self.func.array_type(self.block_idx, self.instr_idx), insn.stack_alloc, insn.type_param_kind, insn.type_param_index, owner)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn array_new_lit(&mut self, insn: &ArrayNewLitInsn) -> Self::Output {
        exec_array::array_new_lit(self.ctx, self.module, self.frame, insn.dst, &insn.elems, self.func.array_type(self.block_idx, self.instr_idx), insn.stack_alloc)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn array_get(&mut self, dst: Reg, arr: Reg, idx: Reg) -> Self::Output {
        let erased = self.func.array_get_erased(dst);
        exec_array::array_get(self.ctx, self.module, self.frame, dst, arr, idx, erased)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn array_set(&mut self, arr: Reg, idx: Reg, val: Reg) -> Self::Output {
        exec_array::array_set(self.ctx, self.module, self.frame, arr, idx, val)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn array_len(&mut self, dst: Reg, arr: Reg) -> Self::Output {
        exec_array::array_len(self.ctx, self.module, self.frame, dst, arr)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn obj_new(&mut self, insn: &ObjNewInsn) -> Self::Output {
        let ObjNewInsn { dst, class_name, ctor_name, args, type_args: _, stack_alloc, ctor_known } = insn;
        let site_idx = site_idx_of!(self.resolved, self.block_idx, self.instr_idx);
        let site = cached_token_of!(self.resolved, site_idx, obj_new);
        exec_object::obj_new(
            self.ctx, self.module, self.frame, *dst, class_name, ctor_name, args, self.func.object_args(self.block_idx, self.instr_idx), site,
            *stack_alloc, *ctor_known,
        )
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn type_of(&mut self, insn: &TypeofInsn) -> Self::Output {
        exec_address::type_of(self.ctx, self.frame, insn);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn field_get(&mut self, insn: &FieldGetInsn) -> Self::Output {
        let FieldGetInsn { dst, obj, field_name } = insn;
        let _site_idx = site_idx_of!(self.resolved, self.block_idx, self.instr_idx);
        let field_ic = cached_token_of!(self.resolved, _site_idx, field_ic);
        exec_object::field_get(self.ctx, self.module, self.frame, *dst, *obj, field_name, field_ic)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn field_set(&mut self, insn: &FieldSetInsn) -> Self::Output {
        let FieldSetInsn { obj, field_name, val } = insn;
        let _site_idx = site_idx_of!(self.resolved, self.block_idx, self.instr_idx);
        let field_ic = cached_token_of!(self.resolved, _site_idx, field_ic);
        exec_object::field_set(self.ctx, self.module, self.frame, *obj, field_name, *val, field_ic)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn vcall(&mut self, insn: &VCallInsn) -> Self::Output {
        let VCallInsn { dst, obj, method, args, method_type_args } = insn;
        let site_idx = site_idx_of!(self.resolved, self.block_idx, self.instr_idx);
        stamp_call_site(self.ctx, self.func, self.block_idx, self.instr_idx);
        let vcall_ic = cached_token_of!(self.resolved, site_idx, vcall_ic);
        exec_vcall::vcall(self.ctx, self.module, self.frame, *dst, *obj, method, args, vcall_ic, method_type_args)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn is_instance(&mut self, insn: &IsInstanceInsn) -> Self::Output {
        exec_object::is_instance(self.ctx, self.module, self.frame, insn.dst, insn.obj, &insn.class_name, self.func.type_key(self.block_idx, self.instr_idx))?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn as_cast(&mut self, insn: &AsCastInsn) -> Self::Output {
        exec_object::as_cast(self.ctx, self.module, self.frame, insn.dst, insn.obj,
            &insn.class_name, self.func.type_key(self.block_idx, self.instr_idx))
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn static_get(&mut self, insn: &StaticGetInsn) -> Self::Output {
        let StaticGetInsn { dst, field } = insn;
        let _site_idx = site_idx_of!(self.resolved, self.block_idx, self.instr_idx);
        use std::sync::atomic::Ordering;
        let field_id = cached_token_of!(self.resolved, _site_idx, static_field_tokens)
            .map(|atom| atom.load(Ordering::Relaxed))
            .filter(|&id| id != UNRESOLVED);
        exec_object::static_get(self.ctx, self.module, self.frame, *dst, field, field_id)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn static_set(&mut self, insn: &StaticSetInsn) -> Self::Output {
        let StaticSetInsn { field, val } = insn;
        let _site_idx = site_idx_of!(self.resolved, self.block_idx, self.instr_idx);
        use std::sync::atomic::Ordering;
        let field_id = cached_token_of!(self.resolved, _site_idx, static_field_tokens)
            .map(|atom| atom.load(Ordering::Relaxed))
            .filter(|&id| id != UNRESOLVED);
        exec_object::static_set(self.ctx, self.module, self.frame, field, *val, field_id)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[allow(unused_variables)]
    fn call_native(&mut self, insn: &CallNativeInsn) -> Self::Output {
        #[cfg(not(feature = "native-interop"))]
        anyhow::bail!("native interop opcode encountered in a build with `native-interop` feature disabled");
        #[cfg(feature = "native-interop")]
        {
            if insn.type_name.is_empty() { return exec_call::native_module(self.ctx, self.module, self.frame, insn); }
            let CallNativeInsn { dst, module: m, type_name, symbol, args } = insn;
            exec_ffi::ffi_call(self.ctx, self.module, self.frame, *dst, m, type_name, symbol, args)
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[allow(unused_variables)]
    fn call_native_vtable(&mut self, vtable_slot: u16) -> Self::Output {
        #[cfg(not(feature = "native-interop"))]
        anyhow::bail!("native interop opcode encountered in a build with `native-interop` feature disabled");
        #[cfg(feature = "native-interop")]
        {
            exec_ffi::ffi_call_vtable(vtable_slot)?;
            Ok(None)
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[allow(unused_variables)]
    fn pin_ptr(&mut self, dst: Reg, src: Reg) -> Self::Output {
        #[cfg(not(feature = "native-interop"))]
        anyhow::bail!("native interop opcode encountered in a build with `native-interop` feature disabled");
        #[cfg(feature = "native-interop")]
        {
            exec_ffi::pin_ptr(self.ctx, self.module, self.frame, dst, src)
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    #[allow(unused_variables)]
    fn unpin_ptr(&mut self, pinned: Reg) -> Self::Output {
        #[cfg(not(feature = "native-interop"))]
        anyhow::bail!("native interop opcode encountered in a build with `native-interop` feature disabled");
        #[cfg(feature = "native-interop")]
        {
            exec_ffi::unpin_ptr(self.ctx, self.frame, pinned)?;
            Ok(None)
        }
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn struct_alloc(&mut self, insn: &StructAllocInsn) -> Self::Output {
        let site = self.func.struct_type_site(self.block_idx, self.instr_idx);
        let value = crate::exec::ops::structs::struct_alloc_at(
            self.ctx, self.frame.frame_id(self.ctx.exec()), &insn.type_name, insn.size, site);
        self.frame.set(insn.dst, value);
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn struct_copy(&mut self, dst: Reg, src: Reg, size: u32) -> Self::Output {
        exec_struct::struct_copy(self.ctx, self.frame, dst, src, size)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn struct_copy_dynamic(&mut self, dst: Reg, src: Reg) -> Self::Output {
        if let Err(thrown) = crate::exec::ops::structs::struct_copy_dynamic(self.ctx, self.module, self.frame.get(dst)?, self.frame.get(src)?) {
            return Ok(Some(thrown));
        }
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn struct_field_get_prim(&mut self, insn: &StructFieldGetInsn) -> Self::Output {
        exec_struct::struct_field_get_prim(self.ctx, self.frame, insn)?;
        Ok(None)
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn struct_field_set_prim(&mut self, insn: &StructFieldSetInsn) -> Self::Output {
        exec_struct::struct_field_set_prim(self.ctx, self.frame, insn)?;
        Ok(None)
    }
}

#[inline]
fn stamp_call_site(ctx: &VmContext, func: &Function, block_idx: usize, instr_idx: usize) {
    ctx.exec().set_top_frame_pc(func.linear_offset(block_idx as u32, instr_idx as u32));
}
