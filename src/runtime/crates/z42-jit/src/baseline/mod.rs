//! Single-pass Tier 0 baseline JIT compiler and reclaimable executable code pool.
//!
//! Tier 0 compiles eligible IR functions directly to native machine code in a single
//! linear pass without invoking Cranelift, eliminating first-touch compilation latency
//! for cold/warm functions while keeping every function running as native code.
//! When a Tier 0 function becomes hot and upgrades to Tier 2 (Cranelift `opt_level = "speed"`),
//! its [`Tier0CodeHandle`] is released back to [`Tier0CodePool`] so retired Tier 0 slabs
//! are unmapped as soon as no active Tier 0 execution remains.

#[cfg(not(target_os = "ios"))]
pub(crate) mod pool;

// The iOS simulator uses Cranelift exclusively. Keep the shared execution
// interface without importing code_slab or permitting a Tier 0 allocation.
#[cfg(all(target_os = "ios", target_abi = "sim"))]
mod pool {
    #[derive(Debug)]
    pub(crate) enum Tier0CodeHandle {}
    pub(crate) struct Tier0CodePool;
    pub(crate) struct Tier0ExecGuard<'a>(std::marker::PhantomData<&'a Tier0CodePool>);

    #[cfg(feature = "test-hooks")]
    pub(crate) struct Tier0PoolStats {
        pub(crate) reclaimed_slabs: usize,
    }

    impl Tier0CodePool {
        pub(crate) fn new() -> Self {
            Self
        }

        pub(crate) fn enter_exec(&self) -> Tier0ExecGuard<'_> {
            Tier0ExecGuard(std::marker::PhantomData)
        }

        pub(crate) fn release(&self, handle: Tier0CodeHandle) {
            match handle {}
        }

        #[cfg(feature = "test-hooks")]
        pub(crate) fn stats(&self) -> Tier0PoolStats {
            Tier0PoolStats { reclaimed_slabs: 0 }
        }
    }
}

#[cfg(all(
    target_arch = "x86_64",
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        target_os = "windows"
    )
))]
mod x86_64_asm;
#[cfg(all(
    target_arch = "x86_64",
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        target_os = "windows"
    )
))]
mod x86_64_emit;
#[cfg(all(
    target_arch = "x86_64",
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        target_os = "windows"
    )
))]
mod x86_64_helpers;

#[cfg(any(
    all(
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos", target_os = "android")
    ),
    test
))]
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
mod aarch64_asm;
#[cfg(any(
    all(
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos", target_os = "android")
    ),
    test
))]
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
mod aarch64_emit;
#[cfg(any(
    all(
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos", target_os = "android")
    ),
    test
))]
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
mod aarch64_helpers;

#[cfg(all(
    test,
    any(
        all(
            target_arch = "x86_64",
            any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                target_os = "windows"
            )
        ),
        all(
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos", target_os = "android")
        )
    )
))]
mod baseline_tests;

pub(crate) use pool::{Tier0CodeHandle, Tier0CodePool, Tier0ExecGuard};

use z42_rs::engine::ir::{IrAuxSite, IrFunction, IrInsn};
use z42_rs::engine::layout::VmLayout;

use crate::helpers;
use crate::runtime::services::ServiceBundle;

