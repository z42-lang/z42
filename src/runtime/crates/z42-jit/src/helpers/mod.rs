//! `extern "C"` runtime helpers owned by `z42-jit` and bound directly into Cranelift `JITBuilder`.
//!
//! Pure scalar helpers execute inline via `z42_rs::engine::scalar`; VM-domain operations call Core's
//! stateless domain `*Service` tables (`FrameService`, `ObjectService`, `ArrayService`,
//! `StructService`, `DispatchService`) without linking any Core Rust internals.

pub(crate) mod arith;
pub(crate) mod array;
pub(crate) mod call;
pub(crate) mod closure;
pub(crate) mod control;
pub(crate) mod object;
pub(crate) mod object_field;
pub(crate) mod struct_ops;
pub(crate) mod value;
pub(crate) mod vcall_ic;

use core::ffi::c_void;

use z42_abi::component::ComponentStatus;
use z42_rs::engine::layout::{HelperSymbol, NativeFrame};
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOutcomeKind, AbiStr, AbiValue, ThreadHandle,
};

use crate::runtime::frame::{
    call_entry, frame_regs, frame_regs_mut, FnEntry, JitFrame, NativeOutcome,
    JIT_STATUS_INTERNAL_ERROR, JIT_STATUS_SUSPEND,
};
use crate::runtime::services::{jit_rt, ServiceBundle};
use crate::runtime::state::JitRuntime;

/// Borrow register `idx` from a native frame or report an internal register error.
#[inline(always)]
pub(crate) fn reg_ref(regs: &[AbiValue], idx: u32) -> Result<AbiValue, String> {
    regs.get(idx as usize)
        .copied()
        .ok_or_else(|| format!("undefined register %{idx}"))
}

/// Map a Core `ComponentStatus` to the JIT helper frame return code
/// (`0` ok, `1` managed throw, `2` suspend, `4` non-catchable internal error).
#[inline]
pub(crate) fn status_to_jit_rc(st: ComponentStatus) -> u8 {
    match st {
        ComponentStatus::OK => 0,
        ComponentStatus::THROWN => 1,
        ComponentStatus::SUSPENDED => JIT_STATUS_SUSPEND,
        _ => JIT_STATUS_INTERNAL_ERROR,
    }
}

/// Report a fatal internal error into Core's pending exception channel and return
/// non-catchable helper status `JIT_STATUS_INTERNAL_ERROR` (`4`).
#[cold]
#[inline(never)]
pub(crate) unsafe fn report_internal(rt: &JitRuntime, ctx: ThreadHandle, msg: &str) -> u8 {
    unsafe { (rt.services.frame.report_internal_error)(ctx, AbiStr::from_str(msg)) };
    JIT_STATUS_INTERNAL_ERROR
}

/// Write an [`AbiExecOutcome`] returned by Core's baseline fallback into `regs[dst]` and return
/// the JIT helper status (`0` ok, `1` exception pending, `2` suspend unwind, `4` internal error).
#[inline]
pub(crate) unsafe fn store_abi_outcome(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    regs: &mut [AbiValue],
    dst: u32,
    outcome: AbiExecOutcome,
) -> u8 {
    match outcome.kind {
        AbiOutcomeKind::ReturnedVoid => {
            if let Some(slot) = regs.get_mut(dst as usize) {
                *slot = AbiValue::NULL;
            }
            0
        }
        AbiOutcomeKind::ReturnedValue => {
            if let Some(slot) = regs.get_mut(dst as usize) {
                *slot = outcome.value;
            }
            0
        }
        AbiOutcomeKind::Suspended => {
            if regs
                .get(dst as usize)
                .is_none_or(|v| v.tag != z42_abi::types::value_tag::STRUCT_REF)
            {
                if let Some(slot) = regs.get_mut(dst as usize) {
                    *slot = AbiValue::NULL;
                }
            }
            JIT_STATUS_SUSPEND
        }
        AbiOutcomeKind::Thrown => {
            unsafe { (rt.services.frame.set_exception)(ctx, outcome.value) };
            1
        }
        AbiOutcomeKind::InternalError => JIT_STATUS_INTERNAL_ERROR,
    }
}

/// Prepare a callee frame in-place from `args`, set `method_type_args`, and invoke compiled `entry`.
#[inline(always)]
pub(crate) unsafe fn call_with_args(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    entry: &FnEntry,
    args: &AbiCallArgs,
    mta: AbiOpaqueSpan,
) -> NativeOutcome {
    if entry.has_async_builtin && unsafe { crate::runtime::ref_args::call_args_has_ref(args) } {
        return unsafe {
            crate::runtime::ref_args::invoke_baseline_with_refs(rt, ctx, entry, args, mta)
        };
    }
    match unsafe {
        JitFrame::with_prepared(
            || rt.services.reg_slab(ctx),
            entry.max_reg,
            args,
            mta,
            |frame| call_entry(rt, ctx, entry, frame),
        )
    } {
        Ok(outcome) => outcome,
        Err(msg) => {
            let _ = unsafe { report_internal(rt, ctx, &msg) };
            NativeOutcome::InternalError
        }
    }
}

