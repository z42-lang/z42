//! Builtin dispatch, native module FFI calls, vtable calls, and pin operations.

use z42_abi::component::ComponentStatus;
use z42_rs::engine::layout::NativeFrame;
use z42_rs::engine::services::PinOpKind;
use z42_abi::types::{AbiValue, ModuleHandle, ThreadHandle};

use crate::object::tokens::UNRESOLVED;
use crate::object::Value;
use crate::vm::VmContext;

use crate::exec::services::{
    abi_str, abi_to_val, active_module, baked_str, lazy_frame_id, module_ref, native_regs,
    native_regs_mut, opaque_mta, raised_into_status, record_internal_error, status_to_frame_rc,
    val_to_abi, vm_ref,
};

#[cfg(feature = "interp")]
#[cold]
fn capture_native_suspend(
    ctx: &VmContext,
    dst: u32,
    name: &str,
    args: &[u32],
    regs: &[Value],
    mta: &[std::sync::Arc<str>],
    aot_site_offset: Option<u32>,
) -> ComponentStatus {
    use crate::tasks::async_cont::{capture_frame, Suspension};
    use crate::zpkg::ir::Instruction;

    let save = || -> anyhow::Result<()> {
        let Some((func_ptr, stamp)) = ctx.exec().top_vm_frame_site() else {
            anyhow::bail!("JIT {name}: missing top VmFrame");
        };
        let Some(func) = (unsafe { func_ptr.as_ref() }) else {
            anyhow::bail!("JIT {name}: null Function pointer on VmFrame");
        };
        let suspension = match name {
            "__async_suspend" => Suspension::Call(args),
            "__await_task" => Suspension::AwaitTask,
            _ => anyhow::bail!("JIT: unexpected suspension at {name}"),
        };
        let mut found = aot_site_offset.and_then(|off| {
            let (b, i) = func.offset_to_site(off);
            let (b, i) = (b as usize, i as usize);
            match func.body().blocks.get(b).and_then(|blk| blk.instructions.get(i)) {
                Some(Instruction::Builtin(site)) if site.dst == dst && &*site.name == name => {
                    Some((b, i))
                }
                _ => None,
            }
        });
        if found.is_none() && !args.is_empty() {
            for (block, instruction) in func.suspend_sites() {
                if let Instruction::Builtin(site) = &func.body().blocks[block].instructions[instruction] {
                    if site.dst == dst && &*site.name == name && std::ptr::eq(&*site.args, args) {
                        found = Some((block, instruction));
                        break;
                    }
                }
            }
        }
        let Some((block, instruction)) = found else {
            anyhow::bail!(
                "JIT {name}: could not locate suspend builtin for dst %{dst} in `{}`",
                func.name
            );
        };
        capture_frame(ctx, func, block, instruction, stamp, dst, suspension, regs, mta, &[])
    };
    match save() {
        Ok(()) => ComponentStatus::SUSPENDED,
        Err(err) => {
            crate::exec::outcome::discard_suspension(ctx);
            record_internal_error(ctx, err)
        }
    }
}

