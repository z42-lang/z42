//! Core implementation of [`z42_abi::services::StructService`].

use core::ffi::c_void;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_abi::services::{RefOpKind, StructService};
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiU16Span, AbiValue, ModuleHandle, ThreadHandle};

use crate::exec::ops::structs;
use crate::object::StructTypeCell;

use super::{
    abi_str, abi_to_val, module_ref, raise_op_error, record_internal_error, val_to_abi, vm_ref,
};

unsafe extern "C" fn struct_alloc(
    thread: ThreadHandle,
    _module: ModuleHandle,
    site_ptr: *const c_void,
    type_name: AbiStr,
    size: u32,
    frame_id: u32,
    _mta: AbiOpaqueSpan,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(type_name) = (unsafe { abi_str(type_name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let fallback = StructTypeCell::new();
    let site = unsafe { site_ptr.cast::<StructTypeCell>().as_ref() }.unwrap_or(&fallback);
    let fid = if frame_id == 0 {
        ctx.exec().next_frame_id()
    } else {
        frame_id
    };
    let val = structs::struct_alloc_at(ctx, fid, type_name, size, site);
    *out_val = val_to_abi(val);
    ComponentStatus::OK
}

unsafe extern "C" fn struct_copy(
    thread: ThreadHandle,
    src: AbiValue,
    size: u32,
    frame_id: u32,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let dst_val = abi_to_val(*out_val);
    let src_val = abi_to_val(src);
    let _ = frame_id;
    match structs::struct_copy_val(ctx, &dst_val, &src_val, size) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => raise_op_error(ctx, None, err.into()),
    }
}

unsafe extern "C" fn struct_copy_dynamic(
    thread: ThreadHandle,
    dst: AbiValue,
    src: AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = ctx.module() else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let dst_val = abi_to_val(dst);
    let src_val = abi_to_val(src);
    match structs::struct_copy_dynamic(ctx, module, &dst_val, &src_val) {
        Ok(()) => ComponentStatus::OK,
        Err(exc) => {
            ctx.exec().set_exception(exc);
            ComponentStatus::THROWN
        }
    }
}

unsafe extern "C" fn struct_field_get_prim(
    thread: ThreadHandle,
    base: AbiValue,
    root_type: AbiStr,
    path: AbiU16Span,
    kind: u8,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(root) = (unsafe { abi_str(root_type) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let path_slice = unsafe { path.as_slice() };
    let base_val = abi_to_val(base);
    let off = match structs::resolve_for_access(ctx, root, path_slice, &base_val, "StructFieldGetPrim") {
        Ok(off) => off,
        Err(err) => return record_internal_error(ctx, err),
    };
    match crate::exec::ops::object::struct_field_get_val(ctx, &base_val, off, kind) {
        Ok(val) => {
            *out_val = val_to_abi(val);
            ComponentStatus::OK
        }
        Err(err) => record_internal_error(ctx, err),
    }
}

unsafe extern "C" fn struct_field_set_prim(
    thread: ThreadHandle,
    base: AbiValue,
    root_type: AbiStr,
    path: AbiU16Span,
    kind: u8,
    val: AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(root) = (unsafe { abi_str(root_type) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let path_slice = unsafe { path.as_slice() };
    let base_val = abi_to_val(base);
    let val = abi_to_val(val);
    let off = match structs::resolve_for_access(ctx, root, path_slice, &base_val, "StructFieldSetPrim") {
        Ok(off) => off,
        Err(err) => return record_internal_error(ctx, err),
    };
    match crate::exec::ops::object::struct_field_set_val(ctx, &base_val, off, kind, &val) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => record_internal_error(ctx, err),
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
        Ok(val) => {
            *out_val = val_to_abi(val);
            ComponentStatus::OK
        }
        Err(err) => record_internal_error(ctx, err),
    }
}

unsafe extern "C" fn ref_op(
    thread: ThreadHandle,
    module: ModuleHandle,
    op: RefOpKind,
    frame_id: u32,
    a: AbiValue,
    b: AbiValue,
    slot_or_idx: u32,
    name: AbiStr,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(_ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let _ = (module_ref, name, frame_id, a, b, slot_or_idx);
    match op {
        RefOpKind::LoadLocalAddr
        | RefOpKind::LoadElemAddr
        | RefOpKind::LoadFieldAddr
        | RefOpKind::CopyIn
        | RefOpKind::WriteBack => {
            *out_val = AbiValue::NULL;
            let _ = module;
            ComponentStatus::UNAVAILABLE
        }
    }
}

pub(super) static SERVICE: StructService = StructService {
    header: ApiHeader::of::<StructService>(StructService::VERSION),
    struct_alloc,
    struct_copy,
    struct_copy_dynamic,
    struct_field_get_prim,
    struct_field_set_prim,
    box_struct_slot,
    ref_op,
};