/// Direct `extern "C"` helper function addresses resolved once from [`ServiceBundle`]
/// and `crate::helpers` for single-pass Tier 0 code emission.
#[cfg_attr(
    not(any(
        all(
            target_arch = "x86_64",
            any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                target_os = "windows"
            )
        ),
        all(
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos", target_os = "android")
        )
    )),
    allow(dead_code)
)]
#[derive(Clone, Copy)]
pub(crate) struct BaselineHelpers {
    pub const_str: usize,
    pub str_concat: usize,
    pub to_str: usize,
    pub get_bool: usize,
    pub throw: usize,
    pub install_catch: usize,
    pub install_local_catch: usize,
    pub match_catch_type: usize,
    pub fatal_pending: usize,
    pub check_safepoint_slow: usize,
    pub stack_overflow: usize,
    pub null_locals: usize,
    pub capture_direct_suspend: usize,
    // arith / compare
    pub add: usize,
    pub sub: usize,
    pub mul: usize,
    pub div: usize,
    pub rem: usize,
    pub eq: usize,
    pub ne: usize,
    pub lt: usize,
    pub le: usize,
    pub gt: usize,
    pub ge: usize,
    pub and: usize,
    pub or: usize,
    pub not: usize,
    pub neg: usize,
    pub bit_and: usize,
    pub bit_or: usize,
    pub bit_xor: usize,
    pub bit_not: usize,
    pub shl: usize,
    pub shr: usize,
    pub convert: usize,
    // calls / closures
    pub call: usize,
    pub call_mta: usize,
    pub builtin: usize,
    pub native_module: usize,
    pub load_fn: usize,
    pub mk_clos: usize,
    pub call_indirect: usize,
    // arrays
    pub array_new: usize,
    pub array_new_lit: usize,
    pub array_get: usize,
    pub array_set: usize,
    pub array_len: usize,
    // objects / fields / vcall / statics
    pub obj_new: usize,
    pub typeof_op: usize,
    pub field_get: usize,
    pub field_set: usize,
    pub vcall: usize,
    pub vcall_mta: usize,
    pub is_instance: usize,
    pub as_cast: usize,
    pub static_get: usize,
    pub static_set: usize,
    // structs / generics / pointers
    pub struct_alloc: usize,
    pub struct_copy: usize,
    pub struct_copy_dynamic: usize,
    pub struct_field_get_prim: usize,
    pub struct_field_set_prim: usize,
    pub default_of: usize,
    pub method_type_arg: usize,
    pub load_method_witness: usize,
    pub method_struct_alloc: usize,
    pub method_default: usize,
    pub load_local_addr: usize,
    pub load_elem_addr: usize,
    pub load_field_addr: usize,
    pub pin_ptr: usize,
    pub unpin_ptr: usize,
}

