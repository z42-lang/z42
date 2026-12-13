/// Single-instruction dispatch for the interpreter.
///
/// This file is a thin dispatcher: each `Instruction` variant matches one arm
/// that delegates to a per-category helper (see sibling `exec_*.rs` modules).
/// The match is **exhaustive** (deliberately no `_` catch-all arm in `exec_leaf_instr`);
/// adding a new `Instruction` variant produces a
/// compile error here, forcing the matching helper / category decision.
///
/// Helpers that may propagate a callee user exception return
/// `Result<Option<Value>>` and the dispatcher checks `is_some()` to forward
/// the throw upstack. When `__async_suspend` captures the current frame onto
/// `ThreadExecState::async_cont`, `capture_async_suspend` returns `Ok(Some(Value::Null))`
/// so `execute_blocks` unwinds the frame without growing `exec_instr`'s return type.
///
/// 热循环布局: in release builds `exec_leaf_instr` is `#[inline(always)]` so LLVM
/// compiles one flat jump-table in `execute_blocks`; in unoptimized debug builds
/// `exec_leaf_instr` is `#[inline(never)]` so the ~45 non-recursing instruction arms
/// pop their stack temporaries immediately instead of pinning ~6 KiB per z42 call
/// frame across deep recursion on 1 MiB Windows debug thread stacks.

use crate::metadata::{Function, Module};
use crate::{zpkg::Instruction, object::Value};
use crate::zpkg::{
    BuiltinInsn, CallInsn, FieldGetInsn, FieldSetInsn, MkClosInsn, ObjNewInsn,
    StaticGetInsn, StaticSetInsn, VCallInsn,
};
#[cfg(feature = "native-interop")]
use crate::zpkg::CallNativeInsn;
use crate::metadata::resolve::ResolvedTokens;
use crate::object::tokens::UNRESOLVED;
use crate::vm::VmContext;
use anyhow::Result;

use super::Frame;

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

/// Cold slow path for `__async_suspend` when a callee suspended (`has_async_cont()`).
#[cold]
#[inline(never)]
fn capture_async_suspend(
    ctx: &VmContext,
    frame: &Frame,
    func: &Function,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
    args: &[u32],
) -> Result<Option<Value>> {
    let call_site = ctx
        .exec()
        .top_vm_frame_site()
        .map(|(_, pc)| pc)
        .filter(|&pc| pc != u32::MAX)
        .unwrap_or_else(|| func.linear_offset(block_idx as u32, instr_idx.saturating_sub(1) as u32));
    let raw_val = args
        .first()
        .and_then(|&r| frame.regs.get(r as usize))
        .copied()
        .unwrap_or(Value::Null);
    crate::exec::async_cont::capture_frame(
        ctx,
        func,
        block_idx,
        instr_idx,
        call_site,
        dst,
        raw_val,
        &frame.regs,
        frame.method_type_args,
    )?;
    Ok(Some(Value::Null))
}

#[cold]
#[inline(never)]
fn capture_async_await_task(
    ctx: &VmContext,
    frame: &Frame,
    func: &Function,
    block_idx: usize,
    instr_idx: usize,
    dst: u32,
) -> Result<Option<Value>> {
    let site = func.linear_offset(block_idx as u32, instr_idx as u32);
    crate::exec::async_cont::capture_frame(
        ctx,
        func,
        block_idx,
        instr_idx,
        site,
        dst,
        Value::Null,
        &frame.regs,
        frame.method_type_args,
    )?;
    Ok(Some(Value::Null))
}

