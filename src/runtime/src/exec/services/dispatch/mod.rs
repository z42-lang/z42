//! Core implementation of [`z42_rs::engine::services::DispatchService`].

mod call;
mod lower;
mod native;
mod tier;
mod vcall;

#[cfg(test)]
pub(crate) use vcall::vcall_slow_hits;

use z42_abi::component::{ApiHeader, ComponentInterface};
use z42_rs::engine::services::DispatchService;

use call::{
    bind_callee, call_forward, call_forward_unary, decode_indirect, run_call_barriers,
    try_direct_field_read, try_indirect_boxed,
};
use lower::{
    drop_lowered_ir, fn_by_id, fn_id_by_name, fn_id_of_func, lower_for_jit, notify_compiled,
    object_tostring_fn_id, prepare_function, prepare_jit_unit,
};
use native::{call_native, call_native_vtable, exec_builtin_frame, pin_op};
use tier::{invoke_baseline, invoke_cold_call, tier_osr_threshold, try_tier_invoke, try_tier_osr};
use vcall::{vcall_frame, vcall_interp, vcall_mta_frame};

pub(super) static SERVICE: DispatchService = DispatchService {
    header: ApiHeader::of::<DispatchService>(DispatchService::VERSION),
    fn_by_id,
    fn_id_of_func,
    fn_id_by_name,
    object_tostring_fn_id,
    prepare_jit_unit,
    lower_for_jit,
    drop_lowered_ir,
    prepare_function,
    bind_callee,
    run_call_barriers,
    call_forward,
    call_forward_unary,
    try_direct_field_read,
    vcall_frame,
    vcall_mta_frame,
    vcall_interp,
    decode_indirect,
    try_indirect_boxed,
    exec_builtin_frame,
    call_native,
    call_native_vtable,
    pin_op,
    tier_osr_threshold,
    try_tier_invoke,
    try_tier_osr,
    invoke_baseline,
    invoke_cold_call,
    notify_compiled,
};
