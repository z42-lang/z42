//! Monomorphized `extern "C"` native runtime helpers shared by `z42-jit` and `z42-aot`.
//!
//! Pure scalar helpers execute inline via `crate::engine::scalar`; VM-domain operations call
//! Core's stateless domain `*Service` tables (`FrameService`, `ObjectService`, `ArrayService`,
//! `StructService`, `DispatchService`) without linking any Core Rust internals.

pub mod arith;
pub mod array;
pub mod call;
pub mod closure;
pub mod control;
pub mod object;
pub mod object_field;
pub mod struct_ops;
pub mod value;
pub mod vcall_ic;

use core::ffi::c_void;

use z42_abi::component::ComponentStatus;
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOutcomeKind, AbiStr, AbiValue, ThreadHandle,
};
use crate::engine::layout::{HelperSymbol, NativeFrame};

use crate::engine::native::engine::NativeEngineRuntime;
use crate::engine::native::frame::{
    call_entry, frame_recv0, frame_regs, frame_regs_mut, FnEntry, JitFrame, NativeOutcome,
    JIT_STATUS_INTERNAL_ERROR, JIT_STATUS_SUSPEND,
};
use crate::engine::native::services::ServiceBundle;

/// Total number of runtime helper slots in `HELPER_NAMES` / AOT `__z42_aot_helpers`.
pub const HELPER_COUNT: usize = 103;

/// Canonical helper symbol names in fixed index order (`0..HELPER_COUNT`).
/// Both `helper_table` (runtime AOT binding) and `imports::declare_aot_trampolines`
/// (offline `.o` emission) index by this exact array.
pub const HELPER_NAMES: [&str; HELPER_COUNT] = [
    // value (0..12)
    "jit_const_i32",
    "jit_const_i64",
    "jit_const_f64",
    "jit_const_bool",
    "jit_const_char",
    "jit_const_null",
    "jit_const_str",
    "jit_copy",
    "jit_str_concat",
    "jit_to_str",
    "jit_to_str_u64",
    "jit_get_bool",
    // control (12..19)
    "jit_throw",
    "jit_install_catch",
    "jit_install_local_catch",
    "jit_match_catch_type",
    "jit_check_safepoint_slow",
    "jit_stack_overflow",
    "jit_fatal_pending",
    // arith (19..44)
    "jit_add",
    "jit_sub",
    "jit_mul",
    "jit_div",
    "jit_rem",
    "jit_eq",
    "jit_ne",
    "jit_lt",
    "jit_le",
    "jit_gt",
    "jit_ge",
    "jit_and",
    "jit_or",
    "jit_not",
    "jit_neg",
    "jit_bit_and",
    "jit_bit_or",
    "jit_bit_xor",
    "jit_bit_not",
    "jit_shl",
    "jit_shr",
    "jit_eq_str",
    "jit_str_index_of",
    "jit_add_str",
    "jit_add_str_u64",
    // call (44..53)
    "jit_call",
    "jit_call_append",
    "jit_call_direct",
    "jit_call_mta",
    "jit_direct_call_post_cold",
    "jit_null_locals",
    "jit_builtin",
    "jit_capture_direct_suspend",
    "jit_native_module",
    // array (53..62)
    "jit_array_new",
    "jit_array_new_zeroed_fast",
    "jit_str_from_utf8_fast",
    "jit_array_new_lit",
    "jit_array_get",
    "jit_array_data_opt",
    "jit_array_ref_data_opt",
    "jit_array_set",
    "jit_array_len",
    // object (62..81)
    "jit_obj_new",
    "jit_obj_new_ctorless_fast",
    "jit_obj_new_plain_alloc_fast",
    "jit_obj_new_direct",
    "jit_typeof",
    "jit_default_of",
    "jit_method_type_arg",
    "jit_load_method_witness",
    "jit_method_struct_alloc",
    "jit_method_default",
    "jit_convert",
    "jit_field_get",
    "jit_field_set",
    "jit_is_instance",
    "jit_is_instance_ic",
    "jit_as_cast_checked",
    "jit_as_cast_ic",
    "jit_static_get",
    "jit_static_set",
    // vcall (81..85)
    "jit_vcall",
    "jit_vcall_leaf",
    "jit_vcall_direct",
    "jit_vcall_mta",
    // closure (85..88)
    "jit_load_fn",
    "jit_mk_clos",
    "jit_call_indirect",
    // struct & ref/pin (88..103)
    "jit_struct_alloc",
    "jit_struct_alloc_fast",
    "jit_struct_copy",
    "jit_struct_copy_dynamic",
    "jit_struct_field_get_prim",
    "jit_struct_field_get_fast",
    "jit_struct_field_get_scalar",
    "jit_struct_field_set_prim",
    "jit_struct_field_set_fast",
    "jit_struct_field_set_scalar",
    "jit_load_local_addr",
    "jit_load_elem_addr",
    "jit_load_field_addr",
    "jit_pin_ptr",
    "jit_unpin_ptr",
];