/// Execute a single instruction.
/// Returns:
///   Ok(None)              — normal completion
///   Ok(Some(Value::Null)) — `__async_suspend` captured current frame (`ctx.exec().has_async_cont()`)
///   Ok(Some(val))         — a callee or instruction threw a user exception (`val != Null`)
///   Err(e)                — internal VM error
macro_rules! match_instr_with_call_arms {
    ($instr:ident, $ctx:ident, $module:ident, $frame:ident, $func:ident, $resolved:ident, $block_idx:ident, $instr_idx:ident; $($call_arms:tt)*) => {{
        #[allow(unused_imports)]
        use super::{exec_address, exec_array, exec_call, exec_object, exec_struct, exec_value, exec_vcall};
        #[cfg(feature = "native-interop")]
        use super::exec_ffi;

        macro_rules! site_idx {
            () => { site_idx_of!($resolved, $block_idx, $instr_idx) };
        }
        macro_rules! cached_token {
            ($site:expr, $field:ident) => { cached_token_of!($resolved, $site, $field) };
        }

        match $instr {
            $($call_arms)*
            // ── Constants ────────────────────────────────────────────────────
            Instruction::ConstStr  { dst, idx } => exec_value::const_str($ctx, $module, $frame, *dst, *idx)?,
            Instruction::ConstI32  { dst, val } => exec_value::const_i32($frame, *dst, *val),
            Instruction::ConstI64  { dst, val } => exec_value::const_i64($frame, *dst, *val),
            Instruction::ConstF64  { dst, val } => exec_value::const_f64($frame, *dst, *val),
            Instruction::ConstBool { dst, val } => exec_value::const_bool($frame, *dst, *val),
            Instruction::ConstChar { dst, val } => exec_value::const_char($frame, *dst, *val),
            Instruction::ConstNull { dst }      => exec_value::const_null($frame, *dst),
            Instruction::Copy      { dst, src } => exec_value::copy($frame, *dst, *src)?,

            // ── Arithmetic ───────────────────────────────────────────────────
            Instruction::Add { dst, a, b } => {
                let a_u64 = crate::exec::ops::scalar::reg_is_u64(&$func.reg_types, *a);
                let b_u64 = crate::exec::ops::scalar::reg_is_u64(&$func.reg_types, *b);
                if let Err(e) = exec_value::add($ctx, $module, $frame, *dst, *a, *b, a_u64, b_u64) {
                    return crate::exec::ops::stringify::thrown(e).map(Some);
                }
            }
            Instruction::Sub { dst, a, b } => exec_value::sub($frame, *dst, *a, *b)?,
            Instruction::Mul { dst, a, b } => exec_value::mul($frame, *dst, *a, *b)?,
            Instruction::Div { dst, a, b } => {
                let u64dom = crate::exec::ops::scalar::pair_u64(&$func.reg_types, *a, *b);
                if let Some(thrown) = exec_value::div($ctx, $module, $frame, *dst, *a, *b, u64dom)? {
                    return Ok(Some(thrown));
                }
            }
            Instruction::Rem { dst, a, b } => {
                let u64dom = crate::exec::ops::scalar::pair_u64(&$func.reg_types, *a, *b);
                if let Some(thrown) = exec_value::rem($ctx, $module, $frame, *dst, *a, *b, u64dom)? {
                    return Ok(Some(thrown));
                }
            }

            // ── Comparison ───────────────────────────────────────────────────
            Instruction::Eq { dst, a, b } => exec_value::eq($frame, *dst, *a, *b)?,
            Instruction::Ne { dst, a, b } => exec_value::ne($frame, *dst, *a, *b)?,
            Instruction::Lt { dst, a, b } => exec_value::lt($frame, *dst, *a, *b, crate::exec::ops::scalar::pair_u64(&$func.reg_types, *a, *b))?,
            Instruction::Le { dst, a, b } => exec_value::le($frame, *dst, *a, *b, crate::exec::ops::scalar::pair_u64(&$func.reg_types, *a, *b))?,
            Instruction::Gt { dst, a, b } => exec_value::gt($frame, *dst, *a, *b, crate::exec::ops::scalar::pair_u64(&$func.reg_types, *a, *b))?,
            Instruction::Ge { dst, a, b } => exec_value::ge($frame, *dst, *a, *b, crate::exec::ops::scalar::pair_u64(&$func.reg_types, *a, *b))?,

            // ── Logical ──────────────────────────────────────────────────────
            Instruction::And { dst, a, b } => exec_value::and($frame, *dst, *a, *b)?,
            Instruction::Or  { dst, a, b } => exec_value::or($frame, *dst, *a, *b)?,
            Instruction::Not { dst, src }  => exec_value::not($frame, *dst, *src)?,

            // ── Unary ────────────────────────────────────────────────────────
            Instruction::Neg { dst, src } => exec_value::neg($frame, *dst, *src)?,

            // ── Bitwise ──────────────────────────────────────────────────────
            Instruction::BitAnd { dst, a, b } => exec_value::bit_and($frame, *dst, *a, *b)?,
            Instruction::BitOr  { dst, a, b } => exec_value::bit_or($frame, *dst, *a, *b)?,
            Instruction::BitXor { dst, a, b } => exec_value::bit_xor($frame, *dst, *a, *b)?,
            Instruction::BitNot { dst, src }  => exec_value::bit_not($frame, *dst, *src)?,
            Instruction::Shl    { dst, a, b } => exec_value::shl($frame, *dst, *a, *b)?,
            Instruction::Shr    { dst, a, b } => exec_value::shr($frame, *dst, *a, *b, crate::exec::ops::scalar::reg_is_u64(&$func.reg_types, *a))?,

            // ── String formation ─────────────────────────────────────────────
            Instruction::StrConcat { dst, a, b } => exec_value::str_concat($ctx, $frame, *dst, *a, *b)?,
            Instruction::ToStr     { dst, src }  => {
                let u64src = crate::exec::ops::scalar::reg_is_u64(&$func.reg_types, *src);
                if let Err(e) = exec_value::to_str($ctx, $module, $frame, *dst, *src, u64src) {
                    return crate::exec::ops::stringify::thrown(e).map(Some);
                }
            }

            // ── Address-load ─────────────────────────────────────────────────
            Instruction::LoadLocalAddr { dst, slot } => exec_address::load_local_addr($ctx, $frame, *dst, *slot),
            Instruction::LoadElemAddr { dst, arr, idx } => {
                if let Some(thrown) = exec_address::load_elem_addr($ctx, $module, $frame, *dst, *arr, *idx)? {
                    return Ok(Some(thrown));
                }
            }
            Instruction::LoadFieldAddr(insn) => {
                if let Some(thrown) = exec_address::load_field_addr($ctx, $module, $frame, insn.dst, insn.obj, &insn.field_name)? {
                    return Ok(Some(thrown));
                }
            }

            // ── Generics ─────────────────────────────────────────────────────
            Instruction::DefaultOf { dst, param_index } => exec_address::default_of($ctx, $frame, *dst, *param_index),
            Instruction::MethodTypeArg { dst, param_index } => exec_address::method_type_arg($ctx, $frame, *dst, *param_index),
            Instruction::LoadMethodWitness { dst, slot } => {
                match crate::exec::ops::call::load_method_witness($ctx, $module, $frame.method_type_args, usize::from(*slot)) {
                    Ok(function) => $frame.regs[*dst as usize] = function,
                    Err(thrown) => return Ok(Some(thrown)),
                }
            }
            Instruction::MethodStructAlloc { dst, param_index } => {
                let frame_id = $frame.frame_id($ctx);
                match crate::exec::ops::structs::method_struct_alloc($ctx, $module, frame_id, $frame.method_type_args, usize::from(*param_index)) {
                    Ok(value) => $frame.set(*dst, value),
                    Err(thrown) => return Ok(Some(thrown)),
                }
            }
            Instruction::MethodDefault { dst, param_index } => exec_address::method_default($ctx, $frame, *dst, *param_index),

            // ── Numeric cast ─────────────────────────────────────────────────
            Instruction::Convert { dst, src, to_tag } => {
                let u64src = crate::exec::ops::scalar::reg_is_u64(&$func.reg_types, *src);
                if let Some(thrown) = exec_value::convert($ctx, $module, $frame, *dst, *src, *to_tag, u64src)? {
                    return Ok(Some(thrown));
                }
            }

            // ── Closures & Function Refs ─────────────────────────────────────
            Instruction::LoadFn(insn) => {
                let _site_idx = site_idx!();
                let token = cached_token!(_site_idx, fn_ref_tokens);
                if let Some(thrown) = exec_call::load_fn($ctx, $module, $frame, insn.dst, &insn.func, token) {
                    return Ok(Some(thrown));
                }
            }
            Instruction::MkClos(insn) => {
                let MkClosInsn { dst, fn_name, captures } = &**insn;
                let _site_idx = site_idx!();
                let token = cached_token!(_site_idx, fn_ref_tokens);
                if let Some(thrown) = exec_call::mk_clos($ctx, $module, $frame, *dst, fn_name, captures, token)? {
                    return Ok(Some(thrown));
                }
            }

            // ── Arrays ───────────────────────────────────────────────────────
            Instruction::ArrayNew(insn) => {
                let owner = (insn.type_param_kind == 2).then(|| crate::exec::forward::owner_type(&$func.name)).flatten();
                if let Some(thrown) = exec_array::array_new($ctx, $module, $frame, insn.dst, insn.size, insn.elem_tag, $func.array_type($block_idx, $instr_idx), insn.stack_alloc, insn.type_param_kind, insn.type_param_index, owner)? {
                    return Ok(Some(thrown));
                }
            }
            Instruction::ArrayNewLit(insn) => {
                if let Some(thrown) = exec_array::array_new_lit($ctx, $module, $frame, insn.dst, &insn.elems, $func.array_type($block_idx, $instr_idx), insn.stack_alloc)? {
                    return Ok(Some(thrown));
                }
            }
            Instruction::ArrayGet { dst, arr, idx } => {
                let erased = $func.array_get_erased(*dst);
                if let Some(thrown) = exec_array::array_get($ctx, $module, $frame, *dst, *arr, *idx, erased)? {
                    return Ok(Some(thrown));
                }
            }
            Instruction::ArraySet { arr, idx, val } => {
                if let Some(thrown) = exec_array::array_set($ctx, $module, $frame, *arr, *idx, *val)? {
                    return Ok(Some(thrown));
                }
            }
            Instruction::ArrayLen { dst, arr } => {
                if let Some(thrown) = exec_array::array_len($ctx, $module, $frame, *dst, *arr)? {
                    return Ok(Some(thrown));
                }
            }

            // ── Objects & Statics ────────────────────────────────────────────
            Instruction::Typeof(insn) => exec_address::type_of($ctx, $frame, insn),
            Instruction::FieldGet(insn) => {
                let FieldGetInsn { dst, obj, field_name } = &**insn;
                let _site_idx = site_idx!();
                let field_ic = cached_token!(_site_idx, field_ic);
                if let Some(thrown) = exec_object::field_get($ctx, $module, $frame, *dst, *obj, field_name, field_ic)? {
                    return Ok(Some(thrown));
                }
            }
            Instruction::FieldSet(insn) => {
                let FieldSetInsn { obj, field_name, val } = &**insn;
                let _site_idx = site_idx!();
                let field_ic = cached_token!(_site_idx, field_ic);
                if let Some(thrown) = exec_object::field_set($ctx, $module, $frame, *obj, field_name, *val, field_ic)? {
                    return Ok(Some(thrown));
                }
            }
            Instruction::IsInstance(insn) => exec_object::is_instance($ctx, $module, $frame, insn.dst, insn.obj, &insn.class_name, $func.type_key($block_idx, $instr_idx))?,
            Instruction::AsCast(insn) => {
                if let Some(thrown) = exec_object::as_cast($ctx, $module, $frame, insn.dst, insn.obj,
                    &insn.class_name, $func.type_key($block_idx, $instr_idx))? {
                    return Ok(Some(thrown));
                }
            }
            Instruction::StaticGet(insn) => {
                let StaticGetInsn { dst, field } = &**insn;
                let _site_idx = site_idx!();
                use std::sync::atomic::Ordering;
                let field_id = cached_token!(_site_idx, static_field_tokens)
                    .map(|atom| atom.load(Ordering::Relaxed))
                    .filter(|&id| id != UNRESOLVED);
                if let Some(thrown) = exec_object::static_get($ctx, $module, $frame, *dst, field, field_id)? {
                    return Ok(Some(thrown));
                }
            }
            Instruction::StaticSet(insn) => {
                let StaticSetInsn { field, val } = &**insn;
                let _site_idx = site_idx!();
                use std::sync::atomic::Ordering;
                let field_id = cached_token!(_site_idx, static_field_tokens)
                    .map(|atom| atom.load(Ordering::Relaxed))
                    .filter(|&id| id != UNRESOLVED);
                if let Some(thrown) = exec_object::static_set($ctx, $module, $frame, field, *val, field_id)? {
                    return Ok(Some(thrown));
                }
            }

            // ── Native Interop ───────────────────────────────────────────────
            Instruction::CallNative(insn) if insn.type_name.is_empty() => {
                if let Some(thrown) = exec_call::native_module($ctx, $module, $frame, insn)? {
                    return Ok(Some(thrown));
                }
            }
            #[cfg(feature = "native-interop")]
            Instruction::CallNative(insn) => {
                let CallNativeInsn { dst, module: m, type_name, symbol, args } = &**insn;
                if let Some(thrown) = exec_ffi::ffi_call($ctx, $module, $frame, *dst, m, type_name, symbol, args)? {
                    return Ok(Some(thrown));
                }
            }
            #[cfg(feature = "native-interop")]
            Instruction::CallNativeVtable { vtable_slot, .. } => exec_ffi::ffi_call_vtable(*vtable_slot)?,
            #[cfg(feature = "native-interop")]
            Instruction::PinPtr   { dst, src }   => {
                if let Some(thrown) = exec_ffi::pin_ptr($ctx, $module, $frame, *dst, *src)? {
                    return Ok(Some(thrown));
                }
            }
            #[cfg(feature = "native-interop")]
            Instruction::UnpinPtr { pinned }     => exec_ffi::unpin_ptr($ctx, $frame, *pinned)?,
            #[cfg(not(feature = "native-interop"))]
            Instruction::CallNative(_)
            | Instruction::CallNativeVtable { .. }
            | Instruction::PinPtr { .. }
            | Instruction::UnpinPtr { .. } => {
                anyhow::bail!(
                    "native interop opcode encountered in a build with `native-interop` feature disabled"
                );
            }

            // ── Value Structs ────────────────────────────────────────────────
            Instruction::StructAlloc(insn) => {
                let site = $func.struct_type_site($block_idx, $instr_idx);
                let value = crate::exec::ops::structs::struct_alloc_at(
                    $ctx, $frame.frame_id($ctx), &insn.type_name, insn.size, site);
                $frame.set(insn.dst, value);
            }
            Instruction::StructCopy { dst, src, size } =>
                exec_struct::struct_copy($ctx, $frame, *dst, *src, *size)?,
            Instruction::StructCopyDynamic { dst, src } => {
                if let Err(thrown) = crate::exec::ops::structs::struct_copy_dynamic($ctx, $module, $frame.get(*dst)?, $frame.get(*src)?) {
                    return Ok(Some(thrown));
                }
            }
            Instruction::StructFieldGetPrim(insn) =>
                exec_struct::struct_field_get_prim($ctx, $frame, insn)?,
            Instruction::StructFieldSetPrim(insn) =>
                exec_struct::struct_field_set_prim($ctx, $frame, insn)?,
        }
        Ok(None)
    }};
}