impl BaselineHelpers {
    pub(crate) fn from_services(services: &ServiceBundle) -> Self {
        #[cfg(target_arch = "x86_64")]
        let null_locals = if std::is_x86_feature_detected!("avx2") {
            helpers::call::jit_null_locals_avx2 as *const () as usize
        } else {
            helpers::call::jit_null_locals as *const () as usize
        };
        #[cfg(not(target_arch = "x86_64"))]
        let null_locals = helpers::call::jit_null_locals as *const () as usize;

        Self {
            const_str: helpers::value::jit_const_str as *const () as usize,
            str_concat: helpers::value::jit_str_concat as *const () as usize,
            to_str: helpers::value::jit_to_str as *const () as usize,
            get_bool: helpers::value::jit_get_bool as *const () as usize,
            throw: helpers::control::jit_throw as *const () as usize,
            install_catch: helpers::control::jit_install_catch as *const () as usize,
            install_local_catch: helpers::control::jit_install_local_catch as *const () as usize,
            match_catch_type: helpers::control::jit_match_catch_type as *const () as usize,
            fatal_pending: helpers::control::jit_fatal_pending as *const () as usize,
            check_safepoint_slow: helpers::control::jit_check_safepoint_slow as *const () as usize,
            stack_overflow: helpers::control::jit_stack_overflow as *const () as usize,
            null_locals,
            capture_direct_suspend: helpers::call::jit_capture_direct_suspend as *const () as usize,
            add: helpers::arith::jit_add as *const () as usize,
            sub: helpers::arith::jit_sub as *const () as usize,
            mul: helpers::arith::jit_mul as *const () as usize,
            div: helpers::arith::jit_div as *const () as usize,
            rem: helpers::arith::jit_rem as *const () as usize,
            eq: helpers::arith::jit_eq as *const () as usize,
            ne: helpers::arith::jit_ne as *const () as usize,
            lt: helpers::arith::jit_lt as *const () as usize,
            le: helpers::arith::jit_le as *const () as usize,
            gt: helpers::arith::jit_gt as *const () as usize,
            ge: helpers::arith::jit_ge as *const () as usize,
            and: helpers::arith::jit_and as *const () as usize,
            or: helpers::arith::jit_or as *const () as usize,
            not: helpers::arith::jit_not as *const () as usize,
            neg: helpers::arith::jit_neg as *const () as usize,
            bit_and: helpers::arith::jit_bit_and as *const () as usize,
            bit_or: helpers::arith::jit_bit_or as *const () as usize,
            bit_xor: helpers::arith::jit_bit_xor as *const () as usize,
            bit_not: helpers::arith::jit_bit_not as *const () as usize,
            shl: helpers::arith::jit_shl as *const () as usize,
            shr: helpers::arith::jit_shr as *const () as usize,
            convert: helpers::object::jit_convert as *const () as usize,
            call: helpers::call::jit_call as *const () as usize,
            call_mta: helpers::call::jit_call_mta as *const () as usize,
            builtin: services.dispatch.exec_builtin_frame as *const () as usize,
            native_module: helpers::call::jit_native_module as *const () as usize,
            load_fn: helpers::closure::jit_load_fn as *const () as usize,
            mk_clos: helpers::closure::jit_mk_clos as *const () as usize,
            call_indirect: helpers::closure::jit_call_indirect as *const () as usize,
            array_new: services.array.array_new_frame as *const () as usize,
            array_new_lit: helpers::array::jit_array_new_lit as *const () as usize,
            array_get: services.array.array_get_frame as *const () as usize,
            array_set: services.array.array_set_frame as *const () as usize,
            array_len: helpers::array::jit_array_len as *const () as usize,
            obj_new: services.object.obj_new_frame as *const () as usize,
            typeof_op: helpers::object::jit_typeof as *const () as usize,
            field_get: helpers::object_field::jit_field_get as *const () as usize,
            field_set: helpers::object_field::jit_field_set as *const () as usize,
            vcall: helpers::vcall_ic::jit_vcall as *const () as usize,
            vcall_mta: services.dispatch.vcall_mta_frame as *const () as usize,
            is_instance: helpers::object::jit_is_instance as *const () as usize,
            as_cast: helpers::object::jit_as_cast_checked as *const () as usize,
            static_get: helpers::object::jit_static_get as *const () as usize,
            static_set: helpers::object::jit_static_set as *const () as usize,
            struct_alloc: services.structs.struct_alloc_frame as *const () as usize,
            struct_copy: services.structs.struct_copy_frame as *const () as usize,
            struct_copy_dynamic: helpers::struct_ops::jit_struct_copy_dynamic as *const () as usize,
            struct_field_get_prim: helpers::struct_ops::jit_struct_field_get_prim as *const ()
                as usize,
            struct_field_set_prim: helpers::struct_ops::jit_struct_field_set_prim as *const ()
                as usize,
            default_of: helpers::object::jit_default_of as *const () as usize,
            method_type_arg: helpers::object::jit_method_type_arg as *const () as usize,
            load_method_witness: helpers::object::jit_load_method_witness as *const () as usize,
            method_struct_alloc: helpers::struct_ops::jit_method_struct_alloc as *const () as usize,
            method_default: helpers::object::jit_method_default as *const () as usize,
            load_local_addr: helpers::struct_ops::jit_load_local_addr as *const () as usize,
            load_elem_addr: helpers::struct_ops::jit_load_elem_addr as *const () as usize,
            load_field_addr: helpers::struct_ops::jit_load_field_addr as *const () as usize,
            pin_ptr: helpers::struct_ops::jit_pin_ptr as *const () as usize,
            unpin_ptr: helpers::struct_ops::jit_unpin_ptr as *const () as usize,
        }
    }
}