pub(super) unsafe extern "C" fn exec_builtin_frame(
    frame: *mut NativeFrame,
    thread: ThreadHandle,
    dst: u32,
    builtin_id: u32,
    name_ptr: *const u8,
    name_len: usize,
    args_ptr: *const u32,
    argc: usize,
) -> u8 {
    use z42_rs::engine::layout::AOT_LOCAL_STR_BIT;

    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return 4;
    };
    let (builtin_id, aot_site_offset) = if builtin_id != UNRESOLVED && (builtin_id & AOT_LOCAL_STR_BIT) != 0 {
        (UNRESOLVED, Some(builtin_id & !AOT_LOCAL_STR_BIT))
    } else {
        (builtin_id, None)
    };
    #[cfg(not(feature = "interp"))]
    let _ = aot_site_offset;

    let regs = unsafe { native_regs(frame) };
    let arg_regs: &[u32] = if args_ptr.is_null() || argc == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(args_ptr, argc) }
    };
    #[cfg(feature = "interp")]
    if ctx.exec().has_async_cont() {
        let raw_name = unsafe { baked_str(name_ptr, name_len) };
        if raw_name == "__async_suspend" {
            let mta_slice = unsafe { opaque_mta((*frame).method_type_args) };
            return match capture_native_suspend(
                ctx,
                dst,
                raw_name,
                arg_regs,
                regs,
                mta_slice,
                aot_site_offset,
            ) {
                ComponentStatus::SUSPENDED => 2,
                other => status_to_frame_rc(other),
            };
        }
    }

    let lookup_name = if builtin_id != UNRESOLVED {
        ""
    } else {
        unsafe { baked_str(name_ptr, name_len) }
    };
    match crate::exec::builtin_dispatch::invoke_builtin(ctx, builtin_id, lookup_name, None, regs, arg_regs) {
        Ok(Some(v)) => {
            #[cfg(feature = "interp")]
            if ctx.exec().has_async_cont() {
                let raw_name = unsafe { baked_str(name_ptr, name_len) };
                if raw_name == "__await_task" {
                    let mta_slice = unsafe { opaque_mta((*frame).method_type_args) };
                    return match capture_native_suspend(
                        ctx,
                        dst,
                        raw_name,
                        arg_regs,
                        regs,
                        mta_slice,
                        aot_site_offset,
                    ) {
                        ComponentStatus::SUSPENDED => 2,
                        other => status_to_frame_rc(other),
                    };
                }
                return 2;
            }
            unsafe { native_regs_mut(frame)[dst as usize] = v };
            0
        }
        Ok(None) => {
            #[cfg(feature = "interp")]
            if ctx.exec().has_async_cont() {
                return 2;
            }
            0
        }
        Err(err) => {
            let Some(m) = active_module(ctx) else {
                let _ = record_internal_error(ctx, anyhow::anyhow!("{err:?}"));
                return 4;
            };
            let who = if lookup_name.is_empty() {
                ctx.core().runtime().builtins.name(builtin_id, "?")
            } else {
                lookup_name
            };
            status_to_frame_rc(raised_into_status(
                ctx,
                crate::exec::builtin_abi::raise(ctx, m, who, *err, &[]),
            ))
        }
    }
}