#[cfg(not(debug_assertions))]
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub fn exec_instr(
    ctx: &VmContext, module: &Module, frame: &mut Frame,
    func: &Function, resolved: Option<&ResolvedTokens>, block_idx: usize, instr_idx: usize,
    instr: &Instruction,
) -> Result<Option<Value>> {
    match_instr_with_call_arms!(instr, ctx, module, frame, func, resolved, block_idx, instr_idx;
        Instruction::Call(insn) => {
            let CallInsn { dst, func: fname, args, method_type_args } = &**insn;
            let _site_idx = site_idx_of!(resolved, block_idx, instr_idx);
            stamp_call_site(ctx, func, block_idx, instr_idx);
            let method_token = cached_token_of!(resolved, _site_idx, method_tokens);
            if let Some(thrown) = exec_call::call(ctx, module, frame, *dst, fname, args, method_token, method_type_args)? {
                return Ok(Some(thrown));
            }
            crate::threads::safepoint::check_safepoint(ctx);
        }
        Instruction::Builtin(insn) => {
            let BuiltinInsn { dst, name, args } = &**insn;
            if ctx.exec().has_async_cont() && name == "__async_suspend" {
                return capture_async_suspend(ctx, frame, func, block_idx, instr_idx, *dst, args);
            }
            let _site_idx = site_idx_of!(resolved, block_idx, instr_idx);
            let builtin_id = cached_token_of!(resolved, _site_idx, builtin_tokens).copied();
            let res = exec_call::builtin(ctx, module, frame, *dst, name, args, builtin_id)?;
            if name == "__await_task" && res.is_none() && ctx.exec().has_async_cont() {
                return capture_async_await_task(ctx, frame, func, block_idx, instr_idx, *dst);
            }
            return Ok(res);
        }
        Instruction::CallIndirect { dst, callee, args } => {
            stamp_call_site(ctx, func, block_idx, instr_idx);
            if let Some(thrown) = exec_call::call_indirect(ctx, module, frame, *dst, *callee, args)? {
                return Ok(Some(thrown));
            }
            crate::threads::safepoint::check_safepoint(ctx);
        }
        Instruction::ObjNew(insn) => {
            let ObjNewInsn { dst, class_name, ctor_name, args, type_args: _, stack_alloc, ctor_known } = &**insn;
            let _site_idx = site_idx_of!(resolved, block_idx, instr_idx);
            let site = cached_token_of!(resolved, _site_idx, obj_new);
            return exec_object::obj_new(
                ctx, module, frame, *dst, class_name, ctor_name, args, func.object_args(block_idx, instr_idx), site,
                *stack_alloc, *ctor_known,
            );
        }
        Instruction::VCall(insn) => {
            let VCallInsn { dst, obj, method, args, method_type_args } = &**insn;
            let _site_idx = site_idx_of!(resolved, block_idx, instr_idx);
            stamp_call_site(ctx, func, block_idx, instr_idx);
            let vcall_ic = cached_token_of!(resolved, _site_idx, vcall_ic);
            return exec_vcall::vcall(ctx, module, frame, *dst, *obj, method, args, vcall_ic, method_type_args);
        }
    )
}

