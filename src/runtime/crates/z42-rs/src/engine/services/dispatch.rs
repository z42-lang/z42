//! Core-side IR lowering, call/vcall resolution, barriers, builtins, native FFI, and tier service table.

use core::ffi::c_void;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus, InterfaceId};
use crate::engine::ir::IrFunction;
use crate::engine::layout::NativeFrame;
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ModuleHandle,
    ThreadHandle,
};

/// Tagged sub-operations for native FFI pinning under [`DispatchService::pin_op`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinOpKind {
    PinPtr = 0,
    UnpinPtr = 1,
}

/// Pre-compile metadata returned by [`DispatchService::prepare_jit_unit`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiJitFuncInfo {
    pub max_reg: u32,
    pub param_count: u32,
    /// Folded `[Native]` builtin token (`UNRESOLVED` if not a forwarder).
    pub forward_token: u32,
    /// `1` if this function is eligible for direct scalar field-reader short-circuiting.
    pub has_direct_field_reader: u8,
    pub _pad: [u8; 3],
    /// Process-stable `*const AtomicU32` (`Function::call_init_ready`) for inline barrier skip.
    pub call_init_ready_ptr: *const c_void,
    /// Process-stable `*const AtomicU32` (`CctorRegistry::barrier_epoch`) for inline barrier skip.
    pub barrier_epoch_ptr: *const c_void,
}

/// Owned lowered IR returned by [`DispatchService::lower_for_jit`] and freed by
/// [`DispatchService::drop_lowered_ir`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiLoweredIr {
    pub handle: *mut c_void,
    pub ir: IrFunction,
}

/// Request descriptor for [`DispatchService::call_forward`], fitting the `extern "C"` call into 4 registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiCallForwardReq {
    pub wrapper_func: FuncHandle,
    pub forward_token: u32,
    pub has_this: u8,
    pub _pad: [u8; 3],
    pub this_val: AbiValue,
    pub regs_ptr: *const AbiValue,
    pub regs_len: usize,
    pub arg_indices_ptr: *const u32,
    pub arg_indices_len: usize,
}

/// Request descriptor for [`DispatchService::try_indirect_boxed`], fitting the `extern "C"` call into 5 registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiIndirectBoxedReq {
    pub fn_id: u32,
    pub has_env: u8,
    pub _pad: [u8; 3],
    pub caller_offset: u32,
    pub _pad2: u32,
    pub frame_id_ptr: *mut u32,
    pub env_val: AbiValue,
    pub regs_ptr: *const AbiValue,
    pub regs_len: usize,
    pub arg_indices_ptr: *const u32,
    pub arg_indices_len: usize,
}

