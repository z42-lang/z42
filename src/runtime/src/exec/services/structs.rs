//! Core implementation of [`z42_rs::engine::services::StructService`].

use core::ffi::c_void;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_rs::engine::layout::NativeFrame;
use z42_rs::engine::services::{RefOpKind, StructService};
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiU16Span, AbiValue, ModuleHandle, ThreadHandle};

use crate::exec::ops::{object as objops, structs};
use crate::object::StructTypeCell;

use super::{
    abi_str, abi_to_val, active_module, baked_str, lazy_frame_id, module_ref, native_regs,
    native_regs_mut, opaque_mta, raise_op_error, val_to_abi, vm_ref,
};

unsafe extern "C" fn struct_alloc(
    thread: ThreadHandle,
    site_ptr: *const c_void,
    type_name: AbiStr,
    size: u32,
    frame_id_ptr: *mut u32,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let name = unsafe { abi_str(type_name) }.unwrap_or("<invalid>");
    let fid = unsafe { lazy_frame_id(ctx, frame_id_ptr) };
    let val = if let Some(site) = unsafe { super::aot_sites::resolve_struct_type_site(ctx, site_ptr) } {
        structs::struct_alloc_at(ctx, fid, name, size, site)
    } else {
        let cell = StructTypeCell::new();
        structs::struct_alloc_at(ctx, fid, name, size, &cell)
    };
    *out_val = val_to_abi(val);
    ComponentStatus::OK
}

unsafe extern "C" fn method_struct_alloc(
    thread: ThreadHandle,
    module: ModuleHandle,
    frame_id_ptr: *mut u32,
    mta: AbiOpaqueSpan,
    param_index: u32,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let fid = unsafe { lazy_frame_id(ctx, frame_id_ptr) };
    let mta_slice = unsafe { opaque_mta(mta) };
    match structs::method_struct_alloc(ctx, module, fid, mta_slice, param_index as usize) {
        Ok(value) => {
            *out_val = val_to_abi(value);
            ComponentStatus::OK
        }
        Err(thrown) => {
            ctx.exec().set_exception(thrown);
            ComponentStatus::THROWN
        }
    }
}

unsafe extern "C" fn struct_copy(
    thread: ThreadHandle,
    dst: AbiValue,
    src: AbiValue,
    size: u32,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let dst_v = abi_to_val(dst);
    let src_v = abi_to_val(src);
    match structs::struct_copy_val(ctx, &dst_v, &src_v, size) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => raise_op_error(ctx, ctx.module().map(|m| &**m), err.into()),
    }
}

unsafe extern "C" fn struct_copy_dynamic(
    thread: ThreadHandle,
    module: ModuleHandle,
    dst: AbiValue,
    src: AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let dst_v = abi_to_val(dst);
    let src_v = abi_to_val(src);
    match structs::struct_copy_dynamic(ctx, module, &dst_v, &src_v) {
        Ok(()) => ComponentStatus::OK,
        Err(thrown) => {
            ctx.exec().set_exception(thrown);
            ComponentStatus::THROWN
        }
    }
}

#[inline(always)]
fn try_cached_field_offset(
    cache: Option<&std::sync::atomic::AtomicU64>,
    base_v: &crate::object::Value,
) -> Option<u32> {
    use std::sync::atomic::Ordering::Relaxed;
    let word = cache?.load(Relaxed);
    if (word & structs::STRUCT_FIELD_CACHE_VALID) == 0 {
        return None;
    }
    let root_is_struct = (word & structs::STRUCT_FIELD_CACHE_IS_STRUCT) != 0;
    structs::base_space_matches(root_is_struct, base_v).then_some(word as u32)
}

unsafe extern "C" fn struct_field_get_prim(
    thread: ThreadHandle,
    base: AbiValue,
    root_type: AbiStr,
    path: AbiU16Span,
    kind: u8,
    cache_ptr: *const c_void,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let base_v = abi_to_val(base);
    let cache = unsafe { super::aot_sites::resolve_struct_field_ic(ctx, None, cache_ptr) };
    let offset = if let Some(off) = try_cached_field_offset(cache, &base_v) {
        off
    } else {
        let Some(root) = (unsafe { abi_str(root_type) }) else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        let path_slice = unsafe { path.as_slice() };
        match structs::resolve_for_access_cached(
            ctx,
            root,
            path_slice,
            &base_v,
            cache,
            "StructFieldGetPrim",
        ) {
            Ok(off) => off,
            Err(err) => return raise_op_error(ctx, ctx.module().map(|m| &**m), err.into()),
        }
    };
    match objops::struct_field_get_val(ctx, &base_v, offset, kind) {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, ctx.module().map(|m| &**m), err.into()),
    }
}

