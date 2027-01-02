//! Virtual call (`jit_vcall*`) and direct `ObjNew` (`jit_obj_new_direct`) IC/PIC helpers.

use core::ffi::c_void;
use std::sync::atomic::Ordering;

use z42_abi::component::ComponentStatus;
use z42_abi::types::{AbiCallArgs, AbiOpaqueSpan, AbiValue, ThreadHandle};
use crate::engine::layout::{object_type_id, try_inline_vcall_ic, NativeFrame, VmLayout};
use crate::engine::scalar::{FIELD_EXPR_PIC_CLAIMING, FIELD_EXPR_PIC_EMPTY};

use crate::engine::native::engine::NativeEngineRuntime;
use crate::engine::native::frame::{frame_regs, frame_regs_mut, FnEntry, TopPcGuard};
use crate::engine::native::ic::{
    JitAppendIc, JitDirectCallIc, JitVCallDirectIc, JitVCallFieldExprPic, CALL_IC_GUARDED_FIELD,
    CALL_IC_GUARDED_KEY, CALL_IC_INDEX_GET,
};
use crate::engine::native::services::ServiceBundle;

use super::call::install_vcall_leaf_pic;
use super::call_with_args;

pub unsafe fn claim_vcall_direct_ic_slot(
    ic: &JitVCallDirectIc,
    expected_tid: u32,
) -> Option<&JitDirectCallIc> {
    for slot in &ic.slots {
        match slot.expected_tid.compare_exchange(
            u32::MAX,
            expected_tid,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(slot),
            Err(existing) if existing == expected_tid => return None,
            Err(_) => continue,
        }
    }
    None
}

unsafe fn publish_vcall_direct_ic(
    svc: &ServiceBundle,
    ctx: ThreadHandle,
    entry: &FnEntry,
    direct_ic_ptr: *const JitVCallDirectIc,
    expected_tid: u32,
) {
    if direct_ic_ptr.is_null()
        || entry.code_ptr().is_null()
        || entry.call_init_ready_ptr.is_null()
        || entry.barrier_epoch_ptr.is_null()
    {
        return;
    }
    let req_len = (entry.max_reg + 1).max(entry.param_count).max(1);
    let Ok(frame_len) = u32::try_from(req_len) else {
        return;
    };
    let ic = unsafe { &*direct_ic_ptr };
    if let Some(slot) = unsafe { claim_vcall_direct_ic_slot(ic, expected_tid) } {
        slot.func.store(entry.func.cast_mut(), Ordering::Relaxed);
        slot.ready_ptr.store(
            entry.call_init_ready_ptr.cast::<c_void>().cast_mut(),
            Ordering::Relaxed,
        );
        slot.epoch_ptr.store(
            entry.barrier_epoch_ptr.cast::<c_void>().cast_mut(),
            Ordering::Relaxed,
        );
        slot.frame_len.store(frame_len, Ordering::Relaxed);
        entry.code.bind_ic_code_ptr(&slot.code_ptr);
    }
    if let Some(slab) = unsafe { svc.reg_slab(ctx) } {
        let hdr = unsafe { &*slab.slab_ptr };
        if hdr.cap == 0 {
            let _ = unsafe { (slab.push_chunk)(ctx, req_len) };
        }
    }
}

pub unsafe fn claim_vcall_field_expr_slot(
    pic: &JitVCallFieldExprPic,
    tid: u32,
    meta: u64,
    offsets: u64,
) -> bool {
    for slot in &pic.slots {
        let cur = slot.meta.load(Ordering::Acquire);
        if (cur as u32) == tid {
            return false;
        }
        if cur != FIELD_EXPR_PIC_EMPTY {
            continue;
        }
        match slot.meta.compare_exchange(
            FIELD_EXPR_PIC_EMPTY,
            FIELD_EXPR_PIC_CLAIMING,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                slot.offsets.store(offsets, Ordering::Relaxed);
                slot.meta.store(meta, Ordering::Release);
                return true;
            }
            Err(existing) if (existing as u32) == tid => return false,
            Err(_) => continue,
        }
    }
    false
}

