//! Virtual dispatch (`vcall_frame`, `vcall_mta_frame`, `vcall_interp`) unified over a shared core.

use core::ffi::c_void;

use z42_rs::engine::layout::NativeFrame;
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ModuleHandle, ThreadHandle};

use crate::exec::args::CallArgs;
use crate::exec::ir_lower::lookup::fn_of;
use crate::exec::ops::shared_interface;
use crate::exec::ops::vcall::{resolve_frame_vcall, VCallTarget};
use crate::exec::outcome::ExecOutcome;
use crate::exec::type_param_env::TypeParamEnv;
use crate::metadata::dispatch::{vcall_ic_hit as core_vcall_ic_hit, FieldIcEntry, VCallIc};
use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;

use crate::exec::services::{
    active_module, baked_str, module_ref, native_regs, native_regs_mut, opaque_mta,
    raise_op_error, raised_into_status, record_internal_error, reg_ref, status_to_frame_rc,
    val_to_abi, vm_ref,
};

#[cfg(test)]
thread_local! {
    static VCALL_SLOW_HITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn vcall_slow_hits() -> u64 {
    VCALL_SLOW_HITS.with(|c| c.get())
}

#[inline]
fn is_host_stdlib_receiver(val: &Value) -> bool {
    match val {
        Value::Object(obj) => {
            let td = obj.type_desc();
            td.assembly_id() == crate::object::identity::AssemblyId::ROOT
                && td.name.starts_with("Std.")
        }
        Value::I64(_) | Value::F64(_) | Value::Char(_) | Value::Bool(_)
        | Value::Str(_) | Value::Array(_) => true,
        _ => false,
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn dispatch_vcall_common(
    frame: *mut NativeFrame,
    ctx: &VmContext,
    module: &Module,
    dst: u32,
    obj: u32,
    method_str: &str,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    mta: &[std::sync::Arc<str>],
    null_err_rc: u8,
    on_local: impl FnOnce(&Function, Option<usize>, Value, &[Value], &[u32], Option<&FieldIcEntry>) -> u8,
) -> u8 {
    struct ResetTopPc<'a>(&'a VmContext);
    impl Drop for ResetTopPc<'_> {
        fn drop(&mut self) {
            self.0.exec().set_top_frame_pc(crate::exec::frames::PC_UNSET);
        }
    }
    ctx.exec().set_top_frame_pc(caller_offset);
    let _reset_pc = ResetTopPc(ctx);

    let regs = unsafe { native_regs(frame) };
    let obj_val = match reg_ref(regs, obj) {
        Ok(v) => *v,
        Err(err) => {
            return status_to_frame_rc(raise_op_error(ctx, Some(module), err.into()));
        }
    };
    let arg_regs: &[u32] = if args_ptr.is_null() || argc == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(args_ptr, argc) }
    };
    let ic = unsafe { ic_ptr.cast::<VCallIc>().as_ref() };

    // Fast path 1: zero-arg non-generic field-reader cache hit.
    let reader_site = (argc == 0 && mta.is_empty())
        .then(|| ic.map(|c| &c.field_reader))
        .flatten();
    if let (Some(site), Value::Object(object)) = (reader_site, obj_val) {
        if let Some(loc) = site.reader_location(object.type_desc().id.0) {
            let borrowed = object.borrow();
            if let Some(access) = borrowed.access_at(loc) {
                unsafe { native_regs_mut(frame)[dst as usize] = borrowed.load_access(access) };
                return 0;
            }
        }
    }

    // Fast path 2: VCallIc monomorphic/polymorphic hit.
    if let Some(id) = core_vcall_ic_hit(ic, &obj_val) {
        if let Some(func) = fn_of(ctx, module, id) {
            // The PIC has already selected the override. Only elide an activation
            // for an exact, non-throwing scalar leaf matching the receiver kind.
            if let (Value::Object(_), [], []) = (obj_val, arg_regs, mta) {
                if let Some(leaf) = crate::exec::forward::integer_leaf(func)
                    .filter(|l| l.is_nullary() && !l.uses_i64_receiver())
                {
                    if (dst as usize) < regs.len() {
                        #[cfg(feature = "debugger-hooks")]
                        if crate::exec::engine::debugger_backend(ctx).is_some() {
                            return on_local(func, Some(id), obj_val, regs, arg_regs, reader_site);
                        }
                        unsafe { native_regs_mut(frame)[dst as usize] = Value::I64(leaf.eval(0)) };
                        return 0;
                    }
                }
            }
            if let (Value::Object(_), [arg], []) = (obj_val, arg_regs, mta) {
                let result = regs.get(*arg as usize).and_then(|value| {
                    let Value::I64(x) = *value else { return None };
                    let leaf = crate::exec::forward::integer_leaf(func)
                        .filter(|l| !l.is_nullary() && !l.uses_i64_receiver())?;
                    ((dst as usize) < regs.len()).then(|| Value::I64(leaf.eval(x)))
                });
                if let Some(value) = result {
                    #[cfg(feature = "debugger-hooks")]
                    if crate::exec::engine::debugger_backend(ctx).is_some() {
                        return on_local(func, Some(id), obj_val, regs, arg_regs, reader_site);
                    }
                    unsafe { native_regs_mut(frame)[dst as usize] = value };
                    return 0;
                }
            }
            if let (Value::I64(recv), [], []) = (obj_val, arg_regs, mta) {
                if let Some(value) = crate::exec::forward::integer_leaf(func)
                    .filter(|l| l.uses_i64_receiver())
                    .and_then(|l| l.eval_i64_receiver(recv, None))
                {
                    if (dst as usize) < regs.len() {
                        #[cfg(feature = "debugger-hooks")]
                        if crate::exec::engine::debugger_backend(ctx).is_some() {
                            return on_local(func, Some(id), obj_val, regs, arg_regs, reader_site);
                        }
                        unsafe { native_regs_mut(frame)[dst as usize] = value };
                        return 0;
                    }
                }
            }
            if let (Value::I64(recv), [arg], []) = (obj_val, arg_regs, mta) {
                let result = regs.get(*arg as usize).and_then(|value| {
                    let Value::I64(other) = *value else { return None };
                    let leaf = crate::exec::forward::integer_leaf(func)
                        .filter(|l| l.uses_i64_receiver())?;
                    ((dst as usize) < regs.len())
                        .then(|| leaf.eval_i64_receiver(recv, Some(other)))
                        .flatten()
                });
                if let Some(value) = result {
                    #[cfg(feature = "debugger-hooks")]
                    if crate::exec::engine::debugger_backend(ctx).is_some() {
                        return on_local(func, Some(id), obj_val, regs, arg_regs, reader_site);
                    }
                    unsafe { native_regs_mut(frame)[dst as usize] = value };
                    return 0;
                }
            }
            return on_local(func, Some(id), obj_val, regs, arg_regs, reader_site);
        }
    }

    // A plugin row belongs to its assembly's interpreter plans. Never
    // publish it as a host function id, even when the host is running JIT.
    let imported = match &obj_val {
        Value::Object(obj) if crate::metadata::private_binding::needs_external_dispatch(
            module, obj.type_desc(), method_str,
        ) => ctx.loader().private_receiver(obj.type_desc()),
        _ => None,
    };
    if imported.is_some() || (module.private.is_none() && matches!(&obj_val, Value::Object(obj) if shared_interface::is_plugin(ctx, obj))
        && method_str.contains('#'))
    {
        let result = (|| {
            anyhow::ensure!(mta.is_empty(), "Unsupported generic plugin call {method_str}");
            reg_ref(regs, dst)?;
            let mut args = Vec::with_capacity(arg_regs.len() + 1);
            args.push(obj_val);
            for &reg in arg_regs {
                args.push(*reg_ref(regs, reg)?);
            }
            match imported {
                Some(target) => crate::exec::ops::shared_call::invoke_virtual(ctx, module, &target, method_str, &args),
                None => shared_interface::invoke(ctx, module, method_str, &args),
            }
        })();
        match result {
            Ok(ExecOutcome::Returned(value)) => {
                unsafe { native_regs_mut(frame)[dst as usize] = value.unwrap_or(Value::Null) };
                return 0;
            }
            Ok(ExecOutcome::Thrown(exc)) => {
                ctx.exec().set_exception(exc);
                return 1;
            }
            Ok(_) => {
                let err = crate::exec::outcome::reject_suspension(ctx, "plugin interface");
                return status_to_frame_rc(raise_op_error(ctx, Some(module), err.into()));
            }
            Err(err) => return status_to_frame_rc(raise_op_error(ctx, Some(module), err.into())),
        }
    }

    if module.private.is_some() && is_host_stdlib_receiver(&obj_val) {
        if let Some(host) = ctx.module() {
            let caller_mta = unsafe { opaque_mta((*frame).method_type_args) };
            let recv_ref = regs.first();
            let resolved = match resolve_frame_vcall(
                ctx, &host, &obj_val, method_str, argc, None, caller_mta, recv_ref,
            ) {
                Ok(r) => r,
                Err(err) if matches!(obj_val, Value::Null) => {
                    ctx.exec().set_exception(Value::Str(err.to_string().into()));
                    return null_err_rc;
                }
                Err(err) => {
                    return status_to_frame_rc(raise_op_error(ctx, Some(&host), err.into()));
                }
            };
            return match resolved.target {
                VCallTarget::Immediate(v) => {
                    unsafe { native_regs_mut(frame)[dst as usize] = v };
                    0
                }
                VCallTarget::StructValueEq => {
                    let Some(&other_reg) = arg_regs.first() else {
                        let _ = record_internal_error(ctx, anyhow::anyhow!("StructValueEq missing argument"));
                        return 4;
                    };
                    let other = match reg_ref(regs, other_reg) {
                        Ok(v) => v,
                        Err(err) => return status_to_frame_rc(raise_op_error(ctx, Some(&host), err.into())),
                    };
                    match crate::exec::ops::object::struct_value_eq(ctx, &resolved.this, other) {
                        Ok(eq) => { unsafe { native_regs_mut(frame)[dst as usize] = Value::Bool(eq) }; 0 }
                        Err(err) => status_to_frame_rc(raise_op_error(ctx, Some(&host), err.into())),
                    }
                }
                VCallTarget::Thrown(exc) => {
                    ctx.exec().set_exception(exc);
                    1
                }
                VCallTarget::Local { func, id } => unsafe {
                    invoke_vcall_local(frame, ctx, &host, dst, func, id, resolved.this, regs, arg_regs, mta, None)
                },
            };
        }
    }

    // Slow path: full virtual dispatch resolution.
    let caller_mta = unsafe { opaque_mta((*frame).method_type_args) };
    let recv_ref = regs.first();
    let resolved = match resolve_frame_vcall(
        ctx, module, &obj_val, method_str, argc, ic, caller_mta, recv_ref,
    ) {
        Ok(r) => r,
        Err(err) if matches!(obj_val, Value::Null) => {
            ctx.exec().set_exception(Value::Str(err.to_string().into()));
            return null_err_rc;
        }
        Err(err) => {
            return status_to_frame_rc(raise_op_error(ctx, Some(module), err.into()));
        }
    };

    match resolved.target {
        VCallTarget::Immediate(v) => {
            unsafe { native_regs_mut(frame)[dst as usize] = v };
            0
        }
        VCallTarget::StructValueEq => {
            let Some(&other_reg) = arg_regs.first() else {
                let _ = record_internal_error(
                    ctx,
                    anyhow::anyhow!("StructValueEq missing argument"),
                );
                return 4;
            };
            let other = match reg_ref(regs, other_reg) {
                Ok(v) => v,
                Err(err) => {
                    return status_to_frame_rc(raise_op_error(ctx, Some(module), err.into()));
                }
            };
            match crate::exec::ops::object::struct_value_eq(ctx, &resolved.this, other) {
                Ok(eq) => {
                    unsafe { native_regs_mut(frame)[dst as usize] = Value::Bool(eq) };
                    0
                }
                Err(err) => status_to_frame_rc(raise_op_error(ctx, Some(module), err.into())),
            }
        }
        VCallTarget::Thrown(exc) => {
            ctx.exec().set_exception(exc);
            1
        }
        VCallTarget::Local { func, id } => {
            let cache_reader =
                reader_site.filter(|_| id.is_some() && core_vcall_ic_hit(ic, &obj_val) == id);
            on_local(func, id, resolved.this, regs, arg_regs, cache_reader)
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn invoke_vcall_local(
    frame: *mut NativeFrame,
    ctx: &VmContext,
    module: &Module,
    dst: u32,
    func: &Function,
    id: Option<usize>,
    this_val: Value,
    regs: &[Value],
    arg_regs: &[u32],
    mta: &[std::sync::Arc<str>],
    cache_reader: Option<&FieldIcEntry>,
) -> u8 {
    if mta.is_empty() && arg_regs.is_empty() {
        if let Some(value) =
            crate::exec::forward::try_field_read_cached(ctx, func, &this_val, cache_reader)
        {
            unsafe { native_regs_mut(frame)[dst as usize] = value };
            return 0;
        }
    }
    // `[Native]` extern wrappers (e.g. boxed struct `GetHashCode`, `string.CharAt`) never
    // execute compiled machine code — fold directly in Core with 0 cross-DSO hops.
    if mta.is_empty() && arg_regs.len() + 1 == func.param_count {
        if let Some(fwd_id) = crate::exec::forward::forward_of(ctx, module, func) {
            return match crate::exec::forward::run_folded(
                ctx,
                func,
                fwd_id,
                Some(this_val),
                regs,
                arg_regs,
                || module,
            ) {
                Ok(v) => {
                    #[cfg(feature = "interp")]
                    if ctx.exec().has_async_cont() {
                        return 2;
                    }
                    if let Some(slot) = unsafe { native_regs_mut(frame) }.get_mut(dst as usize) {
                        *slot = v.unwrap_or(Value::Null);
                    }
                    0
                }
                Err(f) => status_to_frame_rc(raised_into_status(ctx, f.raise(ctx, module, func))),
            };
        }
    }
    let args = CallArgs::Receiver {
        receiver: this_val,
        regs,
        indices: arg_regs,
    };
    let result = if let Some(fn_id) = id {
        if let Some(tier) = crate::exec::current_tier(ctx)
            .and_then(crate::exec::ActiveTier::backend::<crate::exec::engine::OptimizingTier>)
        {
            tier.invoke_from_jit(ctx, fn_id, &args, mta)
        } else {
            None
        }
    } else {
        None
    };
    let outcome = match result {
        Some(res) => res,
        None => crate::exec::invoke_args(ctx, module, func, args, mta),
    };
    match outcome {
        Ok(ExecOutcome::Returned(ret)) => {
            if let Some(slot) = unsafe { native_regs_mut(frame) }.get_mut(dst as usize) {
                *slot = ret.unwrap_or(Value::Null);
            }
            0
        }
        Ok(ExecOutcome::Suspended) => {
            let regs_mut = unsafe { native_regs_mut(frame) };
            if regs_mut
                .get(dst as usize)
                .is_none_or(|v| !matches!(v, Value::StructRef { .. }))
            {
                if let Some(slot) = regs_mut.get_mut(dst as usize) {
                    *slot = Value::Null;
                }
            }
            2
        }
        Ok(ExecOutcome::Thrown(exc)) => {
            ctx.exec().set_exception(exc);
            1
        }
        Err(err) => {
            let _ = record_internal_error(ctx, err);
            4
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn vcall_frame_impl(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    mta: &[std::sync::Arc<str>],
) -> u8 {
    #[cfg(test)]
    VCALL_SLOW_HITS.with(|c| c.set(c.get().wrapping_add(1)));
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let Some(module) = active_module(ctx) else {
        let _ = record_internal_error(ctx, anyhow::anyhow!("VCall: missing active module"));
        return 4;
    };
    let method = unsafe { baked_str(method_ptr, method_len) };
    unsafe {
        dispatch_vcall_common(
            frame,
            ctx,
            module,
            dst,
            obj,
            method,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            mta,
            1,
            |func, id, this_val, regs, arg_regs, cache_reader| {
                invoke_vcall_local(
                    frame,
                    ctx,
                    module,
                    dst,
                    func,
                    id,
                    this_val,
                    regs,
                    arg_regs,
                    mta,
                    cache_reader,
                )
            },
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn vcall_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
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
        vcall_frame_impl(
            frame,
            thread,
            dst,
            obj,
            method_ptr,
            method_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            &[],
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn vcall_mta_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    mta_ptr: *const c_void,
    mta_len: usize,
) -> u8 {
    let site_mta: &[std::sync::Arc<str>] = if mta_ptr.is_null() || mta_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(mta_ptr.cast::<std::sync::Arc<str>>(), mta_len) }
    };
    let bound: Vec<std::sync::Arc<str>>;
    let effective = if site_mta
        .iter()
        .any(|s| crate::zpkg::index::type_param_markers::has_markers(s))
    {
        if let Some(ctx) = unsafe { vm_ref(thread) } {
            let caller_mta = unsafe { opaque_mta((*frame).method_type_args) };
            let recv0 = unsafe { native_regs(frame) }.first();
            let env = TypeParamEnv::new(caller_mta, recv0);
            bound = site_mta
                .iter()
                .map(|s| std::sync::Arc::from(env.substitute(ctx, s)))
                .collect();
            &bound[..]
        } else {
            site_mta
        }
    } else {
        site_mta
    };
    unsafe {
        vcall_frame_impl(
            frame,
            thread,
            dst,
            obj,
            method_ptr,
            method_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            effective,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn vcall_interp(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    module: ModuleHandle,
    dst: u32,
    obj: u32,
    method: AbiStr,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    mta: AbiOpaqueSpan,
    out_callee: *mut FuncHandle,
    out_this: *mut AbiValue,
) -> u8 {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let Some(module) = (unsafe { module_ref(module) }).or_else(|| active_module(ctx)) else {
        let _ = record_internal_error(ctx, anyhow::anyhow!("VCall: missing active module"));
        return 4;
    };
    let mta_slice = unsafe { opaque_mta(mta) };
    let method_str = unsafe { baked_str(method.ptr, method.len) };
    unsafe {
        dispatch_vcall_common(
            frame,
            ctx,
            module,
            dst,
            obj,
            method_str,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            mta_slice,
            4,
            |func, id, this_val, regs, arg_regs, cache_reader| {
                if mta_slice.is_empty() {
                    if argc == 0 {
                        if let Some(val) = crate::exec::forward::try_field_read_cached(
                            ctx,
                            func,
                            &this_val,
                            cache_reader,
                        ) {
                            native_regs_mut(frame)[dst as usize] = val;
                            return 0;
                        }
                    }
                    if argc + 1 == func.param_count {
                        if let Some(fid) = crate::exec::forward::forward_of(ctx, module, func) {
                            return match crate::exec::forward::run_folded(
                                ctx,
                                func,
                                fid,
                                Some(this_val),
                                regs,
                                arg_regs,
                                || module,
                            ) {
                                Ok(ret) => {
                                    #[cfg(feature = "interp")]
                                    if ctx.exec().has_async_cont() {
                                        return 2;
                                    }
                                    native_regs_mut(frame)[dst as usize] =
                                        ret.unwrap_or(Value::Null);
                                    0
                                }
                                Err(f) => status_to_frame_rc(raised_into_status(
                                    ctx,
                                    f.raise(ctx, module, func),
                                )),
                            };
                        }
                    }
                }
                #[cfg(not(feature = "jit"))]
                let _ = id;
                // Speculative optimizing-tier handoff (skipped if any arg is `Value::Ref`).
                #[cfg(feature = "jit")]
                if let Some(site_id) = id {
                    if let Some(tier) = crate::exec::current_tier(ctx) {
                        let has_ref = matches!(this_val, Value::Ref { .. })
                            || arg_regs
                                .iter()
                                .any(|&r| matches!(regs.get(r as usize), Some(Value::Ref { .. })));
                        if !has_ref {
                            if let Some(res) = tier.invoke(
                                ctx,
                                crate::exec::TierTarget::Site(site_id),
                                CallArgs::Receiver {
                                    receiver: this_val,
                                    regs,
                                    indices: arg_regs,
                                },
                                mta_slice,
                            ) {
                                return match res {
                                    Ok(ExecOutcome::Returned(ret)) => {
                                        native_regs_mut(frame)[dst as usize] =
                                            ret.unwrap_or(Value::Null);
                                        0
                                    }
                                    Ok(ExecOutcome::Suspended) => {
                                        let dst_slot = &mut native_regs_mut(frame)[dst as usize];
                                        if !matches!(dst_slot, Value::StructRef { .. }) {
                                            *dst_slot = Value::Null;
                                        }
                                        2
                                    }
                                    Ok(ExecOutcome::Thrown(exc)) => {
                                        ctx.exec().set_exception(exc);
                                        1
                                    }
                                    Err(err) => {
                                        let _ = record_internal_error(ctx, err);
                                        4
                                    }
                                };
                            }
                        }
                    }
                }
                if let Some(slot) = out_callee.as_mut() {
                    *slot = (func as *const Function).cast::<c_void>();
                }
                if let Some(slot) = out_this.as_mut() {
                    *slot = val_to_abi(this_val);
                }
                3
            },
        )
    }
}