/// Core-side function IR lowering/preparation, call/vcall resolution, barriers,
/// forwarder folding, builtins, native FFI, tier handoff, and baseline fallback.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DispatchService {
    pub header: ApiHeader,
    /// Lock-free lookup of `FuncHandle` by `FnId` relative to `module`. Returns `UNAVAILABLE` if none.
    pub fn_by_id: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        fn_id: u32,
        out_func: *mut FuncHandle,
    ) -> ComponentStatus,
    /// Lock-free lookup of `FnId` for `func` relative to `module` (`UNRESOLVED` if none).
    pub fn_id_of_func: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        out_fn_id: *mut u32,
    ) -> ComponentStatus,
    /// Cold name-based `FnId` lookup (may load the defining package).
    pub fn_id_by_name: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        name: AbiStr,
        out_fn_id: *mut u32,
    ) -> ComponentStatus,
    /// Resolve `obj`'s `ToString()` override `FnId` (`UNRESOLVED` if none or non-object).
    pub object_tostring_fn_id: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        obj: AbiValue,
        out_fn_id: *mut u32,
    ) -> ComponentStatus,
    /// Prepare `func` for JIT compilation outside the compiler lock: resolves tokens,
    /// checks unsupported opcodes (returns `UNAVAILABLE` when untranslatable), probes
    /// `[Native]` forwarder and barrier pointers.
    pub prepare_jit_unit: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        out_info: *mut AbiJitFuncInfo,
    ) -> ComponentStatus,
    /// Lower `func` with read-only compile-time linkage facts (called inside compiler lock;
    /// never loads packages or reaches safepoints). Free via `drop_lowered_ir`.
    pub lower_for_jit: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        out_lowered: *mut AbiLoweredIr,
    ) -> ComponentStatus,
    pub drop_lowered_ir: unsafe extern "C" fn(handle: *mut c_void),
    /// Lazily prepare and borrow Core's cached [`IrFunction`] for `func` (used by `z42-interp`).
    pub prepare_function: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        out_ir: *mut *const IrFunction,
    ) -> ComponentStatus,
    /// Bind a direct call site by name (checks arity, loads defining package, writes site IC).
    /// UNAVAILABLE with a non-null function denotes a foreign private plan.
    /// Pass it to invoke_cold_call with the caller module, never cache its id.
    pub bind_callee: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        name: AbiStr,
        argc: usize,
        ic_ptr: *const c_void,
        out_func: *mut FuncHandle,
        out_fn_id: *mut u32,
    ) -> ComponentStatus,
    /// Run module-init + cctor barriers (and optional ambiguity check) for `func`.
    /// Updates `Function::call_init_ready` when settled.
    pub run_call_barriers: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        check_ambiguity: u8,
    ) -> ComponentStatus,
    /// Execute a folded `[Native]` extern wrapper directly from caller registers.
    pub call_forward: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        req: *const AbiCallForwardReq,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Zero-spill fast path for 0-argument receiver `[Native]` forwarders
    /// (e.g. `GetHashCode()`, `ToString()`): all 6 arguments fit in registers.
    pub call_forward_unary: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        wrapper_func: FuncHandle,
        forward_token: u32,
        this_val: *const AbiValue,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Fast direct scalar field-reader check on a compiled direct call (`out_hit = 1` + `out_val`).
    pub try_direct_field_read: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        arg_indices_ptr: *const u32,
        arg_indices_len: usize,
        out_hit: *mut u8,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Direct-bind `VCall` on a [`NativeFrame`]: stamps caller PC, probes `VCallIc`,
    /// handles immediates / field-readers / `StructValueEq` inline, and invokes local methods
    /// via tiered optimizing engine or baseline fallback (`0` = ok, `1` = exception pending).
    pub vcall_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        req: *const AbiVCallReq,
    ) -> u8,
    /// Direct-bind generic `VCall` with method type arguments on a [`NativeFrame`].
    pub vcall_mta_frame: unsafe extern "C" fn(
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
    ) -> u8,
    /// Baseline-engine `VCall` resolver/dispatcher: handles field-reader cache, `VCallIc`,
    /// immediates, `StructValueEq`, `[Native]` forwarder fold, and optimizing-tier handoff
    /// in one call; returns `0` = done (`frame.regs[dst]` written, including when a callee
    /// suspended so the caller proceeds to `__async_suspend`), `1` = exception pending,
    /// `3` = invoke local baseline callee (`out_callee` + `out_this` set), `4` = fatal error.
    pub vcall_interp: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        module: ModuleHandle,
        req: *const AbiVCallReq,
        out_callee: *mut FuncHandle,
        out_this: *mut AbiValue,
    ) -> u8,
    /// Decode a `FuncRef` or `Closure` value for `CallIndirect`.
    pub decode_indirect: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        target: AbiValue,
        out_fn_id: *mut u32,
        out_has_env: *mut u8,
        out_env: *mut AbiValue,
    ) -> ComponentStatus,
    /// Handle indirect call targets that require boxed return / caller return slot / boxed argument coercion.
    /// Sets `out_handled = 1` and populates `out_outcome` if handled; `0` to proceed with normal indirect dispatch.
    pub try_indirect_boxed: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        req: *const AbiIndirectBoxedReq,
        out_handled: *mut u8,
        out_outcome: *mut AbiExecOutcome,
    ) -> ComponentStatus,
    /// Direct-bind Core builtin dispatch on a [`NativeFrame`] (`0` = ok, `1` = exception, `2` = suspend).
    pub exec_builtin_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        dst: u32,
        builtin_id: u32,
        name_ptr: *const u8,
        name_len: usize,
        args_ptr: *const u32,
        argc: usize,
    ) -> u8,
    /// Dispatch a native module function (`type_name.is_empty()`) or typed libffi C ABI call
    /// (`!type_name.is_empty()`) from caller registers.
    pub call_native: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        req: *const AbiCallNativeReq,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Report unimplemented `CallNativeVtable` opcode (sets fatal internal error).
    pub call_native_vtable: unsafe extern "C" fn(
        thread: ThreadHandle,
        vtable_slot: u32,
    ) -> ComponentStatus,
    /// Pin or unpin a managed `String` / `Array<u8>` view for native FFI.
    pub pin_op: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        op: PinOpKind,
        frame_id_ptr: *mut u32,
        val: AbiValue,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Return the installed optimizing tier's OSR threshold (`0` if no optimizing tier is active).
    pub tier_osr_threshold: unsafe extern "C" fn(thread: ThreadHandle) -> u32,
    /// Speculatively hand off a call from baseline to the installed optimizing tier (if any).
    pub try_tier_invoke: unsafe extern "C" fn(
        thread: ThreadHandle,
        target_kind: z42_abi::types::AbiTierTargetKind,
        site_id: usize,
        func: FuncHandle,
        args: *const AbiCallArgs,
        mta: AbiOpaqueSpan,
        out_outcome: *mut AbiExecOutcome,
    ) -> z42_abi::types::AbiTryStatus,
    /// Speculatively hand off a hot loop back-edge from baseline to the installed optimizing tier (OSR).
    pub try_tier_osr: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        loop_header: usize,
        state: *const z42_abi::types::AbiOsrState,
        out_outcome: *mut AbiExecOutcome,
    ) -> z42_abi::types::AbiTryStatus,
    /// Invoke a function directly on this VM's registered baseline engine.
    pub invoke_baseline: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        args: *const AbiCallArgs,
        mta: AbiOpaqueSpan,
        out_outcome: *mut AbiExecOutcome,
    ) -> ComponentStatus,
    /// Cold-call fallback: checks ambiguity (if `check_ambiguity != 0`), runs barriers (if `run_barriers != 0`),
    /// attempts cold `[Native]` wrapper folding, and falls back to `invoke_baseline`.
    pub invoke_cold_call: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        args: *const AbiCallArgs,
        mta: AbiOpaqueSpan,
        check_ambiguity: u8,
        run_barriers: u8,
        out_outcome: *mut AbiExecOutcome,
    ) -> ComponentStatus,
    /// Notify Core that a normal (non-OSR) optimizing compilation completed for `func`,
    /// scheduling deferred reclamation of baseline interpreter bytecode once no active
    /// interpreter frame references `func`.
    pub notify_compiled: unsafe extern "C" fn(thread: ThreadHandle, func: FuncHandle),
}

/// Request descriptor for [`DispatchService::vcall_frame`] and [`DispatchService::vcall_interp`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiVCallReq {
    pub dst: u32,
    pub obj: u32,
    pub caller_offset: u32,
    pub _pad: u32,
    pub method: AbiStr,
    pub args_ptr: *const u32,
    pub argc: usize,
    pub ic_ptr: *const c_void,
    pub mta: AbiOpaqueSpan,
}

/// Request descriptor for [`DispatchService::call_native`], fitting the `extern "C"` call into 4 registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiCallNativeReq {
    pub mod_name: AbiStr,
    pub type_name: AbiStr,
    pub symbol: AbiStr,
    pub regs_ptr: *const AbiValue,
    pub regs_len: usize,
    pub arg_indices_ptr: *const u32,
    pub arg_indices_len: usize,
}

unsafe impl ComponentInterface for DispatchService {
    const ID: InterfaceId = InterfaceId::from_ascii(b"z42.svc.disp.v1");
    const VERSION: u32 = 6;
}

