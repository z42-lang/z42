//! Function lookup, IR lowering, and JIT compilation unit preparation callbacks.

use core::ffi::c_void;
use std::sync::atomic::AtomicU32;

use z42_abi::component::ComponentStatus;
use z42_rs::engine::ir::IrFunction;
use z42_rs::engine::services::{AbiJitFuncInfo, AbiLoweredIr};
use z42_abi::types::{AbiStr, AbiValue, FuncHandle, ModuleHandle, ThreadHandle};

use crate::exec::ir_lower::lookup::{fn_of, id_of_func, CompileLookup};
use crate::metadata::Function;
use crate::object::tokens::UNRESOLVED;
use crate::object::Value;

use crate::exec::services::{abi_str, abi_to_val, module_ref, vm_ref};

pub(super) unsafe extern "C" fn fn_by_id(
    thread: ThreadHandle,
    module: ModuleHandle,
    fn_id: u32,
    out_func: *mut FuncHandle,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_func) = (unsafe { out_func.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    match fn_of(ctx, module, fn_id as usize) {
        Some(f) => {
            *out_func = (f as *const Function).cast::<c_void>();
            ComponentStatus::OK
        }
        None => {
            *out_func = core::ptr::null();
            ComponentStatus::UNAVAILABLE
        }
    }
}

pub(super) unsafe extern "C" fn fn_id_of_func(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    out_fn_id: *mut u32,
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
    let Some(out_fn_id) = (unsafe { out_fn_id.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    match id_of_func(ctx, module, func) {
        Some(id) => {
            *out_fn_id = id as u32;
            ComponentStatus::OK
        }
        None => {
            *out_fn_id = UNRESOLVED;
            ComponentStatus::UNAVAILABLE
        }
    }
}

pub(super) unsafe extern "C" fn fn_id_by_name(
    thread: ThreadHandle,
    module: ModuleHandle,
    name: AbiStr,
    out_fn_id: *mut u32,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_fn_id) = (unsafe { out_fn_id.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(name_str) = (unsafe { abi_str(name) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    match crate::exec::ops::call::callback_id(ctx, module, name_str) {
        Some(id) => {
            *out_fn_id = id as u32;
            ComponentStatus::OK
        }
        None => {
            *out_fn_id = UNRESOLVED;
            ComponentStatus::UNAVAILABLE
        }
    }
}

pub(super) unsafe extern "C" fn object_tostring_fn_id(
    thread: ThreadHandle,
    module: ModuleHandle,
    obj: AbiValue,
    out_fn_id: *mut u32,
) -> ComponentStatus {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(module) = (unsafe { module_ref(module) }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let Some(out_fn_id) = (unsafe { out_fn_id.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let val = abi_to_val(obj);
    if let Value::Object(rc) = val {
        let type_desc = rc.clone_type_desc();
        if let Some(&slot) = type_desc.vtable_index.get("ToString") {
            let func_name = &type_desc.vtable[slot].1;
            if let Some(id) = crate::exec::ops::call::callback_id(ctx, module, func_name.as_str()) {
                *out_fn_id = id as u32;
                return ComponentStatus::OK;
            }
        }
    }
    *out_fn_id = UNRESOLVED;
    ComponentStatus::UNAVAILABLE
}

pub(super) unsafe extern "C" fn prepare_jit_unit(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    out_info: *mut AbiJitFuncInfo,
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
    let Some(out_info) = (unsafe { out_info.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    if func.resolved.get().is_none() {
        crate::metadata::resolve::resolve_function_tokens(func, module, &ctx.resolve_services());
    }
    if crate::exec::ir_lower::unsupported::jit_unsupported_reason(func).is_some() {
        return ComponentStatus::UNAVAILABLE;
    }
    let forward = crate::exec::forward::forward_of(ctx, module, func).unwrap_or(UNRESOLVED);
    let has_direct_field_reader = crate::exec::forward::direct_reader_site(func).is_some();
    let max_reg = (func.body().reg_file_len() as usize).saturating_sub(1) as u32;
    *out_info = AbiJitFuncInfo {
        max_reg,
        param_count: func.param_count as u32,
        forward_token: forward,
        has_direct_field_reader: u8::from(has_direct_field_reader),
        _pad: [0; 3],
        call_init_ready_ptr: (&func.call_init_ready as *const AtomicU32).cast::<c_void>(),
        barrier_epoch_ptr: ctx.core().runtime().cctors.barrier_epoch_ptr().cast::<c_void>(),
    };
    ComponentStatus::OK
}

pub(super) unsafe extern "C" fn lower_for_jit(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    out_lowered: *mut AbiLoweredIr,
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
    let Some(out_lowered) = (unsafe { out_lowered.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    #[cfg(test)]
    {
        let (calls, drops) = super::super::JIT_IR_COUNTS.get();
        super::super::JIT_IR_COUNTS.set((calls + 1, drops));
    }
    let max_r = (func.body().reg_file_len() as usize).saturating_sub(1);
    let core_id = ctx.core().id();
    // Reuse an already-cached baseline `IrFunction` if the interpreter ran this function
    // before tier-up; do NOT populate `lowered_ir` for JIT-only functions so their lowering
    // buffer stays transient and is freed immediately by `drop_lowered_ir`.
    if let Some(cached) = func.lowered_ir.get() {
        if cached.is_reusable_for_jit(core_id) {
            let mut ir = unsafe { *cached.ir_ptr() };
            ir.max_reg = max_r as u32;
            *out_lowered = AbiLoweredIr {
                handle: core::ptr::null_mut(),
                ir,
            };
            return ComponentStatus::OK;
        }
    }
    let lookup = CompileLookup { vm: ctx, module };
    match crate::exec::ir_lower::lower_function(func, max_r, &lookup) {
        Ok(lowered) => {
            let boxed = Box::new(lowered);
            let ir = boxed.as_ir();
            *out_lowered = AbiLoweredIr {
                handle: Box::into_raw(boxed).cast::<c_void>(),
                ir,
            };
            ComponentStatus::OK
        }
        Err(_) => ComponentStatus::UNAVAILABLE,
    }
}

pub(super) unsafe extern "C" fn drop_lowered_ir(handle: *mut c_void) {
    if !handle.is_null() {
        #[cfg(test)]
        {
            let (calls, drops) = super::super::JIT_IR_COUNTS.get();
            super::super::JIT_IR_COUNTS.set((calls, drops + 1));
        }
        // SAFETY: produced by `lower_for_jit` via `Box::into_raw(Box<LoweredFunction>)`.
        unsafe {
            drop(Box::from_raw(
                handle.cast::<crate::exec::ir_lower::LoweredFunction>(),
            ))
        };
    }
}

pub(super) unsafe extern "C" fn notify_compiled(thread: ThreadHandle, func: FuncHandle) {
    let Some(ctx) = (unsafe { vm_ref(thread) }) else {
        return;
    };
    let Some(func) = (unsafe { func.cast::<Function>().as_ref() }) else {
        return;
    };
    #[cfg(feature = "debugger-hooks")]
    if ctx.core().exec().debugger.get().is_some() {
        return;
    }
    let core_id = ctx.core().id();
    let func_addr = func as *const Function as usize;
    let ir_id = match func.lowered_ir.get() {
        Some(cached) if cached.owner_core_id() == core_id => Some(cached.ir_id()),
        Some(_) => ctx.core().runtime().shared_ir_id(func_addr),
        None => None,
    };
    let Some(ir_id) = ir_id else {
        return;
    };
    if func.has_async_suspend() {
        return;
    }
    let exec = ctx.core().exec();
    if let Some(plans) = ctx.exec().active_private_plans().filter(|p| p.owns_function(func)) {
        exec.enqueue_private_reclaim(&plans, func_addr, ir_id);
    } else {
        exec.enqueue_plan_reclaim(func_addr, ir_id);
    }
}

pub(super) unsafe extern "C" fn prepare_function(
    thread: ThreadHandle,
    module: ModuleHandle,
    func: FuncHandle,
    out_ir: *mut *const IrFunction,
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
    let Some(out_ir) = (unsafe { out_ir.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    let core_id = ctx.core().id();
    let cached = func
        .lowered_ir
        .get_or_init(|| crate::exec::ir_lower::lower_function_for_interp(ctx, module, func));
    if cached.owner_core_id() == core_id {
        *out_ir = cached.ir_ptr();
        return ComponentStatus::OK;
    }
    *out_ir = ctx.core().runtime().get_or_insert_shared_ir(
        func as *const Function as usize,
        || crate::exec::ir_lower::lower_function_for_interp(ctx, module, func),
    );
    ComponentStatus::OK
}

