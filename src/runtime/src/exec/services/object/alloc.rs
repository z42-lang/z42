//! Object instantiation (`obj_new_*`) fast-path and interpreter service entry points.

use core::ffi::c_void;
use std::sync::Arc;

use z42_abi::types::{AbiValue, FuncHandle, ModuleHandle, ThreadHandle};
use z42_rs::engine::layout::NativeFrame;

use crate::exec::args::CallArgs;
use crate::exec::ops::obj_new as obj_new_ops;
use crate::exec::outcome::ExecOutcome;
use crate::exec::type_param_env::TypeParamEnv;
use crate::metadata::dispatch::{instance_type_args, site_for, ObjNewSite};
use crate::metadata::{Function, Module};
use crate::object::tokens::UNRESOLVED;
use crate::object::Value;
use crate::vm::VmContext;

use super::super::{
    active_module, baked_str, has_optimizing_tier, invoke_from_jit_or_baseline, lazy_frame_id,
    module_ref, native_regs, native_regs_mut, opaque_mta, raise_op_error, record_internal_error,
    status_to_frame_rc, try_invoke_optimizing, val_to_abi, vm_ref,
};

/// Front half shared by the `ObjNew` services: resolve the class and constructor, then
/// allocate the zeroed instance. Constructor binding may load another package, so it
/// completes before the allocation that leaves the object unrooted. `Err` is the frame rc.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
unsafe fn obj_new_alloc<'a>(
    frame: *mut NativeFrame,
    ctx: &'a VmContext,
    module: &'a Module,
    cls: &str,
    ctor_str: &str,
    argc: usize,
    type_args: *const c_void,
    site_ptr: *const c_void,
    ctor_known: u8,
    lazy_holder: &'a mut Option<Arc<Function>>,
) -> Result<(Value, Option<(&'a Function, Option<usize>)>), u8> {
    let site_opt = unsafe { super::super::aot_sites::resolve_obj_new_site(ctx, module, site_ptr) };
    let site = site_for(ctx.funcs(), module, site_opt);

    let resolved_class = match obj_new_ops::resolve_class_ref(ctx, module, cls, site) {
        Ok(td) => td,
        Err(exc) => {
            ctx.exec().set_exception(exc);
            return Err(1);
        }
    };
    let type_desc = resolved_class.as_type_desc();
    let ctor_is_known = (ctor_known & 1) != 0;
    let stack_alloc = (ctor_known & 2) != 0;
    let ctor = match obj_new_ops::prepare_ctor(
        ctx,
        module,
        type_desc,
        cls,
        ctor_str,
        argc + 1,
        ctor_is_known,
        site,
        lazy_holder,
    ) {
        Ok(c) => c,
        Err(exc) => {
            ctx.exec().set_exception(exc);
            return Err(1);
        }
    };

    let site_args = unsafe { super::super::aot_sites::resolve_obj_new_type_args(ctx, type_args) };
    let mta_slice = unsafe { opaque_mta((*frame).method_type_args) };
    let recv_ref = unsafe { native_regs(frame) }.first();
    let env = TypeParamEnv::new(mta_slice, recv_ref);
    let identity = env.instance_identity(ctx, site_args, type_desc);
    let site_args = env.instantiate(ctx, site_args);
    let inst_args = instance_type_args(site_args, type_desc);
    // Scoped arguments need a GC-visible owner even when the site allows stack allocation.
    let obj_val = if let Some(identity) = identity {
        let object = crate::object::OwnedObject::new_instance(resolved_class.into_arc(), inst_args);
        let value = ctx.heap().alloc_private_instance(object, identity);
        if matches!(value, Value::Null) {
            ctx.exec().set_exception(crate::exec::exception::make_oom_exception(
                ctx, module, format!("cannot allocate `{cls}`: heap limit exceeded"),
            ));
            return Err(1);
        }
        value
    } else if stack_alloc && crate::exec::stack_alloc::stack_alloc_enabled(ctx) {
        let fid = unsafe { lazy_frame_id(ctx, &mut (*frame).frame_id) };
        ctx.exec().alloc_stack_instance(fid, resolved_class.into_arc(), inst_args)
    } else {
        match obj_new_ops::alloc_heap_instance_resolved(ctx, module, cls, resolved_class, inst_args) {
            Ok(v) => v,
            Err(exc) => {
                ctx.exec().set_exception(exc);
                return Err(1);
            }
        }
    };
    Ok((obj_val, ctor))
}

/// The receiver call for the constructor of a fresh `obj_val` over the frame's arg registers.
#[inline(always)]
unsafe fn ctor_args<'a>(
    frame: *mut NativeFrame,
    obj_val: Value,
    args_ptr: *const u32,
    argc: usize,
) -> CallArgs<'a> {
    let indices: &[u32] = if args_ptr.is_null() || argc == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(args_ptr, argc) }
    };
    CallArgs::Receiver { receiver: obj_val, regs: unsafe { native_regs(frame) }, indices }
}