unsafe fn try_publish_vcall_field_expr(
    layout: &VmLayout,
    entry: &FnEntry,
    tid: u32,
    arg0: Option<AbiValue>,
    field_expr_pic_ptr: *const JitVCallFieldExprPic,
) {
    if field_expr_pic_ptr.is_null() {
        return;
    }
    let Some(expr) = entry.field_expr else {
        return;
    };
    #[cfg(target_pointer_width = "64")]
    if let Some((meta, offsets)) = unsafe { expr.resolve_slot(layout, tid, arg0) } {
        let pic = unsafe { &*field_expr_pic_ptr };
        let _ = unsafe { claim_vcall_field_expr_slot(pic, tid, meta, offsets) };
    }
    #[cfg(not(target_pointer_width = "64"))]
    let _ = (layout, expr, tid, arg0);
}

#[allow(clippy::too_many_arguments)]
unsafe fn vcall_impl<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
    direct_ic_ptr: *const JitVCallDirectIc,
    field_expr_pic_ptr: *const JitVCallFieldExprPic,
    guarded_ic_ptr: *const JitAppendIc,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let module = rt.module();
    let regs = unsafe { frame_regs(frame) };
    if let Some(&receiver) = regs.get(obj as usize) {
        if receiver.tag == z42_abi::types::value_tag::OBJECT
            || receiver.tag == z42_abi::types::value_tag::I64
        {
            if let Some(id) = unsafe { try_inline_vcall_ic(&svc.layout, receiver, ic_ptr) } {
                let entry = rt
                    .peek_fn_by_id(id as usize)
                    .or_else(|| rt.resolve_fn_by_id_tiered(ctx, id as usize));
                if let Some(entry) = entry {
                    if let Some(leaf) = entry.scalar_leaf {
                        if leaf.uses_i64_receiver() {
                            if receiver.tag == z42_abi::types::value_tag::I64
                                && (dst as usize) < regs.len()
                            {
                                let prim_tid = svc.layout.vcall_prim_i64_id;
                                match leaf.op {
                                    crate::engine::scalar::IntLeafOp::Identity if argc == 0 => {
                                        if prim_tid != 0
                                            && prim_tid != svc.layout.unresolved_token
                                        {
                                            unsafe {
                                                install_vcall_leaf_pic(leaf_pic_ptr, prim_tid, leaf)
                                            };
                                        }
                                        unsafe {
                                            frame_regs_mut(frame)[dst as usize] = receiver;
                                        }
                                        return 0;
                                    }
                                    crate::engine::scalar::IntLeafOp::Eq
                                        if argc == 1 && !args_ptr.is_null() =>
                                    {
                                        let arg_reg = unsafe { *args_ptr };
                                        if let Some(&arg) = regs.get(arg_reg as usize) {
                                            if arg.tag == z42_abi::types::value_tag::I64 {
                                                if prim_tid != 0
                                                    && prim_tid != svc.layout.unresolved_token
                                                {
                                                    unsafe {
                                                        install_vcall_leaf_pic(
                                                            leaf_pic_ptr,
                                                            prim_tid,
                                                            leaf,
                                                        )
                                                    };
                                                }
                                                unsafe {
                                                    frame_regs_mut(frame)[dst as usize] =
                                                        AbiValue::from_bool(
                                                            receiver.payload == arg.payload,
                                                        );
                                                }
                                                return 0;
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        } else if receiver.tag == z42_abi::types::value_tag::OBJECT {
                            if leaf.is_nullary() && argc == 0 && (dst as usize) < regs.len() {
                                if let Some(tid) =
                                    unsafe { object_type_id(&svc.layout, receiver) }
                                {
                                    unsafe { install_vcall_leaf_pic(leaf_pic_ptr, tid, leaf) };
                                }
                                unsafe {
                                    frame_regs_mut(frame)[dst as usize] =
                                        AbiValue::from_i64(leaf.literal);
                                }
                                return 0;
                            } else if !leaf.is_nullary() && argc == 1 && !args_ptr.is_null() {
                                let arg_reg = unsafe { *args_ptr };
                                if let Some(&arg) = regs.get(arg_reg as usize) {
                                    if arg.tag == z42_abi::types::value_tag::I64
                                        && (dst as usize) < regs.len()
                                    {
                                        if let Some(tid) =
                                            unsafe { object_type_id(&svc.layout, receiver) }
                                        {
                                            unsafe {
                                                install_vcall_leaf_pic(leaf_pic_ptr, tid, leaf)
                                            };
                                        }
                                        unsafe {
                                            frame_regs_mut(frame)[dst as usize] =
                                                AbiValue::from_i64(leaf.eval(arg.payload as i64));
                                        }
                                        return 0;
                                    }
                                }
                            }
                        }
                    } else if receiver.tag == z42_abi::types::value_tag::OBJECT
                        && !entry.core_vcall
                        && entry.param_count == argc + 1
                    {
                        let _pc = unsafe { TopPcGuard::new(svc, ctx, caller_offset) };
                        let ensure_barrier = || -> bool {
                            let barrier_ready = !entry.call_init_ready_ptr.is_null()
                                && !entry.barrier_epoch_ptr.is_null()
                                && unsafe {
                                    (*entry.call_init_ready_ptr).load(Ordering::Acquire)
                                        == (*entry.barrier_epoch_ptr).load(Ordering::Relaxed)
                                };
                            if barrier_ready {
                                return true;
                            }
                            let st = unsafe {
                                (svc.dispatch.run_call_barriers)(ctx, module, entry.func, 0)
                            };
                            st == ComponentStatus::OK
                        };

                        if argc == 0 {
                            if let Some(fg) = entry.guarded_field_get.as_deref() {
                                if !ensure_barrier() {
                                    return 1;
                                }
                                if let Some(val) =
                                    unsafe { fg.try_get_value(&svc.layout, receiver) }
                                {
                                    if !guarded_ic_ptr.is_null()
                                        && unsafe { (*guarded_ic_ptr).kind } == CALL_IC_GUARDED_FIELD
                                        && !entry.call_init_ready_ptr.is_null()
                                        && !entry.barrier_epoch_ptr.is_null()
                                    {
                                        let (word, meta) = fg.fast_mono_and_meta();
                                        if word != crate::engine::append::MONO_EMPTY {
                                            let ic = unsafe { &*guarded_ic_ptr };
                                            ic.ready_ptr.store(
                                                entry
                                                    .call_init_ready_ptr
                                                    .cast::<c_void>()
                                                    .cast_mut(),
                                                Ordering::Relaxed,
                                            );
                                            ic.epoch_ptr.store(
                                                entry
                                                    .barrier_epoch_ptr
                                                    .cast::<c_void>()
                                                    .cast_mut(),
                                                Ordering::Relaxed,
                                            );
                                            ic.tag_guard.store(meta, Ordering::Relaxed);
                                            ic.mono.store(word, Ordering::Release);
                                        }
                                    }
                                    if (dst as usize) < regs.len() {
                                        unsafe { frame_regs_mut(frame)[dst as usize] = val };
                                    }
                                    return 0;
                                }
                            }
                        } else if argc == 1 && !args_ptr.is_null() {
                            if let Some(ig) = entry.guarded_index_get.as_deref() {
                                if let Some(&arg0) = regs.get(unsafe { *args_ptr } as usize) {
                                    if !ensure_barrier() {
                                        return 1;
                                    }
                                    if let Some(val) =
                                        unsafe { ig.try_get_values(&svc.layout, receiver, arg0) }
                                    {
                                        if !guarded_ic_ptr.is_null()
                                            && unsafe { (*guarded_ic_ptr).kind }
                                                == CALL_IC_INDEX_GET
                                            && !entry.call_init_ready_ptr.is_null()
                                            && !entry.barrier_epoch_ptr.is_null()
                                        {
                                            let (word, tag_word) = ig.fast_mono_and_tag();
                                            if word != crate::engine::append::MONO_EMPTY {
                                                let ic = unsafe { &*guarded_ic_ptr };
                                                ic.ready_ptr.store(
                                                    entry
                                                        .call_init_ready_ptr
                                                        .cast::<c_void>()
                                                        .cast_mut(),
                                                    Ordering::Relaxed,
                                                );
                                                ic.epoch_ptr.store(
                                                    entry
                                                        .barrier_epoch_ptr
                                                        .cast::<c_void>()
                                                        .cast_mut(),
                                                    Ordering::Relaxed,
                                                );
                                                ic.tag_guard.store(tag_word, Ordering::Relaxed);
                                                ic.mono.store(word, Ordering::Release);
                                            }
                                        }
                                        if (dst as usize) < regs.len() {
                                            unsafe { frame_regs_mut(frame)[dst as usize] = val };
                                        }
                                        return 0;
                                    }
                                }
                            }
                        }

                        if !direct_ic_ptr.is_null()
                            && entry.forward.is_none()
                            && (guarded_ic_ptr.is_null()
                                || (entry.guarded_field_get.is_none()
                                    && entry.guarded_index_get.is_none()
                                    && entry.guarded_key_get.is_none()))
                            && !unsafe {
                                crate::engine::native::ref_args::reg_indices_have_ref(regs, args_ptr, argc)
                            }
                        {
                            if let Some(tid) = unsafe { object_type_id(&svc.layout, receiver) } {
                                if tid != svc.layout.unresolved_token {
                                    if !ensure_barrier() {
                                        return 1;
                                    }
                                    unsafe {
                                        publish_vcall_direct_ic(svc, ctx, entry, direct_ic_ptr, tid);
                                    }
                                }
                            }
                        }
                        if argc == 1
                            && !guarded_ic_ptr.is_null()
                            && unsafe { (*guarded_ic_ptr).kind } == CALL_IC_GUARDED_KEY
                            && !entry.call_init_ready_ptr.is_null()
                            && !entry.barrier_epoch_ptr.is_null()
                        {
                            if let Some(gk) = entry.guarded_key_get.as_deref() {
                                let ic = unsafe { &*guarded_ic_ptr };
                                if ic.mono.load(Ordering::Relaxed)
                                    == crate::engine::append::MONO_EMPTY
                                    && ensure_barrier()
                                {
                                    if let Some((word, tag_word, items_meta)) =
                                        unsafe { gk.resolve_mono(&svc.layout, receiver) }
                                    {
                                        ic.ready_ptr.store(
                                            entry
                                                .call_init_ready_ptr
                                                .cast::<c_void>()
                                                .cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        ic.epoch_ptr.store(
                                            entry.barrier_epoch_ptr.cast::<c_void>().cast_mut(),
                                            Ordering::Relaxed,
                                        );
                                        ic.tag_guard.store(tag_word, Ordering::Relaxed);
                                        ic.extra.store(items_meta, Ordering::Relaxed);
                                        ic.mono.store(word, Ordering::Release);
                                    }
                                }
                            }
                        }
                        let arg0_val = if argc == 1 && !args_ptr.is_null() {
                            regs.get(unsafe { *args_ptr } as usize).copied()
                        } else {
                            None
                        };
                        let args = AbiCallArgs::receiver(
                            receiver,
                            regs.as_ptr(),
                            regs.len(),
                            args_ptr,
                            argc,
                        );
                        let outcome =
                            unsafe { call_with_args(rt, ctx, entry, &args, AbiOpaqueSpan::EMPTY) };
                        let rc = outcome.store_into(unsafe { frame_regs_mut(frame) }, dst);
                        if rc == 0 && !field_expr_pic_ptr.is_null() {
                            if let Some(tid) = unsafe { object_type_id(&svc.layout, receiver) } {
                                if tid != svc.layout.unresolved_token {
                                    unsafe {
                                        try_publish_vcall_field_expr(
                                            &svc.layout,
                                            entry,
                                            tid,
                                            arg0_val,
                                            field_expr_pic_ptr,
                                        );
                                    }
                                }
                            }
                        }
                        return rc;
                    }
                }
            }
        }
    }
    let req = crate::engine::services::AbiVCallReq {
        dst,
        obj,
        caller_offset,
        _pad: 0,
        method: z42_abi::types::AbiStr {
            ptr: method_ptr,
            len: method_len,
        },
        args_ptr,
        argc,
        ic_ptr,
        mta: z42_abi::types::AbiOpaqueSpan::EMPTY,
    };
    unsafe { (svc.dispatch.vcall_frame)(frame, ctx, &req) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_vcall<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
) -> u8 {
    unsafe {
        vcall_impl::<R>(
            frame,
            ctx,
            dst,
            obj,
            method_ptr,
            method_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_vcall_leaf<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
) -> u8 {
    unsafe {
        vcall_impl::<R>(
            frame,
            ctx,
            dst,
            obj,
            method_ptr,
            method_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            leaf_pic_ptr,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_vcall_direct<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
    direct_ic_ptr: *const JitVCallDirectIc,
    field_expr_pic_ptr: *const JitVCallFieldExprPic,
    guarded_ic_ptr: *const JitAppendIc,
) -> u8 {
    unsafe {
        vcall_impl::<R>(
            frame,
            ctx,
            dst,
            obj,
            method_ptr,
            method_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            leaf_pic_ptr,
            direct_ic_ptr,
            field_expr_pic_ptr,
            guarded_ic_ptr,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_obj_new_direct<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    cls_ptr: *const u8,
    cls_len: usize,
    ctor_ptr: *const u8,
    ctor_len: usize,
    args_ptr: *const u32,
    argc: usize,
    type_args: *const c_void,
    site_ptr: *const c_void,
    ctor_known: u8,
    direct_ic_ptr: *const JitDirectCallIc,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let rc = unsafe {
        (svc.object.obj_new_frame)(
            frame, ctx, dst, cls_ptr, cls_len, ctor_ptr, ctor_len, args_ptr, argc, type_args,
            site_ptr, ctor_known,
        )
    };
    if rc != 0 || direct_ic_ptr.is_null() {
        return rc;
    }
    let ic = unsafe { &*direct_ic_ptr };
    let mut req_len = ic.frame_len.load(Ordering::Relaxed) as usize;
    let has_ref = unsafe {
        crate::engine::native::ref_args::reg_indices_have_ref(frame_regs(frame), args_ptr, argc)
    };
    if !has_ref && ic.code_ptr.load(Ordering::Relaxed).is_null() {
        let mut ctor_id = u32::MAX;
        let mut ready_ptr: *const c_void = core::ptr::null();
        let mut epoch_ptr: *const c_void = core::ptr::null();
        let ok = unsafe {
            (svc.object.obj_new_direct_probe)(
                ctx,
                site_ptr,
                &mut ctor_id,
                &mut ready_ptr,
                &mut epoch_ptr,
            )
        };
        if ok == 0 && !ready_ptr.is_null() && !epoch_ptr.is_null() {
            if let Some(entry) = rt.peek_fn_by_id(ctor_id as usize) {
                if !entry.code_ptr().is_null() && argc + 1 == entry.param_count {
                    // +1 trailing slot keeps the newly allocated instance rooted even if the
                    // constructor body overwrites register 0 or stops using `this` before GC.
                    let needed = (entry.max_reg + 1).max(entry.param_count).max(1) + 1;
                    if let Ok(frame_len) = u32::try_from(needed) {
                        ic.func.store(entry.func.cast_mut(), Ordering::Relaxed);
                        ic.ready_ptr.store(ready_ptr.cast_mut(), Ordering::Relaxed);
                        ic.epoch_ptr.store(epoch_ptr.cast_mut(), Ordering::Relaxed);
                        ic.frame_len.store(frame_len, Ordering::Relaxed);
                        ic.expected_tid.store(0, Ordering::Relaxed);
                        entry.code.bind_ic_code_ptr(&ic.code_ptr);
                        req_len = needed;
                    }
                }
            }
        }
    }
    if req_len > 0 {
        if let Some(slab) = unsafe { svc.reg_slab(ctx) } {
            let hdr = unsafe { &*slab.slab_ptr };
            if hdr.cap == 0 {
                let _ = unsafe { (slab.push_chunk)(ctx, req_len) };
            }
        }
    }
    0
}