unsafe extern "C" fn struct_field_set_prim(
    thread: ThreadHandle,
    base: AbiValue,
    root_type: AbiStr,
    path: AbiU16Span,
    kind: u8,
    cache_ptr: *const c_void,
    val: AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let base_v = abi_to_val(base);
    let val_v = abi_to_val(val);
    let cache = unsafe { super::aot_sites::resolve_struct_field_ic(ctx, None, cache_ptr) };
    let offset = if let Some(off) = try_cached_field_offset(cache, &base_v) {
        off
    } else {
        let Some(root) = (unsafe { abi_str(root_type) }) else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        let path_slice = unsafe { path.as_slice() };
        match structs::resolve_for_access_cached(
            ctx,
            root,
            path_slice,
            &base_v,
            cache,
            "StructFieldSetPrim",
        ) {
            Ok(off) => off,
            Err(err) => return raise_op_error(ctx, ctx.module().map(|m| &**m), err.into()),
        }
    };
    match objops::struct_field_set_val(ctx, &base_v, offset, kind, &val_v) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => raise_op_error(ctx, ctx.module().map(|m| &**m), err.into()),
    }
}

unsafe extern "C" fn struct_alloc_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    type_ptr: *const u8,
    type_len: usize,
    size: u32,
    site_ptr: *const c_void,
) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    let name = unsafe { baked_str(type_ptr, type_len) };
    let fid = unsafe { lazy_frame_id(ctx, &mut (*frame).frame_id) };
    let val = if let Some(site) = unsafe { super::aot_sites::resolve_struct_type_site(ctx, site_ptr) } {
        structs::struct_alloc_at(ctx, fid, name, size, site)
    } else {
        let cell = StructTypeCell::new();
        structs::struct_alloc_at(ctx, fid, name, size, &cell)
    };
    unsafe { native_regs_mut(frame)[dst as usize] = val };
}

unsafe extern "C" fn struct_alloc_cached_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    site_ptr: *const c_void,
) -> u8 {
    let (Some(ctx), false) = (unsafe { vm_ref(thread) }, frame.is_null()) else {
        return 1;
    };
    if (dst as usize) >= unsafe { (*frame).regs.len } {
        return 1;
    }
    let Some(site) = (unsafe { site_ptr.cast::<StructTypeCell>().as_ref() }) else {
        return 1;
    };
    let Some(td) = site.get() else {
        return 1;
    };
    let fid = unsafe { lazy_frame_id(ctx, &mut (*frame).frame_id) };
    let Some(val) = ctx.exec().alloc_struct_descriptor(fid, td, |_, _| {}) else {
        return 1;
    };
    unsafe { native_regs_mut(frame)[dst as usize] = val };
    0
}

unsafe extern "C" fn struct_field_get_cached_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    base: u32,
    kind: u8,
    cache_ptr: *const c_void,
) -> u8 {
    let (Some(ctx), false) = (unsafe { vm_ref(thread) }, frame.is_null()) else {
        return 1;
    };
    let regs = unsafe { native_regs(frame) };
    let (Some(&base_v), true) = (regs.get(base as usize), (dst as usize) < regs.len()) else {
        return 1;
    };
    let cache = unsafe { cache_ptr.cast::<std::sync::atomic::AtomicU64>().as_ref() };
    let Some(offset) = try_cached_field_offset(cache, &base_v) else {
        return 1;
    };
    let Ok(val) = objops::struct_field_get_val(ctx, &base_v, offset, kind) else {
        return 1;
    };
    unsafe { native_regs_mut(frame)[dst as usize] = val };
    0
}

unsafe extern "C" fn struct_field_get_scalar_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    base: u32,
    kind: u8,
    cache_ptr: *const c_void,
    out_bits: *mut u64,
) -> u8 {
    let (Some(ctx), false, Some(out_bits)) = (
        unsafe { vm_ref(thread) },
        frame.is_null(),
        unsafe { out_bits.as_mut() },
    ) else {
        return 1;
    };
    let regs = unsafe { native_regs(frame) };
    let Some(&base_v) = regs.get(base as usize) else {
        return 1;
    };
    let cache = unsafe { cache_ptr.cast::<std::sync::atomic::AtomicU64>().as_ref() };
    let Some(offset) = try_cached_field_offset(cache, &base_v) else {
        return 1;
    };
    let Ok(val) = objops::struct_field_get_val(ctx, &base_v, offset, kind) else {
        return 1;
    };
    *out_bits = match val {
        crate::object::Value::I64(n) => n as u64,
        crate::object::Value::F64(f) => f.to_bits(),
        crate::object::Value::Bool(b) => u64::from(b),
        crate::object::Value::Char(c) => u64::from(c as u32),
        _ => return 1,
    };
    0
}