/// Bind forwarded method/class type markers on a generic call site before invoking `f`,
/// dropping any temporary Core-owned `Vec<String>` buffer immediately after `f` returns.
#[inline]
pub(crate) unsafe fn with_bound_mta<R>(
    rt: &JitRuntime,
    frame: *const NativeFrame,
    ctx: ThreadHandle,
    site_mta: AbiOpaqueSpan,
    f: impl FnOnce(AbiOpaqueSpan) -> R,
) -> R {
    if site_mta.len == 0 || site_mta.ptr.is_null() {
        return f(AbiOpaqueSpan::EMPTY);
    }
    let caller_mta = unsafe { (*frame).method_type_args };
    let recv0 = unsafe { crate::runtime::frame::frame_recv0(frame) };
    let mut handle: *mut c_void = core::ptr::null_mut();
    let mut bound = site_mta;
    let _ = unsafe {
        (rt.services.object.bind_forwarded_mta)(
            ctx,
            site_mta,
            caller_mta,
            recv0,
            &mut handle,
            &mut bound,
        )
    };
    let result = f(bound);
    if !handle.is_null() {
        unsafe { (rt.services.object.drop_bound_mta)(handle) };
    }
    result
}

/// Run a pure scalar helper over `frame.regs` and write `dst`.
#[inline]
pub(crate) unsafe fn scalar_op(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    op: impl FnOnce(&[AbiValue]) -> Result<AbiValue, String>,
) -> u8 {
    let regs = unsafe { frame_regs(frame) };
    let value = match op(regs) {
        Ok(v) => v,
        Err(msg) => {
            let rt = unsafe { jit_rt(ctx) };
            return unsafe { report_internal(rt, ctx, &msg) };
        }
    };
    let regs_mut = unsafe { frame_regs_mut(frame) };
    let Some(slot) = regs_mut.get_mut(dst as usize) else {
        let rt = unsafe { jit_rt(ctx) };
        return unsafe { report_internal(rt, ctx, &format!("undefined register %{dst}")) };
    };
    *slot = value;
    0
}