pub(super) unsafe extern "C" fn call_native(
    thread: ThreadHandle,
    module: ModuleHandle,
    req: *const z42_rs::engine::services::AbiCallNativeReq,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(req) = (unsafe { req.as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_val) = (unsafe { out_val.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let z42_rs::engine::services::AbiCallNativeReq {
        mod_name,
        type_name,
        symbol,
        regs_ptr,
        regs_len,
        arg_indices_ptr,
        arg_indices_len,
    } = *req;
    let provider = unsafe { abi_str(mod_name) }.unwrap_or("<invalid>");
    let ty_name = unsafe { abi_str(type_name) }.unwrap_or("");
    let sym = unsafe { abi_str(symbol) }.unwrap_or("<invalid>");
    let regs: &[Value] = if regs_ptr.is_null() || regs_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(regs_ptr.cast::<Value>(), regs_len) }
    };
    let arg_regs: &[u32] = if arg_indices_ptr.is_null() || arg_indices_len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(arg_indices_ptr, arg_indices_len) }
    };
    if ty_name.is_empty() {
        return match crate::exec::builtin_dispatch::invoke_module(ctx, provider, sym, regs, arg_regs) {
            Ok(Some(v)) => {
                *out_val = val_to_abi(v);
                ComponentStatus::OK
            }
            Ok(None) => ComponentStatus::UNAVAILABLE,
            Err(err) => {
                let Some(m) = (unsafe { module_ref(module) }).or_else(|| ctx.module().map(|m| &**m))
                else {
                    return record_internal_error(ctx, anyhow::anyhow!("{err:?}"));
                };
                raised_into_status(
                    ctx,
                    crate::exec::builtin_abi::raise(ctx, m, &format!("{provider}::{sym}"), *err, &[]),
                )
            }
        };
    }
    #[cfg(feature = "native-interop")]
    {
        ctx.counters()
            .native_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ctx.emit_native_call_entered(provider, ty_name, sym);
        let services = match crate::exec::native_call_services::services(ctx) {
            Ok(s) => s,
            Err(err) => return record_internal_error(ctx, err),
        };
        match (services.call)(ctx, provider, ty_name, sym, regs, arg_regs) {
            Ok(val) => {
                *out_val = val_to_abi(val);
                ComponentStatus::OK
            }
            Err(crate::exec::native_call_services::NativeCallError::InvalidMarshal(message)) => {
                let Some(m) =
                    (unsafe { module_ref(module) }).or_else(|| ctx.module().map(|m| &**m))
                else {
                    return record_internal_error(ctx, anyhow::anyhow!("{message}"));
                };
                match crate::exec::exception::make_stdlib_exception(
                    ctx,
                    m,
                    "Std.InvalidMarshalException",
                    message,
                ) {
                    Ok(exc) => {
                        ctx.exec().set_exception(exc);
                        ComponentStatus::THROWN
                    }
                    Err(err) => record_internal_error(ctx, err),
                }
            }
            Err(crate::exec::native_call_services::NativeCallError::Internal(err)) => {
                record_internal_error(ctx, err)
            }
        }
    }
    #[cfg(not(feature = "native-interop"))]
    {
        record_internal_error(
            ctx,
            anyhow::anyhow!(
                "native interop opcode encountered in a build with `native-interop` feature disabled"
            ),
        )
    }
}

pub(super) unsafe extern "C" fn call_native_vtable(thread: ThreadHandle, vtable_slot: u32) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    #[cfg(feature = "native-interop")]
    let msg = format!(
        "CallNativeVtable not yet implemented (spec C5 / impl-source-generator): slot={vtable_slot}"
    );
    #[cfg(not(feature = "native-interop"))]
    let msg = {
        let _ = vtable_slot;
        "native interop opcode encountered in a build with `native-interop` feature disabled"
            .to_owned()
    };
    record_internal_error(ctx, anyhow::anyhow!(msg))
}