unsafe extern "C" fn struct_field_set_cached_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    base: u32,
    val: u32,
    kind: u8,
    cache_ptr: *const c_void,
) -> u8 {
    let (Some(ctx), false) = (unsafe { vm_ref(thread) }, frame.is_null()) else {
        return 1;
    };
    let regs = unsafe { native_regs(frame) };
    let (Some(&base_v), Some(&val_v)) = (regs.get(base as usize), regs.get(val as usize)) else {
        return 1;
    };
    let cache = unsafe { cache_ptr.cast::<std::sync::atomic::AtomicU64>().as_ref() };
    let Some(offset) = try_cached_field_offset(cache, &base_v) else {
        return 1;
    };
    let Ok(()) = objops::struct_field_set_val(ctx, &base_v, offset, kind, &val_v) else {
        return 1;
    };
    0
}

unsafe extern "C" fn struct_field_set_scalar_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    base: u32,
    raw_bits: u64,
    kind: u8,
    cache_ptr: *const c_void,
) -> u8 {
    let (Some(ctx), false) = (unsafe { vm_ref(thread) }, frame.is_null()) else {
        return 1;
    };
    let regs = unsafe { native_regs(frame) };
    let Some(&base_v) = regs.get(base as usize) else {
        return 1;
    };
    let cache = unsafe { cache_ptr.cast::<std::sync::atomic::AtomicU64>().as_ref() };
    let Some(offset) = try_cached_field_offset(cache, &base_v) else {
        return 1;
    };
    let val_v = match kind {
        crate::object::TAG_F32 | crate::object::TAG_F64 => {
            crate::object::Value::F64(f64::from_bits(raw_bits))
        }
        crate::object::TAG_BOOL => crate::object::Value::Bool(raw_bits != 0),
        crate::object::TAG_CHAR => {
            crate::object::Value::Char(char::from_u32(raw_bits as u32).unwrap_or('\0'))
        }
        crate::object::TAG_I8
        | crate::object::TAG_I16
        | crate::object::TAG_I32
        | crate::object::TAG_I64
        | crate::object::TAG_U8
        | crate::object::TAG_U16
        | crate::object::TAG_U32
        | crate::object::TAG_U64 => crate::object::Value::I64(raw_bits as i64),
        _ => return 1,
    };
    let Ok(()) = objops::struct_field_set_val(ctx, &base_v, offset, kind, &val_v) else {
        return 1;
    };
    0
}

unsafe extern "C" fn struct_copy_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    src: u32,
    size: u32,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let regs = unsafe { native_regs(frame) };
    let (Some(d), Some(s)) = (regs.get(dst as usize), regs.get(src as usize)) else {
        let missing = if regs.get(dst as usize).is_none() { dst } else { src };
        let _ = super::record_internal_error(ctx, anyhow::anyhow!("undefined register %{missing}"));
        return 4;
    };
    match structs::struct_copy_val(ctx, d, s, size) {
        Ok(()) => 0,
        Err(err) => super::status_to_frame_rc(raise_op_error(ctx, active_module(ctx), err.into())),
    }
}

unsafe extern "C" fn box_struct_slot(
    thread: ThreadHandle,
    slot_idx: u32,
    owner_frame_id: u32,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    match structs::box_struct_slot(ctx, slot_idx, owner_frame_id) {
        Ok(boxed) => {
            *out_val = val_to_abi(boxed);
            ComponentStatus::OK
        }
        Err(err) => super::record_internal_error(ctx, err),
    }
}

