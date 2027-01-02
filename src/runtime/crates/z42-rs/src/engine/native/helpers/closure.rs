//! Closure helpers (`LoadFn` / `MkClos` / `CallIndirect`) parameterized over [`NativeEngineRuntime`].

use core::ffi::c_void;

use z42_abi::component::ComponentStatus;
use z42_abi::types::{AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiStr, AbiValue, ThreadHandle};
use crate::engine::layout::NativeFrame;

use crate::engine::native::engine::NativeEngineRuntime;
use crate::engine::native::frame::{frame_regs, frame_regs_mut, TopPcGuard};

use super::{call_with_args, reg_ref, report_internal, status_to_jit_rc, store_abi_outcome};

pub unsafe extern "C" fn jit_load_fn<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    name_ptr: *const u8,
    name_len: usize,
    tok: *const c_void,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (svc.object.load_fn)(
            ctx,
            rt.module(),
            svc.layout.unresolved_token,
            tok,
            AbiStr {
                ptr: name_ptr,
                len: name_len,
            },
            &mut out,
        )
    };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        1
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_mk_clos<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    baked: u32,
    name_ptr: *const u8,
    name_len: usize,
    tok: *const c_void,
    caps_ptr: *const u32,
    caps_len: usize,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let regs = unsafe { frame_regs(frame) };
    let mut out = AbiValue::NULL;
    let req = crate::engine::services::AbiMkClosureReq {
        baked_id: baked,
        _pad: 0,
        token_ptr: tok,
        fn_name: AbiStr {
            ptr: name_ptr,
            len: name_len,
        },
        regs_ptr: regs.as_ptr(),
        regs_len: regs.len(),
        cap_indices_ptr: caps_ptr,
        cap_indices_len: caps_len,
    };
    let st = unsafe { (svc.object.mk_closure)(ctx, rt.module(), &req, &mut out) };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        status_to_jit_rc(st)
    }
}

pub unsafe extern "C" fn jit_call_indirect<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    callee: u32,
    args_ptr: *const u32,
    args_len: usize,
    caller_offset: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let module = rt.module();
    let regs = unsafe { frame_regs(frame) };
    let target = match reg_ref(regs, callee) {
        Ok(v) => v,
        Err(msg) => return unsafe { report_internal(svc, ctx, &msg) },
    };

    let mut fn_id = svc.layout.unresolved_token;
    let mut has_env = 0u8;
    let mut env_val = AbiValue::NULL;
    let st = unsafe {
        (svc.dispatch.decode_indirect)(ctx, module, target, &mut fn_id, &mut has_env, &mut env_val)
    };
    if st != ComponentStatus::OK {
        return status_to_jit_rc(st);
    }

    let mut handled = 0u8;
    let mut boxed_out = AbiExecOutcome::VOID;
    let req = crate::engine::services::AbiIndirectBoxedReq {
        fn_id,
        has_env,
        _pad: [0; 3],
        caller_offset,
        _pad2: 0,
        frame_id_ptr: unsafe { &mut (*frame).frame_id },
        env_val,
        regs_ptr: regs.as_ptr(),
        regs_len: regs.len(),
        arg_indices_ptr: args_ptr,
        arg_indices_len: args_len,
    };
    let st_box = unsafe {
        (svc.dispatch.try_indirect_boxed)(
            ctx,
            module,
            &req,
            &mut handled,
            &mut boxed_out,
        )
    };
    if handled != 0 {
        if st_box != ComponentStatus::OK {
            return 1;
        }
        return unsafe { store_abi_outcome(svc, ctx, frame_regs_mut(frame), dst, boxed_out) };
    }

    let regs = unsafe { frame_regs(frame) };
    let call_args = if has_env != 0 {
        AbiCallArgs::receiver(env_val, regs.as_ptr(), regs.len(), args_ptr, args_len)
    } else {
        AbiCallArgs::registers(regs.as_ptr(), regs.len(), args_ptr, args_len)
    };

    let _pc = unsafe { TopPcGuard::new(svc, ctx, caller_offset) };
    if let Some(entry) = rt.resolve_fn_by_id_tiered(ctx, fn_id as usize) {
        let outcome = unsafe { call_with_args(rt, ctx, entry, &call_args, AbiOpaqueSpan::EMPTY) };
        return outcome.store_into(unsafe { frame_regs_mut(frame) }, dst);
    }
    if R::IS_AOT && unsafe { svc.has_optimizing_engine(ctx) } {
        let mut out = AbiExecOutcome::VOID;
        if unsafe {
            (svc.dispatch.try_tier_invoke)(
                ctx,
                z42_abi::types::AbiTierTargetKind::SiteId,
                fn_id as usize,
                core::ptr::null(),
                &call_args,
                AbiOpaqueSpan::EMPTY,
                &mut out,
            )
        } == z42_abi::types::AbiTryStatus::Handled
        {
            return unsafe { store_abi_outcome(svc, ctx, frame_regs_mut(frame), dst, out) };
        }
    }

    let Some(callee_func) = rt.fn_of(ctx, fn_id as usize) else {
        return unsafe {
            report_internal(
                svc,
                ctx,
                &format!("CallIndirect: function id {fn_id} is not registered"),
            )
        };
    };
    let mut out = AbiExecOutcome::VOID;
    let st2 = unsafe {
        (svc.dispatch.invoke_baseline)(
            ctx,
            module,
            callee_func,
            &call_args,
            AbiOpaqueSpan::EMPTY,
            &mut out,
        )
    };
    if st2 != ComponentStatus::OK {
        return 1;
    }
    unsafe { store_abi_outcome(svc, ctx, frame_regs_mut(frame), dst, out) }
}