#[inline(always)]
pub(crate) fn reg_ref(regs: &[AbiValue], idx: u32) -> Result<AbiValue, String> {
    regs.get(idx as usize)
        .copied()
        .ok_or_else(|| format!("undefined register %{idx}"))
}

#[inline]
pub(crate) fn status_to_jit_rc(st: ComponentStatus) -> u8 {
    match st {
        ComponentStatus::OK => 0,
        ComponentStatus::THROWN => 1,
        ComponentStatus::SUSPENDED => JIT_STATUS_SUSPEND,
        _ => JIT_STATUS_INTERNAL_ERROR,
    }
}

#[cold]
#[inline(never)]
pub(crate) unsafe fn report_internal(services: &ServiceBundle, ctx: ThreadHandle, msg: &str) -> u8 {
    unsafe { (services.frame.report_internal_error)(ctx, AbiStr::from_str(msg)) };
    JIT_STATUS_INTERNAL_ERROR
}

#[inline]
pub unsafe fn store_abi_outcome(
    services: &ServiceBundle,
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
            unsafe { (services.frame.set_exception)(ctx, outcome.value) };
            1
        }
        AbiOutcomeKind::InternalError => JIT_STATUS_INTERNAL_ERROR,
    }
}

#[inline(always)]
pub unsafe fn call_with_args<R: NativeEngineRuntime>(
    rt: &R,
    ctx: ThreadHandle,
    entry: &FnEntry,
    args: &AbiCallArgs,
    mta: AbiOpaqueSpan,
) -> NativeOutcome {
    if entry.has_async_builtin && unsafe { crate::engine::native::ref_args::call_args_has_ref(args) } {
        return unsafe { crate::engine::native::ref_args::invoke_baseline_with_refs(rt, ctx, entry, args, mta) };
    }
    let services = rt.services();
    match unsafe {
        JitFrame::with_prepared(
            || services.reg_slab(ctx),
            entry.max_reg,
            args,
            mta,
            |frame| call_entry(rt, ctx, entry, frame),
        )
    } {
        Ok(outcome) => outcome,
        Err(msg) => {
            let _ = unsafe { report_internal(services, ctx, &msg) };
            NativeOutcome::InternalError
        }
    }
}

#[inline]
pub(crate) unsafe fn with_bound_mta<R>(
    services: &ServiceBundle,
    frame: *const NativeFrame,
    ctx: ThreadHandle,
    site_mta: AbiOpaqueSpan,
    f: impl FnOnce(AbiOpaqueSpan) -> R,
) -> R {
    if site_mta.len == 0 || site_mta.ptr.is_null() {
        return f(AbiOpaqueSpan::EMPTY);
    }
    let caller_mta = unsafe { (*frame).method_type_args };
    let recv0 = unsafe { frame_recv0(frame) };
    let mut handle: *mut c_void = core::ptr::null_mut();
    let mut bound = site_mta;
    let _ = unsafe {
        (services.object.bind_forwarded_mta)(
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
        unsafe { (services.object.drop_bound_mta)(handle) };
    }
    result
}

#[inline]
pub(crate) unsafe fn scalar_op<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    op: impl FnOnce(&[AbiValue]) -> Result<AbiValue, String>,
) -> u8 {
    let regs = unsafe { frame_regs(frame) };
    let value = match op(regs) {
        Ok(v) => v,
        Err(msg) => {
            let rt = unsafe { R::from_thread(ctx) };
            return unsafe { report_internal(rt.services(), ctx, &msg) };
        }
    };
    let regs_mut = unsafe { frame_regs_mut(frame) };
    let Some(slot) = regs_mut.get_mut(dst as usize) else {
        let rt = unsafe { R::from_thread(ctx) };
        return unsafe {
            report_internal(rt.services(), ctx, &format!("undefined register %{dst}"))
        };
    };
    *slot = value;
    0
}

