//! Tier-up OSR threshold, optimizing-tier invocation/OSR handoff, and baseline fallback callbacks.

use z42_abi::component::ComponentStatus;
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, FuncHandle, ModuleHandle, ThreadHandle,
};

use crate::exec::args::CallArgs;
use crate::metadata::Function;
use crate::object::Value;

use crate::exec::services::{
    decode_call_args, encode_outcome, module_ref, opaque_mta, raised_into_status,
    record_internal_error, val_to_abi, vm_ref,
};
use super::call::check_barriers_impl;

pub(super) unsafe extern "C" fn tier_osr_threshold(thread: ThreadHandle) -> u32 {
    #[cfg(feature = "jit")]
    {
        let Some(ctx) = (unsafe { vm_ref(thread) }) else {
            return 0;
        };
        crate::exec::current_tier(ctx).map_or(0, |tier| tier.osr_threshold)
    }
    #[cfg(not(feature = "jit"))]
    {
        let _ = thread;
        0
    }
}

pub(super) unsafe extern "C" fn try_tier_invoke(
    thread: ThreadHandle,
    target_kind: z42_abi::types::AbiTierTargetKind,
    site_id: usize,
    func: FuncHandle,
    args: *const AbiCallArgs,
    mta: AbiOpaqueSpan,
    out_outcome: *mut AbiExecOutcome,
) -> z42_abi::types::AbiTryStatus {
    #[cfg(feature = "jit")]
    {
        let Some(ctx) = (unsafe { vm_ref(thread) }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(tier) = crate::exec::current_tier(ctx) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(out_outcome) = (unsafe { out_outcome.as_mut() }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let call_args = if args.is_null() {
            CallArgs::Values(&[])
        } else {
            let Some(decoded) = (unsafe { decode_call_args(args) }) else {
                return z42_abi::types::AbiTryStatus::Fallthrough;
            };
            decoded
        };
        let target = match target_kind {
            z42_abi::types::AbiTierTargetKind::SiteId => crate::exec::TierTarget::Site(site_id),
            z42_abi::types::AbiTierTargetKind::ExistingFunc => {
                let Some(f) = (unsafe { func.cast::<Function>().as_ref() }) else {
                    return z42_abi::types::AbiTryStatus::Fallthrough;
                };
                crate::exec::TierTarget::Existing(f)
            }
        };
        let mta_slice = unsafe { opaque_mta(mta) };
        match tier.invoke(ctx, target, call_args, mta_slice) {
            Some(Ok(outcome)) => {
                *out_outcome = encode_outcome(outcome);
                z42_abi::types::AbiTryStatus::Handled
            }
            Some(Err(err)) => {
                let _ = record_internal_error(ctx, err);
                *out_outcome = AbiExecOutcome::INTERNAL_ERROR;
                z42_abi::types::AbiTryStatus::Handled
            }
            None => z42_abi::types::AbiTryStatus::Fallthrough,
        }
    }
    #[cfg(not(feature = "jit"))]
    {
        let _ = (thread, target_kind, site_id, func, args, mta, out_outcome);
        z42_abi::types::AbiTryStatus::Fallthrough
    }
}

pub(super) unsafe extern "C" fn try_tier_osr(
    thread: ThreadHandle,
    func: FuncHandle,
    loop_header: usize,
    state: *const z42_abi::types::AbiOsrState,
    out_outcome: *mut AbiExecOutcome,
) -> z42_abi::types::AbiTryStatus {
    #[cfg(feature = "jit")]
    {
        let Some(ctx) = (unsafe { vm_ref(thread) }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(tier) = crate::exec::current_tier(ctx) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(func) = (unsafe { func.cast::<Function>().as_ref() }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(state) = (unsafe { state.as_ref() }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        let Some(out_outcome) = (unsafe { out_outcome.as_mut() }) else {
            return z42_abi::types::AbiTryStatus::Fallthrough;
        };
        #[cfg(test)]
        {
            crate::exec::engine::osr_trace::record(
                crate::exec::engine::osr_trace::Event::Request {
                    header: loop_header,
                    back_edges: tier.osr_threshold,
                },
            );
        }
        let regs: &[Value] = if state.regs_ptr.is_null() || state.regs_len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(state.regs_ptr.cast::<Value>(), state.regs_len) }
        };
        let mta_slice = unsafe { opaque_mta(state.method_type_args) };
        match tier.osr(
            ctx,
            func,
            loop_header,
            crate::exec::OsrState {
                regs,
                method_type_args: mta_slice,
                frame_id: state.frame_id,
                has_ref_writebacks: state.has_ref_writebacks != 0,
            },
        ) {
            Some(Ok(outcome)) => {
                *out_outcome = encode_outcome(outcome);
                z42_abi::types::AbiTryStatus::Handled
            }
            Some(Err(err)) => {
                let _ = record_internal_error(ctx, err);
                *out_outcome = AbiExecOutcome::INTERNAL_ERROR;
                z42_abi::types::AbiTryStatus::Handled
            }
            None => z42_abi::types::AbiTryStatus::Fallthrough,
        }
    }
    #[cfg(not(feature = "jit"))]
    {
        let _ = (thread, func, loop_header, state, out_outcome);
        z42_abi::types::AbiTryStatus::Fallthrough
    }
}

pub(super) unsafe extern "C" fn invoke_baseline(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    args: *const AbiCallArgs,
    mta: AbiOpaqueSpan,
    out_outcome: *mut AbiExecOutcome,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(func) = (unsafe { func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_outcome) = (unsafe { out_outcome.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let call_args = if args.is_null() {
        CallArgs::Values(&[])
    } else {
        let Some(decoded) = (unsafe { decode_call_args(args) }) else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        decoded
    };
    let mta_slice = unsafe { opaque_mta(mta) };
    match crate::exec::invoke_args(ctx, module, func, call_args, mta_slice) {
        Ok(outcome) => {
            *out_outcome = encode_outcome(outcome);
            ComponentStatus::OK
        }
        Err(err) => record_internal_error(ctx, err),
    }
}

/// A folded `[Native]` wrapper may suspend (e.g. `Task.Yield`): the pending continuation
/// chain, not the folded return value, is then the call's outcome.
fn folded_outcome(ctx: &crate::vm::VmContext, v: Option<Value>) -> AbiExecOutcome {
    #[cfg(feature = "interp")]
    if ctx.exec().has_async_cont() {
        return AbiExecOutcome::SUSPENDED;
    }
    #[cfg(not(feature = "interp"))]
    let _ = ctx;
    match v {
        Some(val) => AbiExecOutcome::returned(val_to_abi(val)),
        None => AbiExecOutcome::VOID,
    }
}

pub(super) unsafe extern "C" fn invoke_cold_call(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    args: *const AbiCallArgs,
    mta: AbiOpaqueSpan,
    check_ambiguity: u8,
    run_barriers: u8,
    out_outcome: *mut AbiExecOutcome,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(callee) = (unsafe { func.cast::<Function>().as_ref() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_outcome) = (unsafe { out_outcome.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    if let Some(target) = module.private.as_ref().and_then(|p| p.imports.target(&callee.name)) {
        let Some((row, linked)) = target.module.function_row(&callee.name) else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        let Some(CallArgs::Registers { regs, indices }) = (unsafe { decode_call_args(args) }) else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        if !std::ptr::eq(linked, callee) || indices.len() != callee.param_count {
            return ComponentStatus::INVALID_ARGUMENT;
        }
        let Some(values) = indices.iter().map(|&i| regs.get(i as usize).copied()).collect::<Option<Vec<_>>>() else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        for (ty, value) in callee.param_types().iter().zip(&values) {
            if !matches!((crate::zpkg::index::type_names::builtin_keyword(ty), value),
                (Some("string"), Value::Str(_) | Value::Null) | (Some("int" | "long"), Value::I64(_))
                | (Some("double"), Value::F64(_)) | (Some("bool"), Value::Bool(_)) | (Some("char"), Value::Char(_)))
            {
                return ComponentStatus::INVALID_ARGUMENT;
            }
        }
        let _pins = ctx.heap().pin_all(values.iter().copied());
        if let Some(exc) = check_barriers_impl(ctx, &target.module, callee) {
            *out_outcome = AbiExecOutcome::thrown(val_to_abi(exc));
            return ComponentStatus::OK;
        }
        return match ctx.core().exec().engines.invoke_private(ctx, target.assembly, &target.module, row, &values) {
            Ok(outcome) => {
                *out_outcome = encode_outcome(outcome);
                ComponentStatus::OK
            }
            Err(err) => record_internal_error(ctx, err),
        };
    }
    if check_ambiguity != 0 {
        if let Some(exc) =
            crate::exec::symbol_resolution::ambiguous_function_exception(ctx, module, &callee.name)
        {
            *out_outcome = AbiExecOutcome::thrown(val_to_abi(exc));
            return ComponentStatus::OK;
        }
    }
    if run_barriers != 0 {
        if let Some(exc) = check_barriers_impl(ctx, module, callee) {
            *out_outcome = AbiExecOutcome::thrown(val_to_abi(exc));
            return ComponentStatus::OK;
        }
    }
    let call_args = if args.is_null() {
        CallArgs::Values(&[])
    } else {
        let Some(decoded) = (unsafe { decode_call_args(args) }) else {
            return ComponentStatus::INVALID_ARGUMENT;
        };
        decoded
    };
    let mta_slice = unsafe { opaque_mta(mta) };
    // Try cold `[Native]` wrapper fold and direct field reader when non-generic.
    if mta_slice.is_empty() {
        match call_args {
            CallArgs::Registers { regs, indices } => {
                if indices.len() == callee.param_count {
                    if let Some(id) = crate::exec::forward::forward_of(ctx, module, callee) {
                        return match crate::exec::forward::run_folded(
                            ctx,
                            callee,
                            id,
                            None,
                            regs,
                            indices,
                            || module,
                        ) {
                            Ok(v) => {
                                *out_outcome = folded_outcome(ctx, v);
                                ComponentStatus::OK
                            }
                            Err(f) => {
                                let st = raised_into_status(ctx, f.raise(ctx, module, callee));
                                if st == ComponentStatus::THROWN {
                                    let exc = ctx.exec().take_exception().unwrap_or(Value::Null);
                                    *out_outcome = AbiExecOutcome::thrown(val_to_abi(exc));
                                    ComponentStatus::OK
                                } else {
                                    *out_outcome = AbiExecOutcome::INTERNAL_ERROR;
                                    ComponentStatus::ERROR
                                }
                            }
                        };
                    }
                }
                if let Some(v) =
                    crate::exec::forward::try_jit_direct_field_read(ctx, callee, regs, indices)
                {
                    *out_outcome = AbiExecOutcome::returned(val_to_abi(v));
                    return ComponentStatus::OK;
                }
            }
            CallArgs::Receiver {
                receiver,
                regs,
                indices,
            } => {
                if indices.len() + 1 == callee.param_count {
                    if let Some(id) = crate::exec::forward::forward_of(ctx, module, callee) {
                        return match crate::exec::forward::run_folded(
                            ctx,
                            callee,
                            id,
                            Some(receiver),
                            regs,
                            indices,
                            || module,
                        ) {
                            Ok(v) => {
                                *out_outcome = folded_outcome(ctx, v);
                                ComponentStatus::OK
                            }
                            Err(f) => {
                                let st = raised_into_status(ctx, f.raise(ctx, module, callee));
                                if st == ComponentStatus::THROWN {
                                    let exc = ctx.exec().take_exception().unwrap_or(Value::Null);
                                    *out_outcome = AbiExecOutcome::thrown(val_to_abi(exc));
                                    ComponentStatus::OK
                                } else {
                                    *out_outcome = AbiExecOutcome::INTERNAL_ERROR;
                                    ComponentStatus::ERROR
                                }
                            }
                        };
                    }
                }
            }
            CallArgs::Values(_) => {}
        }
    }
    match crate::exec::invoke_args(ctx, module, callee, call_args, mta_slice) {
        Ok(outcome) => {
            *out_outcome = encode_outcome(outcome);
            ComponentStatus::OK
        }
        Err(err) => record_internal_error(ctx, err),
    }
}