/// Map a finished constructor call to the frame rc (`0` = constructed).
fn ctor_outcome_rc(ctx: &VmContext, module: &Module, res: anyhow::Result<ExecOutcome>) -> u8 {
    match res {
        Ok(ExecOutcome::Returned(_)) => 0,
        Ok(ExecOutcome::Thrown(exc)) => {
            ctx.exec().set_exception(exc);
            1
        }
        Ok(ExecOutcome::Suspended) => status_to_frame_rc(raise_op_error(
            ctx,
            Some(module),
            crate::exec::outcome::reject_suspension(ctx, "constructor").into(),
        )),
        Err(err) => status_to_frame_rc(record_internal_error(ctx, err)),
    }
}

#[inline(always)]
unsafe fn obj_new_store(ctx: &VmContext, frame: *mut NativeFrame, dst: u32, obj_val: Value) -> u8 {
    let Some(slot) = (unsafe { native_regs_mut(frame) }).get_mut(dst as usize) else {
        let st = record_internal_error(ctx, anyhow::anyhow!("ObjNew: dst reg {dst} out of bounds"));
        return status_to_frame_rc(st);
    };
    *slot = obj_val;
    0
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn obj_new_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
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
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let Some(module) = active_module(ctx) else {
        let _ = record_internal_error(ctx, anyhow::anyhow!("ObjNew: missing active module"));
        return 4;
    };
    let cls = unsafe { baked_str(cls_ptr, cls_len) };
    let ctor_str = unsafe { baked_str(ctor_ptr, ctor_len) };
    // A shared class and its constructor belong to the imported assembly.
    // Never cache their rows in the caller's native allocation site.
    if module.private.as_ref().is_some_and(|p| p.imports.type_target(cls).is_some()) {
        if args_ptr.is_null() && argc != 0 { return 4; }
        let indices = if argc == 0 { &[][..] } else { unsafe { core::slice::from_raw_parts(args_ptr, argc) } };
        return unsafe { shared_obj_new(ctx, module, frame, dst, cls, ctor_str, ctor_known & 1 != 0, indices) };
    }
    let host_module = (module.private.is_some()
        && crate::metadata::private_dispatch::is_host_stdlib_symbol(module, cls))
        .then(|| ctx.module())
        .flatten();
    let site_ptr = if host_module.is_some() { core::ptr::null() } else { site_ptr };
    let module: &Module = host_module.as_ref().map_or(module, |m| m.as_ref());
    let mut lazy_holder = None;
    let (obj_val, ctor) = match unsafe {
        obj_new_alloc(
            frame, ctx, module, cls, ctor_str, argc, type_args, site_ptr, ctor_known,
            &mut lazy_holder,
        )
    } {
        Ok(r) => r,
        Err(rc) => return rc,
    };
    if let Some((func, id)) = ctor {
        let _root = ctx.exec().scoped_root(obj_val);
        let args = unsafe { ctor_args(frame, obj_val, args_ptr, argc) };
        let rc = ctor_outcome_rc(ctx, module, invoke_from_jit_or_baseline(ctx, module, func, id, args, &[]));
        if rc != 0 {
            return rc;
        }
    }
    unsafe { obj_new_store(ctx, frame, dst, obj_val) }
}

/// Fast 3-arg allocation entry for 0-arg, non-generic, ctorless heap `ObjNew` sites.
///
/// Returns `0` after writing the fresh `AbiValue::OBJECT` to `*out_val`, or `1` when the
/// site is uncached, has a constructor, has pending init barriers/ambiguity, or needs
/// TLAB refill / GC / OOM handling (caller falls back to `obj_new_frame`).
pub(super) unsafe extern "C" fn obj_new_ctorless_fast(
    thread: ThreadHandle,
    site_ptr: *const c_void,
    out_val: *mut AbiValue,
) -> u8 {
    use std::sync::atomic::Ordering;
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 1;
    };
    let Some(module) = active_module(ctx) else {
        return 1;
    };
    if !ctx.funcs().is_entry(module) {
        return 1;
    }
    let Some(site) = (unsafe { super::super::aot_sites::resolve_obj_new_site(ctx, module, site_ptr) }) else {
        return 1;
    };
    let Some(td) = site.class.get() else {
        return 1;
    };
    if ctx.funcs().has_symbol_ambiguity() {
        return 1;
    }
    let epoch = ctx.core().runtime().cctors.barrier_epoch();
    if epoch == 0 || site.init_ready.load(Ordering::Acquire) != epoch {
        return 1;
    }
    if !crate::metadata::dispatch::ctorless_hit(
        Some(&site.ctorless),
        crate::metadata::dispatch::fn_registration_mark(),
    ) {
        return 1;
    }
    let Some((payload, footprint, size_class)) =
        ObjNewSite::unpack_plain_alloc_meta(site.plain_alloc_meta.load(Ordering::Acquire))
    else {
        return 1;
    };
    // SAFETY: `site.class` only caches descriptors registered in this VM's loader /
    // `TypeTable`, which strictly outlives `ctx.heap()` (`VmCore` drops `heap` first).
    let Some(obj_ref) =
        (unsafe { ctx.heap().alloc_plain_object_tlab_fast(td, payload, footprint, size_class) })
    else {
        return 1;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return 1;
    };
    *out_val = val_to_abi(Value::Object(obj_ref));
    0
}

