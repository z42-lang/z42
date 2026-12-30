//! Lazy resolution of AOT odd-tagged site cookies (`encode_aot_site`) and package-local
//! `ConstStr` indices (`AOT_LOCAL_STR_BIT`) against the active caller frame's [`Function`].
//!
//! Offline AOT compilation has no live VM addresses, so process-dependent pointers
//! (`ic_ptr`, `token_ptr`, `site_ptr`, `type_key_ptr`, `catch_key_ptr`, `cache_ptr`, and
//! non-empty `array_type_raw` / `object_args_raw` / `mta.ptr` / `type_args.ptr`) are baked as
//! odd-tagged site cookies (`(linear_offset << 1) | 1`). Every helper below checks
//! `!is_aot_site(ptr)` first so JIT and interpreter callers pay a single bit-test.

use core::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64};
use std::sync::{Arc, OnceLock};

use z42_abi::types::AbiOpaqueSpan;
use z42_rs::engine::layout::{decode_aot_site, is_aot_site, AOT_LOCAL_STR_BIT};

use crate::metadata::dispatch::{FieldIc, ObjNewSite, VCallIc};
use crate::metadata::resolve::ResolvedTokens;
use crate::metadata::{Function, Module};
use crate::object::tokens::TypeKeyCell;
use crate::object::{ElemType, ElemTypeInfo, StructTypeCell, TypeArgs, TypeArgsInfo};
use crate::vm::VmContext;
use crate::zpkg::Instruction;

#[inline]
pub(super) fn caller_func(ctx: &VmContext) -> Option<&Function> {
    let (func_ptr, _) = ctx.exec().top_vm_frame_site()?;
    unsafe { func_ptr.as_ref() }
}

#[inline]
fn caller_site(ctx: &VmContext, tagged_ptr: *const c_void) -> Option<(&Function, usize, usize)> {
    let func = caller_func(ctx)?;
    let linear_offset = decode_aot_site(tagged_ptr)?;
    let (b, i) = func.offset_to_site(linear_offset);
    Some((func, b as usize, i as usize))
}

#[inline]
fn ensure_resolved<'a>(ctx: &VmContext, module: &Module, func: &'a Function) -> &'a ResolvedTokens {
    if let Some(res) = func.resolved.get() {
        return res;
    }
    crate::metadata::resolve::resolve_function_tokens(func, module, &ctx.resolve_services());
    static EMPTY: OnceLock<ResolvedTokens> = OnceLock::new();
    func.resolved
        .get()
        .map(|b| &**b)
        .unwrap_or_else(|| EMPTY.get_or_init(ResolvedTokens::default))
}

#[inline(always)]
pub(super) fn resolve_const_str_idx(ctx: &VmContext, str_idx: u32) -> u32 {
    if (str_idx & AOT_LOCAL_STR_BIT) == 0 {
        return str_idx;
    }
    let local = str_idx & !AOT_LOCAL_STR_BIT;
    caller_func(ctx).map_or(local, |f| f.resolve_str_id(local))
}

#[inline(always)]
pub(super) unsafe fn resolve_field_ic<'a>(
    ctx: &'a VmContext,
    module: Option<&Module>,
    ic_ptr: *const c_void,
) -> Option<&'a FieldIc> {
    if !is_aot_site(ic_ptr) {
        return unsafe { ic_ptr.cast::<FieldIc>().as_ref() };
    }
    let m = module.or_else(|| super::active_module(ctx))?;
    let (func, b, i) = caller_site(ctx, ic_ptr)?;
    let res = ensure_resolved(ctx, m, func);
    let site_idx = res.site_at(b, i)?;
    res.field_ic.get(site_idx as usize)
}

#[inline(always)]
pub(super) unsafe fn resolve_type_key<'a>(
    ctx: &'a VmContext,
    site_ptr: *const c_void,
) -> Option<&'a TypeKeyCell> {
    if !is_aot_site(site_ptr) {
        return unsafe { site_ptr.cast::<TypeKeyCell>().as_ref() };
    }
    let (func, b, i) = caller_site(ctx, site_ptr)?;
    let block = func.body().blocks.get(b)?;
    if i >= block.instructions.len() {
        return None;
    }
    Some(func.type_key(b, i))
}

#[inline(always)]
pub(super) unsafe fn resolve_catch_key<'a>(
    ctx: &'a VmContext,
    key_ptr: *const c_void,
) -> Option<&'a TypeKeyCell> {
    if !is_aot_site(key_ptr) {
        return unsafe { key_ptr.cast::<TypeKeyCell>().as_ref() };
    }
    let func = caller_func(ctx)?;
    let ei = decode_aot_site(key_ptr)? as usize;
    if ei >= func.exception_table().len() {
        return None;
    }
    Some(func.catch_key(ei))
}

#[inline(always)]
pub(super) unsafe fn resolve_typeof_args<'a>(
    ctx: &'a VmContext,
    span: AbiOpaqueSpan,
) -> &'a [Arc<str>] {
    if !is_aot_site(span.ptr) {
        return unsafe { super::opaque_mta(span) };
    }
    let Some((func, b, i)) = caller_site(ctx, span.ptr) else {
        return &[];
    };
    match func.body().blocks.get(b).and_then(|blk| blk.instructions.get(i)) {
        Some(Instruction::Typeof(t)) => &t.type_args,
        _ => &[],
    }
}