/// Build the ordered 103-slot helper function-pointer table for engine runtime `R`.
pub fn helper_table<R: NativeEngineRuntime>(services: &ServiceBundle) -> [*const c_void; HELPER_COUNT] {
    #[cfg(target_arch = "x86_64")]
    let null_locals_fn: *const c_void = if std::is_x86_feature_detected!("avx2") {
        call::jit_null_locals_avx2 as *const c_void
    } else {
        call::jit_null_locals as *const c_void
    };
    #[cfg(not(target_arch = "x86_64"))]
    let null_locals_fn: *const c_void = call::jit_null_locals as *const c_void;

    [
        // value (0..12)
        value::jit_const_i32 as *const c_void,
        value::jit_const_i64 as *const c_void,
        value::jit_const_f64 as *const c_void,
        value::jit_const_bool as *const c_void,
        value::jit_const_char as *const c_void,
        value::jit_const_null as *const c_void,
        value::jit_const_str::<R> as *const c_void,
        value::jit_copy as *const c_void,
        value::jit_str_concat::<R> as *const c_void,
        value::jit_to_str::<R> as *const c_void,
        value::jit_to_str_u64::<R> as *const c_void,
        value::jit_get_bool::<R> as *const c_void,
        // control (12..19)
        control::jit_throw::<R> as *const c_void,
        control::jit_install_catch::<R> as *const c_void,
        control::jit_install_local_catch::<R> as *const c_void,
        control::jit_match_catch_type::<R> as *const c_void,
        control::jit_check_safepoint_slow::<R> as *const c_void,
        control::jit_stack_overflow::<R> as *const c_void,
        control::jit_fatal_pending::<R> as *const c_void,
        // arith (19..44)
        arith::jit_add::<R> as *const c_void,
        arith::jit_sub::<R> as *const c_void,
        arith::jit_mul::<R> as *const c_void,
        arith::jit_div::<R> as *const c_void,
        arith::jit_rem::<R> as *const c_void,
        arith::jit_eq::<R> as *const c_void,
        arith::jit_ne::<R> as *const c_void,
        arith::jit_lt::<R> as *const c_void,
        arith::jit_le::<R> as *const c_void,
        arith::jit_gt::<R> as *const c_void,
        arith::jit_ge::<R> as *const c_void,
        arith::jit_and::<R> as *const c_void,
        arith::jit_or::<R> as *const c_void,
        arith::jit_not::<R> as *const c_void,
        arith::jit_neg::<R> as *const c_void,
        arith::jit_bit_and::<R> as *const c_void,
        arith::jit_bit_or::<R> as *const c_void,
        arith::jit_bit_xor::<R> as *const c_void,
        arith::jit_bit_not::<R> as *const c_void,
        arith::jit_shl::<R> as *const c_void,
        arith::jit_shr::<R> as *const c_void,
        arith::jit_eq_str::<R> as *const c_void,
        arith::jit_str_index_of as *const c_void,
        arith::jit_add_str::<R> as *const c_void,
        arith::jit_add_str_u64::<R> as *const c_void,
        // call (44..53)
        call::jit_call::<R> as *const c_void,
        call::jit_call_append::<R> as *const c_void,
        call::jit_call_direct::<R> as *const c_void,
        call::jit_call_mta::<R> as *const c_void,
        call::jit_direct_call_post_cold::<R> as *const c_void,
        null_locals_fn,
        services.dispatch.exec_builtin_frame as *const c_void,
        call::jit_capture_direct_suspend::<R> as *const c_void,
        call::jit_native_module::<R> as *const c_void,
        // array (53..62)
        services.array.array_new_frame as *const c_void,
        services.array.array_new_zeroed_fast as *const c_void,
        services.array.str_from_utf8_fast as *const c_void,
        array::jit_array_new_lit::<R> as *const c_void,
        services.array.array_get_frame as *const c_void,
        services.array.packed_data_frame as *const c_void,
        services.array.ref_data_frame as *const c_void,
        services.array.array_set_frame as *const c_void,
        array::jit_array_len::<R> as *const c_void,
        // object (62..81)
        services.object.obj_new_frame as *const c_void,
        services.object.obj_new_ctorless_fast as *const c_void,
        services.object.obj_new_plain_alloc_fast as *const c_void,
        vcall_ic::jit_obj_new_direct::<R> as *const c_void,
        object::jit_typeof::<R> as *const c_void,
        object::jit_default_of::<R> as *const c_void,
        object::jit_method_type_arg::<R> as *const c_void,
        object::jit_load_method_witness::<R> as *const c_void,
        struct_ops::jit_method_struct_alloc::<R> as *const c_void,
        object::jit_method_default::<R> as *const c_void,
        object::jit_convert::<R> as *const c_void,
        object_field::jit_field_get::<R> as *const c_void,
        object_field::jit_field_set::<R> as *const c_void,
        object::jit_is_instance::<R> as *const c_void,
        object::jit_is_instance_ic::<R> as *const c_void,
        object::jit_as_cast_checked::<R> as *const c_void,
        object::jit_as_cast_ic::<R> as *const c_void,
        object::jit_static_get::<R> as *const c_void,
        object::jit_static_set::<R> as *const c_void,
        // vcall (81..85)
        vcall_ic::jit_vcall::<R> as *const c_void,
        vcall_ic::jit_vcall_leaf::<R> as *const c_void,
        vcall_ic::jit_vcall_direct::<R> as *const c_void,
        services.dispatch.vcall_mta_frame as *const c_void,
        // closure (85..88)
        closure::jit_load_fn::<R> as *const c_void,
        closure::jit_mk_clos::<R> as *const c_void,
        closure::jit_call_indirect::<R> as *const c_void,
        // struct & ref/pin (88..103)
        services.structs.struct_alloc_frame as *const c_void,
        services.structs.struct_alloc_cached_frame as *const c_void,
        services.structs.struct_copy_frame as *const c_void,
        struct_ops::jit_struct_copy_dynamic::<R> as *const c_void,
        struct_ops::jit_struct_field_get_prim::<R> as *const c_void,
        services.structs.struct_field_get_cached_frame as *const c_void,
        services.structs.struct_field_get_scalar_frame as *const c_void,
        struct_ops::jit_struct_field_set_prim::<R> as *const c_void,
        services.structs.struct_field_set_cached_frame as *const c_void,
        services.structs.struct_field_set_scalar_frame as *const c_void,
        struct_ops::jit_load_local_addr::<R> as *const c_void,
        struct_ops::jit_load_elem_addr::<R> as *const c_void,
        struct_ops::jit_load_field_addr::<R> as *const c_void,
        struct_ops::jit_pin_ptr::<R> as *const c_void,
        struct_ops::jit_unpin_ptr::<R> as *const c_void,
    ]
}

/// Build the named [`HelperSymbol`] table for Cranelift `JITBuilder` direct binding.
pub fn helper_symbols<R: NativeEngineRuntime>(services: &ServiceBundle) -> Vec<HelperSymbol> {
    let addrs = helper_table::<R>(services);
    HELPER_NAMES
        .iter()
        .copied()
        .zip(addrs)
        .map(|(name, addr)| HelperSymbol::new(name, addr))
        .collect()
}
