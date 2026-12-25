//! Core implementation of [`z42_rs::engine::services::ObjectService`].

use core::ffi::c_void;
use std::sync::atomic::AtomicU32;
use std::sync::Arc;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_rs::engine::layout::NativeFrame;
use z42_rs::engine::services::{ObjectService, TypeOpKind};
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ModuleHandle, ThreadHandle};

use crate::exec::args::CallArgs;
use crate::exec::ops::{cast, const_string, convert, obj_new as obj_new_ops, object as objops, stringify};
use crate::exec::outcome::ExecOutcome;
use crate::exec::type_param_env::{
    class_default_value, method_default_value, method_type_value, TypeParamEnv,
};
use crate::metadata::dispatch::{instance_type_args, site_for, FieldIc, ObjNewSite};
use crate::metadata::{Function, Module};
use crate::object::tokens::{FnId, TypeKeyCell, UNRESOLVED};
use crate::object::value::format::{with_value_str, with_value_str_u64};
use crate::object::{TypeArgs, TypeArgsInfo, Value};
use crate::vm::VmContext;

use super::{
    abi_str, abi_to_val, active_module, baked_str, has_optimizing_tier, invoke_from_jit_or_baseline,
    lazy_frame_id, module_ref, native_regs, native_regs_mut, opaque_mta, raise_op_error,
    record_internal_error, status_to_frame_rc, try_invoke_optimizing, val_to_abi, vm_ref,
};

#[cold]
fn stringify_error(ctx: &VmContext, module: Option<&crate::metadata::Module>, err: anyhow::Error) -> ComponentStatus {
    match stringify::thrown(err) {
        Ok(value) => {
            ctx.exec().set_exception(value);
            ComponentStatus::THROWN
        }
        Err(internal) => raise_op_error(ctx, module, internal.into()),
    }
}

unsafe extern "C" fn const_str(
    thread: ThreadHandle,
    module: ModuleHandle,
    str_idx: u32,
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
    match const_string::load(ctx, module, str_idx) {
        Some(s) => {
            *out_val = val_to_abi(Value::Str(s));
            ComponentStatus::OK
        }
        None => raise_op_error(ctx, Some(module), const_string::invalid_index(str_idx)),
    }
}

unsafe extern "C" fn str_concat(
    thread: ThreadHandle,
    a: AbiValue,
    b: AbiValue,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let av = abi_to_val(a);
    let bv = abi_to_val(b);
    match stringify::concat_strings(ctx.heap(), &av, &bv) {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, ctx.module().map(|m| &**m), err.into()),
    }
}

unsafe extern "C" fn str_add(
    thread: ThreadHandle,
    module: ModuleHandle,
    a: AbiValue,
    b: AbiValue,
    u64_flags: u8,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let module_opt = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));
    let av = abi_to_val(a);
    let bv = abi_to_val(b);
    let res = match (&av, &bv) {
        (Value::Str(sa), Value::Str(sb)) => Ok(Value::Str(ctx.heap().alloc_str_concat2(sa, sb))),
        (Value::Str(sa), other) => {
            let unsigned = (u64_flags & 2) != 0 && matches!(other, Value::I64(_));
            let m = stringify::needs_module(other).then_some(module_opt).flatten();
            stringify::concat_scalar(ctx, m, *sa, other, unsigned, false).map(Value::Str)
        }
        (other, Value::Str(sb)) => {
            let unsigned = (u64_flags & 1) != 0 && matches!(other, Value::I64(_));
            let m = stringify::needs_module(other).then_some(module_opt).flatten();
            stringify::concat_scalar(ctx, m, *sb, other, unsigned, true).map(Value::Str)
        }
        _ => Err(anyhow::anyhow!("str_add: expected at least one Str operand")),
    };
    match res {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => stringify_error(ctx, module_opt, err),
    }
}

unsafe extern "C" fn to_str(
    thread: ThreadHandle,
    module: ModuleHandle,
    val: AbiValue,
    u64_src: u8,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let v = abi_to_val(val);
    let heap = ctx.heap();
    if u64_src != 0 && matches!(v, Value::I64(_)) {
        *out_val = val_to_abi(Value::Str(with_value_str_u64(&v, |t| heap.alloc_str(t))));
        return ComponentStatus::OK;
    }
    let module_opt = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));
    if stringify::needs_module(&v) {
        if let Some(m) = module_opt {
            match stringify::obj_to_gc_str(ctx, m, &v) {
                Ok(s) => {
                    *out_val = val_to_abi(Value::Str(s));
                    return ComponentStatus::OK;
                }
                Err(err) => return stringify_error(ctx, Some(m), err),
            }
        }
    }
    *out_val = val_to_abi(Value::Str(with_value_str(&v, |t| heap.alloc_str(t))));
    ComponentStatus::OK
}