/// Fast 3-arg plain-object allocation for warmed JIT `ObjNew` sites with an inline
/// direct-ctor IC. Caller already verified `site.init_ready == barrier_epoch`.
pub(super) unsafe extern "C" fn obj_new_plain_alloc_fast(
    thread: ThreadHandle,
    site_ptr: *const c_void,
    out_val: *mut AbiValue,
) -> u8 {
    use std::sync::atomic::Ordering;
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 1;
    };
    let Some(module) = active_module(ctx) else {
        return 1;
    };
    if !ctx.funcs().is_entry(module) {
        return 1;
    }
    let Some(site) = (unsafe { super::super::aot_sites::resolve_obj_new_site(ctx, module, site_ptr) }) else {
        return 1;
    };
    let Some(td) = site.class.get() else {
        return 1;
    };
    if ctx.funcs().has_symbol_ambiguity() {
        return 1;
    }
    let Some((payload, footprint, size_class)) =
        ObjNewSite::unpack_plain_alloc_meta(site.plain_alloc_meta.load(Ordering::Acquire))
    else {
        return 1;
    };
    // SAFETY: `site.class` only caches descriptors registered in this VM's loader /
    // `TypeTable`, which strictly outlives `ctx.heap()` (`VmCore` drops `heap` first).
    let Some(obj_ref) =
        (unsafe { ctx.heap().alloc_plain_object_tlab_fast(td, payload, footprint, size_class) })
    else {
        return 1;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return 1;
    };
    *out_val = val_to_abi(Value::Object(obj_ref));
    0
}

/// Cold probe for JIT direct-ctor `ObjNew` IC installation: exposes the cached constructor
/// `FnId` and the site's `(init_ready, barrier_epoch)` atomic pointers once warmed.
#[cold]
pub(super) unsafe extern "C" fn obj_new_direct_probe(
    thread: ThreadHandle,
    site_ptr: *const c_void,
    out_ctor_id: *mut u32,
    out_ready_ptr: *mut *const c_void,
    out_epoch_ptr: *mut *const c_void,
) -> u8 {
    use std::sync::atomic::Ordering;
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 1;
    };
    let Some(module) = active_module(ctx) else {
        return 1;
    };
    if !ctx.funcs().is_entry(module) || ctx.funcs().has_symbol_ambiguity() {
        return 1;
    }
    let Some(site) = (unsafe { super::super::aot_sites::resolve_obj_new_site(ctx, module, site_ptr) }) else {
        return 1;
    };
    if site.class.get().is_none() {
        return 1;
    }
    if ObjNewSite::unpack_plain_alloc_meta(site.plain_alloc_meta.load(Ordering::Acquire)).is_none()
    {
        return 1;
    }
    let ctor_id = site.ctor.load(Ordering::Relaxed);
    if ctor_id == UNRESOLVED {
        return 1;
    }
    let epoch = ctx.core().runtime().cctors.barrier_epoch();
    if epoch == 0 || site.init_ready.load(Ordering::Acquire) != epoch {
        return 1;
    }
    let (Some(out_ctor_id), Some(out_ready_ptr), Some(out_epoch_ptr)) = (
        unsafe { out_ctor_id.as_mut() },
        unsafe { out_ready_ptr.as_mut() },
        unsafe { out_epoch_ptr.as_mut() },
    ) else {
        return 1;
    };
    *out_ctor_id = ctor_id;
    *out_ready_ptr = (&site.init_ready as *const std::sync::atomic::AtomicU32).cast::<c_void>();
    *out_epoch_ptr = ctx.core().runtime().cctors.barrier_epoch_ptr().cast::<c_void>();
    0
}

