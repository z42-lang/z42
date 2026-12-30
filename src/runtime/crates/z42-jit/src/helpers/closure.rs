//! Closure helpers (`LoadFn` / `MkClos` / `CallIndirect`) inside `z42-jit`.

use core::ffi::c_void;

use z42_abi::component::ComponentStatus;
use z42_rs::engine::layout::NativeFrame;
use z42_abi::types::{AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiStr, AbiValue, ThreadHandle};

use crate::runtime::frame::{frame_regs, frame_regs_mut};
use crate::runtime::services::jit_rt;

use super::{call_with_args, reg_ref, report_internal, store_abi_outcome};

pub(crate) unsafe extern "C" fn jit_load_fn(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    name_ptr: *const u8,
    name_len: usize,
    tok: *const c_void,
) -> u8 {
    let rt = unsafe { jit_rt(ctx) };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (rt.services.object.load_fn)(
            ctx,
            rt.module,
            rt.services.layout.unresolved_token,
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
pub(crate) unsafe extern "C" fn jit_mk_clos(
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
    let rt = unsafe { jit_rt(ctx) };
    let regs = unsafe { frame_regs(frame) };
    let mut out = AbiValue::NULL;
    let req = z42_rs::engine::services::AbiMkClosureReq {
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
    let st = unsafe { (rt.services.object.mk_closure)(ctx, rt.module, &req, &mut out) };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else {
        super::status_to_jit_rc(st)
    }
}

pub(crate) unsafe extern "C" fn jit_call_indirect(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    callee: u32,
    args_ptr: *const u32,
    args_len: usize,
    caller_offset: u32,
) -> u8 {
    let rt = unsafe { jit_rt(ctx) };
    let regs = unsafe { frame_regs(frame) };
    let target = match reg_ref(regs, callee) {
        Ok(v) => v,
        Err(msg) => return unsafe { report_internal(rt, ctx, &msg) },
    };

    let mut fn_id = rt.services.layout.unresolved_token;
    let mut has_env = 0u8;
    let mut env_val = AbiValue::NULL;
    let st = unsafe {
        (rt.services.dispatch.decode_indirect)(
            ctx,
            rt.module,
            target,
            &mut fn_id,
            &mut has_env,
            &mut env_val,
        )
    };
    if st != ComponentStatus::OK {
        return super::status_to_jit_rc(st);
    }

    // Check whether the target requires boxed return / caller return slot / boxed arg coercion.
    let mut handled = 0u8;
    let mut boxed_out = AbiExecOutcome::VOID;
    let req = z42_rs::engine::services::AbiIndirectBoxedReq {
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
        (rt.services.dispatch.try_indirect_boxed)(
            ctx,
            rt.module,
            &req,
            &mut handled,
            &mut boxed_out,
        )
    };
    if handled != 0 {
        if st_box != ComponentStatus::OK {
            return 1;
        }
        return unsafe { store_abi_outcome(rt, ctx, frame_regs_mut(frame), dst, boxed_out) };
    }

    let regs = unsafe { frame_regs(frame) };
    let call_args = if has_env != 0 {
        AbiCallArgs::receiver(env_val, regs.as_ptr(), regs.len(), args_ptr, args_len)
    } else {
        AbiCallArgs::registers(regs.as_ptr(), regs.len(), args_ptr, args_len)
    };

    let _pc = unsafe { crate::runtime::frame::TopPcGuard::new(rt, ctx, caller_offset) };
    if let Some(entry) = rt.resolve_fn_by_id_tiered(ctx, fn_id as usize) {
        let outcome = unsafe { call_with_args(rt, ctx, entry, &call_args, AbiOpaqueSpan::EMPTY) };
        return outcome.store_into(unsafe { frame_regs_mut(frame) }, dst);
    }

    let Some(callee_func) = rt.fn_of(ctx, fn_id as usize) else {
        return unsafe {
            report_internal(
                rt,
                ctx,
                &format!("CallIndirect: function id {fn_id} is not registered"),
            )
        };
    };
    let mut out = AbiExecOutcome::VOID;
    let st2 = unsafe {
        (rt.services.dispatch.invoke_baseline)(
            ctx,
            rt.module,
            callee_func,
            &call_args,
            AbiOpaqueSpan::EMPTY,
            &mut out,
        )
    };
    if st2 != ComponentStatus::OK {
        return 1;
    }
    unsafe { store_abi_outcome(rt, ctx, frame_regs_mut(frame), dst, out) }
}