/// Returns `true` when `func` is eligible for single-pass Tier 0 baseline emission.
///
/// Handles regular functions including `try`/`catch`/`finally` exception tables.
/// Functions with legacy async-suspend builtins, `IrType::U64`, or `CallNativeVtable`
/// fall back to Cranelift.
#[cfg_attr(
    not(any(
        all(
            target_arch = "x86_64",
            any(
                target_os = "linux",
                target_os = "macos",
                target_os = "android",
                target_os = "windows"
            )
        ),
        all(
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos", target_os = "android")
        )
    )),
    allow(dead_code)
)]
pub(crate) fn is_tier0_eligible(func: &IrFunction) -> bool {
    // SAFETY: slices live inside Core's immutable `IrFunction` arena for this call.
    let blocks = unsafe { func.blocks() };
    if blocks.is_empty() {
        return false;
    }
    // `IrType::U64` shares `value_tag::I64` at runtime and relies on static signedness
    // in div/rem/shr/cmp/to_str; route U64-bearing functions through Cranelift.
    let reg_types = unsafe { func.reg_types() };
    if reg_types.contains(&z42_rs::engine::ir::IrType::U64) {
        return false;
    }
    let insns = unsafe { func.insns() };
    let aux_sites = unsafe { func.aux_sites() };
    for insn in insns {
        match *insn {
            IrInsn::CallNativeVtable { .. } => return false,
            IrInsn::Builtin { site, .. } => {
                if let Some(IrAuxSite::Builtin { name, .. }) = aux_sites.get(site as usize) {
                    let s = unsafe { name.as_str() };
                    if s == "__async_suspend" || s == "__sync_await" || s == "__await_task" {
                        return false;
                    }
                }
            }
            _ => {}
        }
    }
    true
}

/// Compile `func` via the single-pass Tier 0 baseline emitter into `pool`.
///
/// Returns `Ok(Some((rx_ptr, handle)))` on success, `Ok(None)` when `func` is ineligible
/// or the host target has no Tier 0 backend yet (caller falls back to Cranelift).
#[cfg(all(
    target_arch = "x86_64",
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        target_os = "windows"
    )
))]
pub(crate) fn compile_tier0(
    pool: &Tier0CodePool,
    func: &IrFunction,
    layout: &VmLayout,
    helpers: &BaselineHelpers,
) -> Result<Option<(*const u8, Tier0CodeHandle)>, String> {
    if !is_tier0_eligible(func) {
        return Ok(None);
    }
    let code = x86_64_emit::emit_function(func, layout, helpers)?;
    Ok(pool.emit_raw(&code))
}

#[cfg(all(
    target_arch = "aarch64",
    any(target_os = "linux", target_os = "macos", target_os = "android")
))]
pub(crate) fn compile_tier0(
    pool: &Tier0CodePool,
    func: &IrFunction,
    layout: &VmLayout,
    helpers: &BaselineHelpers,
) -> Result<Option<(*const u8, Tier0CodeHandle)>, String> {
    if !is_tier0_eligible(func) {
        return Ok(None);
    }
    let code = aarch64_emit::emit_function(func, layout, helpers)?;
    Ok(pool.emit_raw(&code))
}

#[cfg(not(any(
    all(
        target_arch = "x86_64",
        any(
            target_os = "linux",
            target_os = "macos",
            target_os = "android",
            target_os = "windows"
        )
    ),
    all(
        target_arch = "aarch64",
        any(target_os = "linux", target_os = "macos", target_os = "android")
    )
)))]
pub(crate) fn compile_tier0(
    _pool: &Tier0CodePool,
    _func: &IrFunction,
    _layout: &VmLayout,
    _helpers: &BaselineHelpers,
) -> Result<Option<(*const u8, Tier0CodeHandle)>, String> {
    Ok(None)
}