#[inline(always)]
pub(super) unsafe fn resolve_call_mta<'a>(
    ctx: &'a VmContext,
    span: AbiOpaqueSpan,
) -> &'a [Arc<str>] {
    if !is_aot_site(span.ptr) {
        return unsafe { super::opaque_mta(span) };
    }
    let Some((func, b, i)) = caller_site(ctx, span.ptr) else {
        return &[];
    };
    match func.body().blocks.get(b).and_then(|blk| blk.instructions.get(i)) {
        Some(Instruction::Call(c)) => &c.method_type_args,
        Some(Instruction::VCall(v)) => &v.method_type_args,
        _ => &[],
    }
}

#[inline(always)]
pub(super) unsafe fn resolve_fn_ref_token<'a>(
    ctx: &'a VmContext,
    module: &Module,
    token_ptr: *const c_void,
) -> Option<&'a AtomicU32> {
    if !is_aot_site(token_ptr) {
        return unsafe { token_ptr.cast::<AtomicU32>().as_ref() };
    }
    let (func, b, i) = caller_site(ctx, token_ptr)?;
    let res = ensure_resolved(ctx, module, func);
    let site_idx = res.site_at(b, i)?;
    res.fn_ref_tokens.get(site_idx as usize)
}

#[inline(always)]
pub(super) unsafe fn resolve_method_token<'a>(
    ctx: &'a VmContext,
    module: &Module,
    ic_ptr: *const c_void,
) -> Option<&'a AtomicU32> {
    if !is_aot_site(ic_ptr) {
        return unsafe { ic_ptr.cast::<AtomicU32>().as_ref() };
    }
    let (func, b, i) = caller_site(ctx, ic_ptr)?;
    let res = ensure_resolved(ctx, module, func);
    let site_idx = res.site_at(b, i)?;
    res.method_tokens.get(site_idx as usize)
}

#[inline(always)]
pub(super) unsafe fn resolve_vcall_ic<'a>(
    ctx: &'a VmContext,
    module: &Module,
    ic_ptr: *const c_void,
) -> Option<&'a VCallIc> {
    if !is_aot_site(ic_ptr) {
        return unsafe { ic_ptr.cast::<VCallIc>().as_ref() };
    }
    let (func, b, i) = caller_site(ctx, ic_ptr)?;
    let res = ensure_resolved(ctx, module, func);
    let site_idx = res.site_at(b, i)?;
    res.vcall_ic.get(site_idx as usize)
}

#[inline(always)]
pub(super) unsafe fn resolve_obj_new_site<'a>(
    ctx: &'a VmContext,
    module: &Module,
    site_ptr: *const c_void,
) -> Option<&'a ObjNewSite> {
    if !is_aot_site(site_ptr) {
        return unsafe { site_ptr.cast::<ObjNewSite>().as_ref() };
    }
    let (func, b, i) = caller_site(ctx, site_ptr)?;
    let res = ensure_resolved(ctx, module, func);
    let site_idx = res.site_at(b, i)?;
    res.obj_new.get(site_idx as usize)
}

#[inline(always)]
pub(super) unsafe fn resolve_obj_new_type_args(
    ctx: &VmContext,
    type_args: *const c_void,
) -> TypeArgs {
    if type_args.is_null() {
        return TypeArgs::default();
    }
    if !is_aot_site(type_args) {
        return unsafe { TypeArgs::from_raw(type_args.cast::<TypeArgsInfo>()) };
    }
    let Some((func, b, i)) = caller_site(ctx, type_args) else {
        return TypeArgs::default();
    };
    let Some(block) = func.body().blocks.get(b) else {
        return TypeArgs::default();
    };
    if i >= block.instructions.len() {
        return TypeArgs::default();
    }
    func.object_args(b, i)
}

#[inline(always)]
pub(super) unsafe fn resolve_array_elem_type(
    ctx: &VmContext,
    elem_type_raw: *const c_void,
) -> ElemType {
    if elem_type_raw.is_null() {
        return ElemType::empty();
    }
    if !is_aot_site(elem_type_raw) {
        return unsafe { ElemType::from_raw(elem_type_raw.cast::<ElemTypeInfo>()) };
    }
    let Some((func, b, i)) = caller_site(ctx, elem_type_raw) else {
        return ElemType::empty();
    };
    let Some(block) = func.body().blocks.get(b) else {
        return ElemType::empty();
    };
    if i >= block.instructions.len() {
        return ElemType::empty();
    }
    func.array_type(b, i)
}

#[inline(always)]
pub(super) unsafe fn resolve_struct_type_site<'a>(
    ctx: &'a VmContext,
    site_ptr: *const c_void,
) -> Option<&'a StructTypeCell> {
    if !is_aot_site(site_ptr) {
        return unsafe { site_ptr.cast::<StructTypeCell>().as_ref() };
    }
    let (func, b, i) = caller_site(ctx, site_ptr)?;
    let block = func.body().blocks.get(b)?;
    if i >= block.instructions.len() {
        return None;
    }
    Some(func.struct_type_site(b, i))
}

#[inline(always)]
pub(super) unsafe fn resolve_struct_field_ic<'a>(
    ctx: &'a VmContext,
    module: Option<&Module>,
    cache_ptr: *const c_void,
) -> Option<&'a AtomicU64> {
    if !is_aot_site(cache_ptr) {
        return unsafe { cache_ptr.cast::<AtomicU64>().as_ref() };
    }
    let m = module.or_else(|| super::active_module(ctx))?;
    let (func, b, i) = caller_site(ctx, cache_ptr)?;
    let res = ensure_resolved(ctx, m, func);
    let site_idx = res.site_at(b, i)?;
    res.struct_field_ic.get(site_idx as usize)
}