/// Return the complete direct-bind symbol table for Cranelift's `JITBuilder`.
///
/// Hot pure-Core frame operations (`jit_obj_new`, `jit_builtin`,
/// `jit_vcall_mta`, `jit_array_get`, `jit_array_set`, `jit_struct_alloc`,
/// `jit_struct_copy`) are bound directly to Core's domain `*Service` function
/// pointers to avoid cross-DSO trampoline overhead on tight loops.
pub(crate) fn helper_symbols(services: &ServiceBundle) -> Vec<HelperSymbol> {
    let mut out = Vec::with_capacity(80);
    macro_rules! sym {
        ($name:expr, $fn:expr) => {
            out.push(HelperSymbol::new($name, $fn as *const c_void));
        };
    }
    // value
    sym!("jit_const_i32", value::jit_const_i32);
    sym!("jit_const_i64", value::jit_const_i64);
    sym!("jit_const_f64", value::jit_const_f64);
    sym!("jit_const_bool", value::jit_const_bool);
    sym!("jit_const_char", value::jit_const_char);
    sym!("jit_const_null", value::jit_const_null);
    sym!("jit_const_str", value::jit_const_str);
    sym!("jit_copy", value::jit_copy);
    sym!("jit_str_concat", value::jit_str_concat);
    sym!("jit_to_str", value::jit_to_str);
    sym!("jit_to_str_u64", value::jit_to_str_u64);
    sym!("jit_get_bool", value::jit_get_bool);
    // control
    sym!("jit_throw", control::jit_throw);
    sym!("jit_install_catch", control::jit_install_catch);
    sym!("jit_install_local_catch", control::jit_install_local_catch);
    sym!("jit_match_catch_type", control::jit_match_catch_type);
    sym!("jit_check_safepoint_slow", control::jit_check_safepoint_slow);
    sym!("jit_stack_overflow", control::jit_stack_overflow);
    sym!("jit_fatal_pending", control::jit_fatal_pending);
    // arith
    sym!("jit_add", arith::jit_add);
    sym!("jit_sub", arith::jit_sub);
    sym!("jit_mul", arith::jit_mul);
    sym!("jit_div", arith::jit_div);
    sym!("jit_rem", arith::jit_rem);
    sym!("jit_eq", arith::jit_eq);
    sym!("jit_ne", arith::jit_ne);
    sym!("jit_lt", arith::jit_lt);
    sym!("jit_le", arith::jit_le);
    sym!("jit_gt", arith::jit_gt);
    sym!("jit_ge", arith::jit_ge);
    sym!("jit_and", arith::jit_and);
    sym!("jit_or", arith::jit_or);
    sym!("jit_not", arith::jit_not);
    sym!("jit_neg", arith::jit_neg);
    sym!("jit_bit_and", arith::jit_bit_and);
    sym!("jit_bit_or", arith::jit_bit_or);
    sym!("jit_bit_xor", arith::jit_bit_xor);
    sym!("jit_bit_not", arith::jit_bit_not);
    sym!("jit_shl", arith::jit_shl);
    sym!("jit_shr", arith::jit_shr);
    sym!("jit_eq_str", arith::jit_eq_str);
    sym!("jit_str_index_of", arith::jit_str_index_of);
    sym!("jit_add_str", arith::jit_add_str);
    sym!("jit_add_str_u64", arith::jit_add_str_u64);
    // call
    sym!("jit_call", call::jit_call);
    sym!("jit_call_append", call::jit_call_append);
    sym!("jit_call_direct", call::jit_call_direct);
    sym!("jit_call_mta", call::jit_call_mta);
    sym!("jit_direct_call_post_cold", call::jit_direct_call_post_cold);
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            sym!("jit_null_locals", call::jit_null_locals_avx2);
        } else {
            sym!("jit_null_locals", call::jit_null_locals);
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    sym!("jit_null_locals", call::jit_null_locals);
    sym!("jit_builtin", services.dispatch.exec_builtin_frame);
    sym!("jit_capture_direct_suspend", call::jit_capture_direct_suspend);
    sym!("jit_native_module", call::jit_native_module);
    // array
    sym!("jit_array_new", services.array.array_new_frame);
    sym!("jit_array_new_zeroed_fast", services.array.array_new_zeroed_fast);
    sym!("jit_str_from_utf8_fast", services.array.str_from_utf8_fast);
    sym!("jit_array_new_lit", array::jit_array_new_lit);
    sym!("jit_array_get", services.array.array_get_frame);
    sym!("jit_array_data_opt", services.array.packed_data_frame);
    sym!("jit_array_ref_data_opt", services.array.ref_data_frame);
    sym!("jit_array_set", services.array.array_set_frame);
    sym!("jit_array_len", array::jit_array_len);
    // object
    sym!("jit_obj_new", services.object.obj_new_frame);
    sym!("jit_obj_new_ctorless_fast", services.object.obj_new_ctorless_fast);
    sym!("jit_obj_new_plain_alloc_fast", services.object.obj_new_plain_alloc_fast);
    sym!("jit_obj_new_direct", vcall_ic::jit_obj_new_direct);
    sym!("jit_typeof", object::jit_typeof);
    sym!("jit_default_of", object::jit_default_of);
    sym!("jit_method_type_arg", object::jit_method_type_arg);
    sym!("jit_load_method_witness", object::jit_load_method_witness);
    sym!("jit_method_struct_alloc", struct_ops::jit_method_struct_alloc);
    sym!("jit_method_default", object::jit_method_default);
    sym!("jit_convert", object::jit_convert);
    sym!("jit_field_get", object_field::jit_field_get);
    sym!("jit_field_set", object_field::jit_field_set);
    sym!("jit_is_instance", object::jit_is_instance);
    sym!("jit_is_instance_ic", object::jit_is_instance_ic);
    sym!("jit_as_cast_checked", object::jit_as_cast_checked);
    sym!("jit_as_cast_ic", object::jit_as_cast_ic);
    sym!("jit_static_get", object::jit_static_get);
    sym!("jit_static_set", object::jit_static_set);
    // vcall
    sym!("jit_vcall", vcall_ic::jit_vcall);
    sym!("jit_vcall_leaf", vcall_ic::jit_vcall_leaf);
    sym!("jit_vcall_direct", vcall_ic::jit_vcall_direct);
    sym!("jit_vcall_mta", services.dispatch.vcall_mta_frame);
    // closure
    sym!("jit_load_fn", closure::jit_load_fn);
    sym!("jit_mk_clos", closure::jit_mk_clos);
    sym!("jit_call_indirect", closure::jit_call_indirect);
    // struct value-type helpers
    sym!("jit_struct_alloc", services.structs.struct_alloc_frame);
    sym!("jit_struct_alloc_fast", services.structs.struct_alloc_cached_frame);
    sym!("jit_struct_copy", services.structs.struct_copy_frame);
    sym!("jit_struct_copy_dynamic", struct_ops::jit_struct_copy_dynamic);
    sym!("jit_struct_field_get_prim", struct_ops::jit_struct_field_get_prim);
    sym!("jit_struct_field_get_fast", services.structs.struct_field_get_cached_frame);
    sym!("jit_struct_field_get_scalar", services.structs.struct_field_get_scalar_frame);
    sym!("jit_struct_field_set_prim", struct_ops::jit_struct_field_set_prim);
    sym!("jit_struct_field_set_fast", services.structs.struct_field_set_cached_frame);
    sym!("jit_struct_field_set_scalar", services.structs.struct_field_set_scalar_frame);
    sym!("jit_load_local_addr", struct_ops::jit_load_local_addr);
    sym!("jit_load_elem_addr", struct_ops::jit_load_elem_addr);
    sym!("jit_load_field_addr", struct_ops::jit_load_field_addr);
    sym!("jit_pin_ptr", struct_ops::jit_pin_ptr);
    sym!("jit_unpin_ptr", struct_ops::jit_unpin_ptr);
    out
}