pub(super) unsafe extern "C" fn pin_op(
    thread: ThreadHandle,
    module: ModuleHandle,
    op: PinOpKind,
    frame_id_ptr: *mut u32,
    val: AbiValue,
    out_val: *mut AbiValue,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    #[cfg(feature = "native-interop")]
    {
        let module_opt = unsafe { module_ref(module) }.or_else(|| ctx.module().map(|m| &**m));
        let v = abi_to_val(val);
        match op {
            PinOpKind::PinPtr => {
                let Some(out_val) = (unsafe { out_val.as_mut() }) else {
                    return ComponentStatus::INVALID_ARGUMENT;
                };
                let fid = unsafe { lazy_frame_id(ctx, frame_id_ptr) };
                let view = match v {
                    Value::Str(s) => ctx.exec().alloc_pinned_view(
                        fid,
                        crate::object::PinnedViewData {
                            ptr: s.as_ptr() as u64,
                            len: s.len() as u64,
                            kind: crate::object::PinSourceKind::Str,
                        },
                        Value::Str(s),
                        None,
                    ),
                    Value::Array(arr) => {
                        let arr_ref = arr.borrow();
                        let bytes: Vec<u8> = if let Some(b) = arr_ref.byte_snapshot() {
                            b
                        } else {
                            let n_elems = arr_ref.len();
                            let mut out = Vec::with_capacity(n_elems);
                            let mut invalid: Option<(usize, String)> = None;
                            for i in 0..n_elems {
                                match arr_ref.get_boxed(i) {
                                    Value::I64(n) if (0..=255).contains(&n) => out.push(n as u8),
                                    other => {
                                        invalid = Some((i, format!("{other:?}")));
                                        break;
                                    }
                                }
                            }
                            if let Some((i, o)) = invalid {
                                let msg =
                                    format!("PinPtr Array element {i} not a u8 in 0..=255: {o}");
                                let Some(m) = module_opt else {
                                    return record_internal_error(ctx, anyhow::anyhow!("{msg}"));
                                };
                                return match crate::exec::exception::make_stdlib_exception(
                                    ctx,
                                    m,
                                    "Std.InvalidMarshalException",
                                    msg,
                                ) {
                                    Ok(exc) => {
                                        ctx.exec().set_exception(exc);
                                        ComponentStatus::THROWN
                                    }
                                    Err(err) => record_internal_error(ctx, err),
                                };
                            }
                            out
                        };
                        let len = bytes.len() as u64;
                        let buf: Box<[u8]> = bytes.into_boxed_slice();
                        let services = match crate::exec::native_call_services::services(ctx) {
                            Ok(s) => s,
                            Err(err) => return record_internal_error(ctx, err),
                        };
                        let ptr = match (services.pin_owned_buffer)(ctx, buf) {
                            Ok(p) => p,
                            Err(err) => return record_internal_error(ctx, err),
                        };
                        let release_on_core = services.release_owned_buffer_on_core;
                        let core_weak = std::sync::Arc::downgrade(ctx.core());
                        let cleanup: crate::exec::call::transient_arena::PinCleanup =
                            Box::new(move || {
                                if let Some(core) = core_weak.upgrade() {
                                    let _ = release_on_core(&core, ptr);
                                }
                            });
                        ctx.exec().alloc_pinned_view(
                            fid,
                            crate::object::PinnedViewData {
                                ptr,
                                len,
                                kind: crate::object::PinSourceKind::ArrayU8,
                            },
                            Value::Array(arr),
                            Some(cleanup),
                        )
                    }
                    other => {
                        let msg = format!(
                            "PinPtr source must be String or Array<u8>, got {:?}",
                            other
                        );
                        let Some(m) = module_opt else {
                            return record_internal_error(ctx, anyhow::anyhow!("{msg}"));
                        };
                        return match crate::exec::exception::make_stdlib_exception(
                            ctx,
                            m,
                            "Std.InvalidMarshalException",
                            msg,
                        ) {
                            Ok(exc) => {
                                ctx.exec().set_exception(exc);
                                ComponentStatus::THROWN
                            }
                            Err(err) => record_internal_error(ctx, err),
                        };
                    }
                };
                *out_val = val_to_abi(view);
                ComponentStatus::OK
            }
            PinOpKind::UnpinPtr => match v {
                Value::PinnedView { idx, frame_id } => {
                    let view = match ctx.exec().release_pinned_view(idx, frame_id) {
                        Ok(pv) => pv,
                        Err(err) => return record_internal_error(ctx, err),
                    };
                    if view.kind == crate::object::PinSourceKind::ArrayU8 {
                        let services = match crate::exec::native_call_services::services(ctx) {
                            Ok(s) => s,
                            Err(err) => return record_internal_error(ctx, err),
                        };
                        if let Err(err) = (services.release_owned_buffer)(ctx, view.ptr) {
                            return record_internal_error(ctx, err);
                        }
                    }
                    ComponentStatus::OK
                }
                other => record_internal_error(
                    ctx,
                    anyhow::anyhow!(
                        "UnpinPtr expects PinnedView (compiler-emitted UnpinPtr should always pair with a prior PinPtr); got {:?}",
                        other
                    ),
                ),
            },
        }
    }
    #[cfg(not(feature = "native-interop"))]
    {
        let _ = (module, op, frame_id_ptr, val, out_val);
        record_internal_error(
            ctx,
            anyhow::anyhow!(
                "native interop opcode encountered in a build with `native-interop` feature disabled"
            ),
        )
    }
}