unsafe extern "C" fn alloc_str(
    thread: ThreadHandle,
    text: AbiStr,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(s) = (unsafe { abi_str(text) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    *out_val = val_to_abi(Value::Str(ctx.heap().alloc_str(s)));
    ComponentStatus::OK
}

unsafe extern "C" fn str_eq(a: AbiValue, b: AbiValue) -> u8 {
    let av = abi_to_val(a);
    let bv = abi_to_val(b);
    match (&av, &bv) {
        (Value::Str(sa), Value::Str(sb)) => u8::from(sa == sb),
        _ => u8::from(convert::numeric_eq(&av, &bv)),
    }
}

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
    let site_opt = unsafe { site_ptr.cast::<ObjNewSite>().as_ref() };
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

    let site_args = if type_args.is_null() {
        TypeArgs::default()
    } else {
        unsafe { TypeArgs::from_raw(type_args.cast::<TypeArgsInfo>()) }
    };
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
unsafe extern "C" fn obj_new_frame(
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
unsafe extern "C" fn obj_new_ctorless_fast(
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
    let Some(site) = (unsafe { site_ptr.cast::<ObjNewSite>().as_ref() }) else {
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
unsafe extern "C" fn obj_new_plain_alloc_fast(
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
    let Some(site) = (unsafe { site_ptr.cast::<ObjNewSite>().as_ref() }) else {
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
unsafe extern "C" fn obj_new_direct_probe(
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
    let Some(site) = (unsafe { site_ptr.cast::<ObjNewSite>().as_ref() }) else {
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
    let Some(args) = indices.iter().map(|&i| regs.get(i as usize).copied()).collect::<Option<Vec<_>>>()
        else { return 4 };
    match crate::exec::ops::shared_call::construct(ctx, caller, class, ctor, known, &args) {
        Ok(ExecOutcome::Returned(Some(obj))) => unsafe { obj_new_store(ctx, frame, dst, obj) },
        other => ctor_outcome_rc(ctx, caller, other),
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn obj_new_interp(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    module: ModuleHandle,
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
    out_ctor: *mut FuncHandle,
    out_obj: *mut AbiValue,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let Some(module) = (unsafe { module_ref(module) }).or_else(|| active_module(ctx)) else {
        let _ = record_internal_error(ctx, anyhow::anyhow!("ObjNew: missing active module"));
        return 4;
    };
    let cls = unsafe { baked_str(cls_ptr, cls_len) };
    let ctor_str = unsafe { baked_str(ctor_ptr, ctor_len) };
    if module.private.is_some() {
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
            try_invoke_optimizing(ctx, id, &args, &[])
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

unsafe extern "C" fn field_get(
    thread: ThreadHandle,
    module: ModuleHandle,
    ic_ptr: *const c_void,
    obj: AbiValue,
    field_name: AbiStr,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let name = unsafe { abi_str(field_name) }.unwrap_or("<invalid>");
    let ic = unsafe { ic_ptr.cast::<FieldIc>().as_ref() };
    let recv = abi_to_val(obj);
    match objops::field_get(ctx, &recv, name, ic) {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => {
            let m = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));
            raise_op_error(ctx, m, err)
        }
    }
}

unsafe extern "C" fn field_set(
    thread: ThreadHandle,
    module: ModuleHandle,
    ic_ptr: *const c_void,
    obj: AbiValue,
    field_name: AbiStr,
    val: AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let name = unsafe { abi_str(field_name) }.unwrap_or("<invalid>");
    let ic = unsafe { ic_ptr.cast::<FieldIc>().as_ref() };
    let recv = abi_to_val(obj);
    let value = abi_to_val(val);
    match objops::field_set(ctx, &recv, name, &value, ic) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => {
            let m = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));
            raise_op_error(ctx, m, err)
        }
    }
}

unsafe extern "C" fn static_get(
    thread: ThreadHandle,
    module: ModuleHandle,
    field_id: u32,
    field_name: AbiStr,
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
    let name = unsafe { abi_str(field_name) }.unwrap_or("<invalid>");
    let id = (field_id != UNRESOLVED).then_some(field_id);
    match objops::static_get(ctx, module, name, id) {
        Ok(v) => {
            *out_val = val_to_abi(v);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, Some(module), err),
    }
}

unsafe extern "C" fn static_set(
    thread: ThreadHandle,
    module: ModuleHandle,
    field_id: u32,
    field_name: AbiStr,
    val: AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let name = unsafe { abi_str(field_name) }.unwrap_or("<invalid>");
    let id = (field_id != UNRESOLVED).then_some(field_id);
    let value = abi_to_val(val);
    match objops::static_set(ctx, module, name, id, value) {
        Ok(()) => ComponentStatus::OK,
        Err(err) => raise_op_error(ctx, Some(module), err),
    }
}

unsafe extern "C" fn type_op(
    thread: ThreadHandle,
    module: ModuleHandle,
    op: TypeOpKind,
    site_ptr: *const c_void,
    val: AbiValue,
    aux_val: AbiValue,
    target_name: AbiStr,
    type_args: AbiOpaqueSpan,
    mta: AbiOpaqueSpan,
    recv0: *const AbiValue,
    frame_id_ptr: *mut u32,
    arg_u32: u32,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let mta_slice = unsafe { opaque_mta(mta) };
    let recv_ref = unsafe { recv0.cast::<Value>().as_ref() };
    let module_opt = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));

    match op {
        TypeOpKind::ValueEqFallback => {
            let a = abi_to_val(val);
            let b = abi_to_val(aux_val);
            *out_val = AbiValue::from_bool(convert::numeric_eq(&a, &b));
            ComponentStatus::OK
        }
        TypeOpKind::ConvertFallback => {
            let v = abi_to_val(val);
            match convert::convert_value(v, arg_u32 as u8) {
                Ok(res) => {
                    *out_val = val_to_abi(res);
                    ComponentStatus::OK
                }
                Err(err) => raise_op_error(ctx, module_opt, err),
            }
        }
        TypeOpKind::IsInstance => {
            let Some(m) = module_opt else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            let class_name = unsafe { abi_str(target_name) }.unwrap_or("<invalid>");
            let fallback_key = TypeKeyCell::default();
            let key = unsafe { site_ptr.cast::<TypeKeyCell>().as_ref() }.unwrap_or(&fallback_key);
            let dynamic = cast::bind_target(ctx, class_name, key, mta_slice, || recv_ref);
            let v = abi_to_val(val);
            let ok = TypeParamEnv::new(mta_slice, recv_ref)
                .exact_generic_match(ctx, &v, class_name, dynamic.as_deref())
                .unwrap_or_else(|| cast::is_instance(ctx, m, &v, class_name, key, dynamic.as_deref()));
            *out_val = AbiValue::from_bool(ok);
            ComponentStatus::OK
        }
        TypeOpKind::AsCast => {
            let Some(m) = module_opt else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            let class_name = unsafe { abi_str(target_name) }.unwrap_or("<invalid>");
            let fallback_key = TypeKeyCell::default();
            let key = unsafe { site_ptr.cast::<TypeKeyCell>().as_ref() }.unwrap_or(&fallback_key);
            let dynamic = cast::bind_target(ctx, class_name, key, mta_slice, || recv_ref);
            let v = abi_to_val(val);
            if let Some(matches) = TypeParamEnv::new(mta_slice, recv_ref)
                .exact_generic_match(ctx, &v, class_name, dynamic.as_deref())
            {
                *out_val = val_to_abi(if matches { v } else { Value::Null });
                return ComponentStatus::OK;
            }
            match cast::as_cast(ctx, m, v, class_name, key, dynamic.as_deref(), || unsafe {
                lazy_frame_id(ctx, frame_id_ptr)
            }) {
                Ok(res) => {
                    *out_val = val_to_abi(res);
                    ComponentStatus::OK
                }
                Err(err) => raise_op_error(ctx, Some(m), err.into()),
            }
        }
        TypeOpKind::Typeof => {
            let name = unsafe { abi_str(target_name) }.unwrap_or("<invalid>");
            let ta_slice = unsafe { opaque_mta(type_args) };
            let env = TypeParamEnv::new(mta_slice, recv_ref);
            *out_val = val_to_abi(env.reflect_type(ctx, name, ta_slice));
            ComponentStatus::OK
        }
        TypeOpKind::DefaultOf => {
            let result = recv_ref.map_or(Value::Null, |recv| {
                class_default_value(ctx, recv, arg_u32 as usize, None)
            });
            *out_val = val_to_abi(result);
            ComponentStatus::OK
        }
        TypeOpKind::MethodTypeArg => {
            *out_val = val_to_abi(method_type_value(ctx, mta_slice, arg_u32 as usize));
            ComponentStatus::OK
        }
        TypeOpKind::LoadMethodWitness => {
            let Some(m) = module_opt else {
                return ComponentStatus::INVALID_ARGUMENT;
            };
            match crate::exec::ops::call::load_method_witness(ctx, m, mta_slice, arg_u32 as usize) {
                Ok(v) => {
                    *out_val = val_to_abi(v);
                    ComponentStatus::OK
                }
                Err(thrown) => {
                    ctx.exec().set_exception(thrown);
                    ComponentStatus::THROWN
                }
            }
        }
        TypeOpKind::MethodDefault => {
            *out_val = val_to_abi(method_default_value(ctx, mta_slice, arg_u32 as usize));
            ComponentStatus::OK
        }
    }
}

unsafe extern "C" fn bind_forwarded_mta(
    thread: ThreadHandle,
    site_mta: AbiOpaqueSpan,
    caller_mta: AbiOpaqueSpan,
    recv0: *const AbiValue,
    out_handle: *mut *mut c_void,
    out_bound: *mut AbiOpaqueSpan,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_handle) = (unsafe { out_handle.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_bound) = (unsafe { out_bound.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let mta = unsafe { opaque_mta(site_mta) };
    if !mta
        .iter()
        .any(|s| crate::zpkg::index::type_param_markers::has_markers(s))
    {
        *out_handle = core::ptr::null_mut();
        *out_bound = site_mta;
        return ComponentStatus::OK;
    }
    let caller_slice = unsafe { opaque_mta(caller_mta) };
    let recv_ref = unsafe { recv0.cast::<Value>().as_ref() };
    let env = TypeParamEnv::new(caller_slice, recv_ref);
    let bound: Vec<std::sync::Arc<str>> = mta
        .iter()
        .map(|s| std::sync::Arc::from(env.substitute(ctx, s)))
        .collect();
    let boxed = Box::new(bound);
    *out_bound = AbiOpaqueSpan {
        ptr: boxed.as_ptr().cast::<c_void>(),
        len: boxed.len(),
    };
    *out_handle = Box::into_raw(boxed).cast::<c_void>();
    ComponentStatus::OK
}

unsafe extern "C" fn drop_bound_mta(handle: *mut c_void) {
    if !handle.is_null() {
        // SAFETY: produced by `bind_forwarded_mta` via `Box::into_raw(Box<Vec<Arc<str>>>)`.
        unsafe { drop(Box::from_raw(handle.cast::<Vec<std::sync::Arc<str>>>())) };
    }
}

unsafe extern "C" fn load_fn(
    thread: ThreadHandle,
    module: ModuleHandle,
    baked_id: u32,
    token_ptr: *const c_void,
    fn_name: AbiStr,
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
    let fn_id = if baked_id != UNRESOLVED {
        FnId(baked_id)
    } else {
        let name = unsafe { abi_str(fn_name) }.unwrap_or("<invalid>");
        let tok = unsafe { token_ptr.cast::<AtomicU32>().as_ref() };
        match crate::exec::ops::call::fn_ref_id(ctx, module, name, tok) {
            Ok(id) => id,
            Err(exc) => {
                ctx.exec().set_exception(exc);
                return ComponentStatus::THROWN;
            }
        }
    };
    *out_val = val_to_abi(Value::FuncRef(fn_id));
    ComponentStatus::OK
}

unsafe extern "C" fn mk_closure(
    thread: ThreadHandle,
    module: ModuleHandle,
    baked_id: u32,
    token_ptr: *const c_void,
    fn_name: AbiStr,
    regs_ptr: *const AbiValue,
    regs_len: usize,
    cap_indices_ptr: *const u32,
    cap_indices_len: usize,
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
    let name = unsafe { abi_str(fn_name) }.unwrap_or("<invalid>");
    let fn_id = if baked_id != UNRESOLVED {
        FnId(baked_id)
    } else {
        let tok = unsafe { token_ptr.cast::<AtomicU32>().as_ref() };
        match crate::exec::ops::call::fn_ref_id(ctx, module, name, tok) {
            Ok(id) => id,
            Err(exc) => {
                ctx.exec().set_exception(exc);
                return ComponentStatus::THROWN;
            }
        }
    };
    let regs: &[Value] = if regs_ptr.is_null() || regs_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(regs_ptr.cast::<Value>(), regs_len) }
    };
    let caps: &[u32] = if cap_indices_ptr.is_null() || cap_indices_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(cap_indices_ptr, cap_indices_len) }
    };
    match crate::exec::ops::call::make_closure_from_regs(ctx, module, name, fn_id, regs, caps) {
        Ok(val) => {
            *out_val = val_to_abi(val);
            ComponentStatus::OK
        }
        Err(err) => raise_op_error(ctx, Some(module), err),
    }
}

pub(super) static SERVICE: ObjectService = ObjectService {
    header: ApiHeader::of::<ObjectService>(ObjectService::VERSION),
    const_str,
    str_concat,
    str_add,
    to_str,
    alloc_str,
    str_eq,
    obj_new_frame,
    obj_new_ctorless_fast,
    obj_new_plain_alloc_fast,
    obj_new_direct_probe,
    obj_new_interp,
    field_get,
    field_set,
    static_get,
    static_set,
    type_op,
    bind_forwarded_mta,
    drop_bound_mta,
    load_fn,
    mk_closure,
};