#[cold]
#[allow(clippy::too_many_arguments)]
unsafe fn shared_obj_new(
    ctx: &VmContext, caller: &Module, frame: *mut NativeFrame, dst: u32,
    class: &str, ctor: &str, known: bool, indices: &[u32],
) -> u8 {
    // Copy before reentry. The destination may alias an argument register.
    let regs = unsafe { native_regs(frame) };
    let Ok(result) = crate::exec::services::with_shared_args(regs, indices, Some(Value::Null), |args| {
        crate::exec::ops::shared_call::construct(ctx, caller, class, ctor, known, args)
    }) else { return 4 };
    match result {
        Ok(ExecOutcome::Returned(Some(obj))) => unsafe { obj_new_store(ctx, frame, dst, obj) },
        other => ctor_outcome_rc(ctx, caller, other),
    }
}

pub(super) unsafe extern "C" fn obj_new_interp(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    module: ModuleHandle,
    req: *const z42_rs::engine::services::AbiObjNewReq,
    out_ctor: *mut FuncHandle,
    out_obj: *mut AbiValue,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let Some(req) = (unsafe { req.as_ref() }) else {
        return 4;
    };
    let z42_rs::engine::services::AbiObjNewReq {
        dst,
        ctor_known,
        _pad: _,
        cls_ptr,
        cls_len,
        ctor_ptr,
        ctor_len,
        args_ptr,
        argc,
        type_args,
        site_ptr,
    } = *req;
    let Some(module) = (unsafe { module_ref(module) }).or_else(|| active_module(ctx)) else {
        let _ = record_internal_error(ctx, anyhow::anyhow!("ObjNew: missing active module"));
        return 4;
    };
    let cls = unsafe { baked_str(cls_ptr, cls_len) };
    let ctor_str = unsafe { baked_str(ctor_ptr, ctor_len) };
    if module.private.is_some() {
        if crate::metadata::private_dispatch::is_host_stdlib_symbol(module, cls) {
            if let Some(host) = ctx.module() {
                let mut lazy_holder = None;
                let (obj_val, ctor) = match unsafe {
                    obj_new_alloc(
                        frame, ctx, &host, cls, ctor_str, argc, type_args, core::ptr::null(), ctor_known,
                        &mut lazy_holder,
                    )
                } {
                    Ok(r) => r,
                    Err(rc) => return rc,
                };
                if let Some((func, id)) = ctor {
                    let _root = ctx.exec().scoped_root(obj_val);
                    let args = unsafe { ctor_args(frame, obj_val, args_ptr, argc) };
                    let rc = ctor_outcome_rc(ctx, &host, invoke_from_jit_or_baseline(ctx, &host, func, id, args, &[]));
                    if rc != 0 {
                        return rc;
                    }
                }
                return unsafe { obj_new_store(ctx, frame, dst, obj_val) };
            }
        }
        if args_ptr.is_null() && argc != 0 { return 4; }
        let indices = if argc == 0 { &[][..] } else { unsafe { core::slice::from_raw_parts(args_ptr, argc) } };
        return unsafe { shared_obj_new(ctx, module, frame, dst, cls, ctor_str, ctor_known & 1 != 0, indices) };
    }
    let mut lazy_holder = None;
    let (obj_val, ctor) = match unsafe {
        obj_new_alloc(
            frame, ctx, module, cls, ctor_str, argc, type_args, site_ptr, ctor_known,
            &mut lazy_holder,
        )
    } {
        Ok(r) => r,
        Err(rc) => return rc,
    };
    let Some((func, id)) = ctor else {
        return unsafe { obj_new_store(ctx, frame, dst, obj_val) };
    };
    // Ends the borrow of `lazy_holder`; the pointee stays alive until this function returns.
    let func: *const Function = func;
    // A lazily bound ctor may be owned by `lazy_holder` alone and die on return, so it cannot
    // be handed out; Core's baseline engine runs it instead.
    let lazy = lazy_holder.is_some();
    if lazy || (id.is_some() && has_optimizing_tier(ctx)) {
        let _root = ctx.exec().scoped_root(obj_val);
        let args = unsafe { ctor_args(frame, obj_val, args_ptr, argc) };
        let res = if lazy {
            Some(invoke_from_jit_or_baseline(ctx, module, unsafe { &*func }, id, args, &[]))
        } else {
            try_invoke_optimizing(ctx, module, id, &args, &[])
        };
        if let Some(res) = res {
            let rc = ctor_outcome_rc(ctx, module, res);
            if rc != 0 {
                return rc;
            }
            return unsafe { obj_new_store(ctx, frame, dst, obj_val) };
        }
    }
    let (Some(out_ctor), Some(out_obj)) = (unsafe { out_ctor.as_mut() }, unsafe { out_obj.as_mut() })
    else {
        let _ = record_internal_error(ctx, anyhow::anyhow!("ObjNew: missing ctor handoff slots"));
        return 4;
    };
    *out_ctor = func.cast::<c_void>();
    *out_obj = val_to_abi(obj_val);
    3
}