#[cfg(debug_assertions)]
#[allow(clippy::too_many_arguments)]
pub fn exec_instr(
    ctx: &VmContext, module: &Module, frame: &mut Frame,
    func: &Function, resolved: Option<&ResolvedTokens>, block_idx: usize, instr_idx: usize,
    instr: &Instruction,
) -> Result<Option<Value>> {
    use super::{exec_call, exec_object, exec_vcall};

    match instr {
        Instruction::Call(insn) => {
            let CallInsn { dst, func: fname, args, method_type_args } = &**insn;
            let site_idx = site_idx_of!(resolved, block_idx, instr_idx);
            stamp_call_site(ctx, func, block_idx, instr_idx);
            let method_token = cached_token_of!(resolved, site_idx, method_tokens);
            if let Some(thrown) = exec_call::call(ctx, module, frame, *dst, fname, args, method_token, method_type_args)? {
                return Ok(Some(thrown));
            }
            crate::threads::safepoint::check_safepoint(ctx);
            Ok(None)
        }
        Instruction::Builtin(insn) => {
            let BuiltinInsn { dst, name, args } = &**insn;
            if ctx.exec().has_async_cont() && name == "__async_suspend" {
                return capture_async_suspend(ctx, frame, func, block_idx, instr_idx, *dst, args);
            }
            let site_idx = site_idx_of!(resolved, block_idx, instr_idx);
            let builtin_id = cached_token_of!(resolved, site_idx, builtin_tokens).copied();
            let res = exec_call::builtin(ctx, module, frame, *dst, name, args, builtin_id)?;
            if name == "__await_task" && res.is_none() && ctx.exec().has_async_cont() {
                return capture_async_await_task(ctx, frame, func, block_idx, instr_idx, *dst);
            }
            Ok(res)
        }
        Instruction::CallIndirect { dst, callee, args } => {
            stamp_call_site(ctx, func, block_idx, instr_idx);
            if let Some(thrown) = exec_call::call_indirect(ctx, module, frame, *dst, *callee, args)? {
                return Ok(Some(thrown));
            }
            crate::threads::safepoint::check_safepoint(ctx);
            Ok(None)
        }
        Instruction::ObjNew(insn) => {
            let ObjNewInsn { dst, class_name, ctor_name, args, type_args: _, stack_alloc, ctor_known } = &**insn;
            let site_idx = site_idx_of!(resolved, block_idx, instr_idx);
            let site = cached_token_of!(resolved, site_idx, obj_new);
            exec_object::obj_new(
                ctx, module, frame, *dst, class_name, ctor_name, args, func.object_args(block_idx, instr_idx), site,
                *stack_alloc, *ctor_known,
            )
        }
        Instruction::VCall(insn) => {
            let VCallInsn { dst, obj, method, args, method_type_args } = &**insn;
            let site_idx = site_idx_of!(resolved, block_idx, instr_idx);
            stamp_call_site(ctx, func, block_idx, instr_idx);
            let vcall_ic = cached_token_of!(resolved, site_idx, vcall_ic);
            exec_vcall::vcall(ctx, module, frame, *dst, *obj, method, args, vcall_ic, method_type_args)
        }
        _ => exec_leaf_instr(ctx, module, frame, func, resolved, block_idx, instr_idx, instr),
    }
}

#[cfg(debug_assertions)]
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn exec_leaf_instr(
    ctx: &VmContext, module: &Module, frame: &mut Frame,
    func: &Function, resolved: Option<&ResolvedTokens>, block_idx: usize, instr_idx: usize,
    instr: &Instruction,
) -> Result<Option<Value>> {
    match_instr_with_call_arms!(instr, ctx, module, frame, func, resolved, block_idx, instr_idx;
        Instruction::Call(_)
        | Instruction::Builtin(_)
        | Instruction::CallIndirect { .. }
        | Instruction::ObjNew(_)
        | Instruction::VCall(_) => unreachable!("call-class instructions handled in exec_instr"),
    )
}

#[inline]
fn stamp_call_site(ctx: &VmContext, func: &Function, block_idx: usize, instr_idx: usize) {
    ctx.exec().set_top_frame_pc(func.linear_offset(block_idx as u32, instr_idx as u32));
}