unsafe extern "C" fn ref_op(
    thread: ThreadHandle,
    module: ModuleHandle,
    req: *const z42_rs::engine::services::AbiRefOpReq,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(req) = (unsafe { req.as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let z42_rs::engine::services::AbiRefOpReq {
        op,
        _pad: _,
        slot_or_idx,
        frame_id_ptr,
        a,
        b,
        name,
    } = *req;
    let module_opt = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));
    match op {
        RefOpKind::LoadLocalAddr => {
            let Some(out_val) = (unsafe { out_val.as_mut() }) else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            let depth = ctx.exec().frame_stack_depth();
            let frame_idx = depth.saturating_sub(1) as u32;
            let fid = unsafe { lazy_frame_id(ctx, frame_id_ptr) };
            let r = ctx
                .exec()
                .alloc_ref(fid, crate::object::RefKind::Stack { frame_idx, slot: slot_or_idx });
            *out_val = val_to_abi(r);
            ComponentStatus::OK
        }
        RefOpKind::LoadElemAddr => {
            let Some(out_val) = (unsafe { out_val.as_mut() }) else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            let arr_v = abi_to_val(a);
            let idx_v = abi_to_val(b);
            match objops::check_elem_addr(&arr_v, &idx_v) {
                Ok((gc_ref, idx)) => {
                    let fid = unsafe { lazy_frame_id(ctx, frame_id_ptr) };
                    let r = ctx
                        .exec()
                        .alloc_ref(fid, crate::object::RefKind::Array { gc_ref, idx });
                    *out_val = val_to_abi(r);
                    ComponentStatus::OK
                }
                Err(err) => raise_op_error(ctx, module_opt, err),
            }
        }
        RefOpKind::LoadFieldAddr => {
            let Some(out_val) = (unsafe { out_val.as_mut() }) else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            let obj_v = abi_to_val(a);
            let field_name = unsafe { abi_str(name) }.unwrap_or("");
            match objops::check_field_addr(&obj_v, field_name) {
                Ok(gc_ref) => {
                    let fid = unsafe { lazy_frame_id(ctx, frame_id_ptr) };
                    let r = ctx.exec().alloc_ref(
                        fid,
                        crate::object::RefKind::Field {
                            gc_ref,
                            field_name: field_name.to_owned(),
                        },
                    );
                    *out_val = val_to_abi(r);
                    ComponentStatus::OK
                }
                Err(err) => raise_op_error(ctx, module_opt, err),
            }
        }
        RefOpKind::CopyIn => {
            let Some(out_val) = (unsafe { out_val.as_mut() }) else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            let ref_frame_id = unsafe { frame_id_ptr.as_ref().copied().unwrap_or(0) };
            let kind = match ctx.exec().ref_kind(slot_or_idx, ref_frame_id) {
                Ok(k) => k,
                Err(err) => return super::record_internal_error(ctx, err),
            };
            match crate::exec::ops::references::deref_ref(&kind, ctx) {
                Ok(v) => {
                    *out_val = val_to_abi(v);
                    ComponentStatus::OK
                }
                Err(err) => super::record_internal_error(ctx, err),
            }
        }
        RefOpKind::WriteBack => {
            let ref_frame_id = unsafe { frame_id_ptr.as_ref().copied().unwrap_or(0) };
            let kind = match ctx.exec().ref_kind(slot_or_idx, ref_frame_id) {
                Ok(k) => k,
                Err(err) => return super::record_internal_error(ctx, err),
            };
            let final_val = abi_to_val(a);
            match crate::exec::ops::references::store_thru_ref(&kind, final_val, ctx) {
                Ok(()) => ComponentStatus::OK,
                Err(err) => super::record_internal_error(ctx, err),
            }
        }
        RefOpKind::StageReturn => {
            let ref_frame_id = unsafe { frame_id_ptr.as_ref().copied().unwrap_or(0) };
            let wbs: &[z42_abi::types::AbiRefWriteback] =
                if name.ptr.is_null() || name.len == 0 {
                    &[]
                } else {
                    // SAFETY: caller passes a valid `AbiRefWriteback` slice via `name.{ptr,len}`.
                    unsafe {
                        core::slice::from_raw_parts(
                            name.ptr.cast::<z42_abi::types::AbiRefWriteback>(),
                            name.len,
                        )
                    }
                };
            match crate::exec::ops::references::stage_return_ref(ctx, slot_or_idx, ref_frame_id, wbs) {
                Ok(()) => ComponentStatus::OK,
                Err(err) => super::record_internal_error(ctx, err),
            }
        }
        RefOpKind::FinishReturn => {
            let Some(out_val) = (unsafe { out_val.as_mut() }) else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            match crate::exec::ops::references::finish_return_ref(ctx) {
                Ok(v) => {
                    *out_val = val_to_abi(v);
                    ComponentStatus::OK
                }
                Err(err) => super::record_internal_error(ctx, err),
            }
        }
    }
}

pub(super) static SERVICE: StructService = StructService {
    header: ApiHeader::of::<StructService>(StructService::VERSION),
    struct_alloc,
    struct_alloc_frame,
    struct_alloc_cached_frame,
    method_struct_alloc,
    struct_copy,
    struct_copy_frame,
    struct_copy_dynamic,
    struct_field_get_prim,
    struct_field_get_cached_frame,
    struct_field_get_scalar_frame,
    struct_field_set_prim,
    struct_field_set_cached_frame,
    struct_field_set_scalar_frame,
    box_struct_slot,
    ref_op,
};
