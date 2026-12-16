//! Domain-scoped Core → Component C ABI service tables (`*Service`).
//!
//! Instead of exposing a single monolithic runtime callback table, Core provides
//! small, independently versioned domain service tables queried once during
//! `create_vm` via [`crate::component::ServiceLocator::get_service`]:
//!
//! - [`VmInfoService`] — VM identity (available to all components)
//! - [`FrameService`] — register pool, frame stack, safepoints, exceptions, telemetry, debugger probe
//! - [`ObjectService`] — strings, heap objects, fields, static fields, type checks/casts, closures
//! - [`ArrayService`] — array allocation, element access, length, raw data fast-path pointer
//! - [`StructService`] — value-type struct arena ops, boxing, `ref`/`out`/`in` lvalue ops
//! - [`DispatchService`] — IR lowering, function/vcall resolution, barriers, forwarders, builtins, native FFI, baseline fallback
//! - [`CodegenService`] — [`VmLayout`] descriptor for inline fast paths and native codegen
//!
//! Execution services are stateless `'static` vtables on Core: every call passes
//! the mutator's [`ThreadHandle`] (`*const VmContext`) explicitly, avoiding any
//! per-VM allocation or reference cycle.

use core::ffi::c_void;

use crate::component::{ApiHeader, ComponentInterface, ComponentStatus, InterfaceId};
use crate::ir::IrFunction;
use crate::layout::{HelperSymbolSpan, NativeFrame, VmLayout};
use crate::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiStr, AbiU16Span, AbiValue, FuncHandle,
    ModuleHandle, ThreadHandle, VmHandle,
};

// ── 1. VmInfoService (available to every component) ─────────────────────────

/// Core-owned, immutable VM identity service.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VmInfoService {
    pub header: ApiHeader,
    pub vm_id: unsafe extern "C" fn(vm: VmHandle, out_id: *mut u64) -> ComponentStatus,
}
unsafe impl ComponentInterface for VmInfoService {
    const ID: InterfaceId = InterfaceId::new(1);
    const VERSION: u32 = 1;
}

// ── 2. FrameService ─────────────────────────────────────────────────────────

/// Raw register buffer borrowed from a thread's `RegPool` (or engine-local pool).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiRegBuffer {
    pub ptr: *mut AbiValue,
    pub len: usize,
    pub cap: usize,
}

impl AbiRegBuffer {
    pub const EMPTY: Self = Self {
        ptr: core::ptr::null_mut(),
        len: 0,
        cap: 0,
    };
}

/// Core-side frame activation, register pool, safepoint, exception, telemetry,
/// and debugger probe primitives.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FrameService {
    pub header: ApiHeader,
    /// Acquire a register buffer of `min_len` slots initialized with `args` (rest `Null`).
    pub prepare_regs: unsafe extern "C" fn(
        thread: ThreadHandle,
        min_len: usize,
        args: *const AbiCallArgs,
        out_buf: *mut AbiRegBuffer,
    ) -> ComponentStatus,
    /// Return a register buffer to the thread's pool after popping its frame.
    pub recycle_regs: unsafe extern "C" fn(thread: ThreadHandle, buf: AbiRegBuffer),
    /// Enrol an active frame as GC root + stack-trace row.
    /// `regs_buf` must remain pinned at its address until the paired `pop_frame`.
    pub push_frame: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        regs_buf: *const AbiRegBuffer,
    ) -> ComponentStatus,
    /// Remove the innermost frame from the GC root stack and truncate frame arenas.
    pub pop_frame: unsafe extern "C" fn(thread: ThreadHandle),
    /// Stamp the innermost frame's packed code offset (`block << 16 | instr`).
    pub set_top_frame_pc: unsafe extern "C" fn(thread: ThreadHandle, pc: u32),
    /// Allocate the next non-zero frame arena staleness-guard id on this thread.
    pub next_frame_id: unsafe extern "C" fn(thread: ThreadHandle) -> u32,
    /// Poll safepoint slow path (when inline `safepoint_skip` reaches 0).
    pub check_safepoint_slow: unsafe extern "C" fn(thread: ThreadHandle),
    /// Record fatal native stack overflow and install the error message on this thread.
    pub report_stack_overflow: unsafe extern "C" fn(thread: ThreadHandle),
    /// Record a fatal internal VM error message and set pending exception string.
    pub report_internal_error: unsafe extern "C" fn(thread: ThreadHandle, msg: AbiStr),
    /// Record an illegal async suspension in a non-suspendable context (`context` e.g. `"constructor"`).
    pub reject_suspension: unsafe extern "C" fn(thread: ThreadHandle, context: AbiStr),
    /// Raise a managed `DivideByZeroException` into this thread's pending exception slot.
    pub raise_divide_by_zero: unsafe extern "C" fn(thread: ThreadHandle, module: ModuleHandle, is_rem: u8),
    /// Return `1` if the active top frame's static IR register type for `reg` is `U64`, `0` otherwise.
    pub top_frame_reg_is_u64: unsafe extern "C" fn(thread: ThreadHandle, reg: u32) -> u8,
    /// Return `1` if a fatal VM error is pending on this thread, `0` otherwise.
    pub is_fatal: unsafe extern "C" fn(thread: ThreadHandle) -> u8,
    /// Store a pending managed exception on this thread.
    pub set_exception: unsafe extern "C" fn(thread: ThreadHandle, exc: AbiValue),
    /// Take the pending managed exception (`1` + writes `out_exc`, or `0` if none).
    pub take_exception:
        unsafe extern "C" fn(thread: ThreadHandle, out_exc: *mut AbiValue) -> u8,
    /// Record a managed throw at `throw_offset` (stack trace capture) and store pending exception.
    pub record_throw: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        exc: AbiValue,
        throw_offset: u32,
    ),
    /// Take the pending exception, record catch telemetry, and write the caught value (or `Null`).
    pub install_catch: unsafe extern "C" fn(
        thread: ThreadHandle,
        frames_unwound: u32,
        out_exc: *mut AbiValue,
    ),
    /// Check whether the pending exception matches `target` (`1` = match, `0` = no match).
    pub match_catch_type: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        target: AbiStr,
        key_ptr: *const c_void,
        mta: AbiOpaqueSpan,
        recv0: *const AbiValue,
    ) -> u8,
    /// Record optimizing-engine compile counts and microsecond duration on this thread's counter shard.
    pub record_compile_stats:
        unsafe extern "C" fn(thread: ThreadHandle, compiled_delta: u64, elapsed_us: u64),
    /// Probe attached debugger at `(block, instr)` when debugging is active.
    pub probe_debugger: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        block: u32,
        instr: u32,
    ),
    /// Combined baseline-frame prologue: stamps `caller_pc` (when `!= u32::MAX`) onto the
    /// caller's top frame, pushes the callee frame, checks the native stack guard, and probes
    /// whether a debugger is active (writing `out_dbg_depth` if active).
    /// Returns `0` = ok (no debugger), `1` = ok (debugger active), `2` = stack overflow
    /// (frame was pushed and must still be popped), `3` = invalid argument.
    pub enter_interp_frame: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        regs_buf: *const AbiRegBuffer,
        caller_pc: u32,
        out_dbg_depth: *mut usize,
    ) -> u8,
    /// Populate managed stack trace on a thrown exception object (idempotent).
    pub populate_stack_trace: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        exc: AbiValue,
    ),
    /// Pair of `enter_interp_frame` when it returned `1`; calls `execution_finished` when `depth == 1`.
    pub debugger_leave: unsafe extern "C" fn(thread: ThreadHandle, depth: usize),
    /// Format an internal error with source location `(func, block, instr)` into the thread's pending fatal error.
    pub locate_error: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        block: u32,
        instr: u32,
        msg: AbiStr,
    ),
    /// Capture an async suspension frame (`__async_suspend` when `is_await_task == 0`, `__await_task` when `!= 0`).
    pub capture_suspend: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        block: u32,
        instr: u32,
        dst: u32,
        is_await_task: u8,
        args_ptr: *const u32,
        args_len: usize,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        mta: AbiOpaqueSpan,
    ) -> ComponentStatus,
}
unsafe impl ComponentInterface for FrameService {
    // ASCII "z42.svc.frame.v1"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e7376632e6672616d652e7631);
    const VERSION: u32 = 3;
}

// ── 3. ObjectService ────────────────────────────────────────────────────────

/// Tagged sub-operations merged under [`ObjectService::type_op`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeOpKind {
    IsInstance = 0,
    AsCast = 1,
    Typeof = 2,
    DefaultOf = 3,
    MethodTypeArg = 4,
    LoadMethodWitness = 5,
    MethodDefault = 6,
    ConvertFallback = 7,
    ValueEqFallback = 8,
}

/// Core-side string, heap object, field, static field, type check/cast, and closure primitives.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObjectService {
    pub header: ApiHeader,
    pub const_str: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        str_idx: u32,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub str_concat: unsafe extern "C" fn(
        thread: ThreadHandle,
        a: AbiValue,
        b: AbiValue,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// String-involved `+` (`u64_flags`: bit 0 = `a` is static u64, bit 1 = `b` is static u64).
    pub str_add: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        a: AbiValue,
        b: AbiValue,
        u64_flags: u8,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub to_str: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        val: AbiValue,
        u64_src: u8,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Allocate a GC string from a UTF-8 byte slice.
    pub alloc_str: unsafe extern "C" fn(
        thread: ThreadHandle,
        text: AbiStr,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Exact UTF-8 equality of two `Value::Str` values (`1` = equal, `0` = not equal).
    pub str_eq: unsafe extern "C" fn(a: AbiValue, b: AbiValue) -> u8,
    /// Direct-bind `ObjNew` on a [`NativeFrame`]: resolves class + ctor (via site cache),
    /// allocates the zeroed heap instance, invokes any constructor (tiered or baseline),
    /// and writes the result directly into `frame.regs[dst]` (`0` = ok, `1` = exception pending).
    pub obj_new_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        dst: u32,
        cls_ptr: *const u8,
        cls_len: usize,
        ctor_ptr: *const u8,
        ctor_len: usize,
        args_ptr: *const u32,
        argc: usize,
        type_args: *const c_void,
        site_ptr: *const c_void,
        ctor_known: u8,
    ) -> u8,
    pub field_get: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        ic_ptr: *const c_void,
        obj: AbiValue,
        field_name: AbiStr,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub field_set: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        ic_ptr: *const c_void,
        obj: AbiValue,
        field_name: AbiStr,
        val: AbiValue,
    ) -> ComponentStatus,
    pub static_get: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        field_id: u32,
        field_name: AbiStr,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub static_set: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        field_id: u32,
        field_name: AbiStr,
        val: AbiValue,
    ) -> ComponentStatus,
    pub type_op: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        op: TypeOpKind,
        site_ptr: *const c_void,
        val: AbiValue,
        aux_val: AbiValue,
        target_name: AbiStr,
        type_args: AbiOpaqueSpan,
        mta: AbiOpaqueSpan,
        recv0: *const AbiValue,
        frame_id_ptr: *mut u32,
        arg_u32: u32,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Substitute forwarded class/method type markers in `site_mta` against the caller's frame.
    /// If no substitution is needed, writes `out_handle = null` and `out_bound = site_mta`.
    /// When `out_handle` is non-null, caller must free it via `drop_bound_mta` after the call returns.
    pub bind_forwarded_mta: unsafe extern "C" fn(
        thread: ThreadHandle,
        site_mta: AbiOpaqueSpan,
        caller_mta: AbiOpaqueSpan,
        recv0: *const AbiValue,
        out_handle: *mut *mut c_void,
        out_bound: *mut AbiOpaqueSpan,
    ) -> ComponentStatus,
    pub drop_bound_mta: unsafe extern "C" fn(handle: *mut c_void),
    pub load_fn: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        baked_id: u32,
        token_ptr: *const c_void,
        fn_name: AbiStr,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub mk_closure: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        baked_id: u32,
        token_ptr: *const c_void,
        fn_name: AbiStr,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        cap_indices_ptr: *const u32,
        cap_indices_len: usize,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
}
unsafe impl ComponentInterface for ObjectService {
    // ASCII "z42.svc.obj.v1\0\0"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e7376632e6f626a2e76310000);
    const VERSION: u32 = 2;
}

// ── 4. ArrayService ─────────────────────────────────────────────────────────

/// Core-side managed array allocation, element access, length, and raw data pointer primitives.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ArrayService {
    pub header: ApiHeader,
    pub array_new: unsafe extern "C" fn(
        thread: ThreadHandle,
        size_val: AbiValue,
        elem_tag: u8,
        stack_alloc: u8,
        frame_id_ptr: *mut u32,
        elem_type_raw: *const c_void,
        tp_index: i32,
        tp_kind: u8,
        owner: AbiStr,
        mta: AbiOpaqueSpan,
        recv0: *const AbiValue,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub array_new_lit: unsafe extern "C" fn(
        thread: ThreadHandle,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        elems_ptr: *const u32,
        elems_len: usize,
        stack_alloc: u8,
        frame_id_ptr: *mut u32,
        elem_type_raw: *const c_void,
        mta: AbiOpaqueSpan,
        recv0: *const AbiValue,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub array_get: unsafe extern "C" fn(
        thread: ThreadHandle,
        arr: AbiValue,
        idx: AbiValue,
        erased: u8,
        frame_id_ptr: *mut u32,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub array_set: unsafe extern "C" fn(
        thread: ThreadHandle,
        arr: AbiValue,
        idx: AbiValue,
        val: AbiValue,
    ) -> ComponentStatus,
    /// Direct-bind `ArrayGet` on a [`NativeFrame`] (`0` = ok, `1` = exception pending).
    pub array_get_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        dst: u32,
        arr: u32,
        idx: u32,
        erased: u8,
    ) -> u8,
    /// Direct-bind `ArraySet` on a [`NativeFrame`] (`0` = ok, `1` = exception pending).
    pub array_set_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        arr: u32,
        idx: u32,
        val: u32,
    ) -> u8,
    /// Direct-bind `ArrayNew` on a [`NativeFrame`] (`0` = ok, `1` = exception pending).
    pub array_new_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        dst: u32,
        size: u32,
        elem_tag: u8,
        elem_type_raw: *const c_void,
        tp_index: i32,
        tp_kind: u8,
        owner_ptr: *const u8,
        owner_len: usize,
    ) -> u8,
    pub array_len: unsafe extern "C" fn(
        thread: ThreadHandle,
        arr: AbiValue,
        out_len: *mut i64,
    ) -> ComponentStatus,
    /// Direct-bind packed primitive array fast-path metadata on a [`NativeFrame`].
    pub packed_data_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        arr: u32,
        out_ptr: *mut *const u8,
        out_len: *mut i64,
        out_width: *mut i64,
    ),
    /// Direct-bind reference/mixed array fast-path metadata on a [`NativeFrame`].
    pub ref_data_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        arr: u32,
        out_ptr: *mut *const u8,
        out_len: *mut i64,
        out_stride: *mut i64,
    ),
}
unsafe impl ComponentInterface for ArrayService {
    // ASCII "z42.svc.array.v1"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e7376632e61727261792e7631);
    const VERSION: u32 = 3;
}

// ── 5. StructService ────────────────────────────────────────────────────────

/// Tagged sub-operations for `ref` / `out` / `in` lvalue addressing under [`StructService::ref_op`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefOpKind {
    LoadLocalAddr = 0,
    LoadElemAddr = 1,
    LoadFieldAddr = 2,
    CopyIn = 3,
    WriteBack = 4,
}

/// Core-side value-type struct arena, primitive field access, boxing, and `ref` primitives.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StructService {
    pub header: ApiHeader,
    pub struct_alloc: unsafe extern "C" fn(
        thread: ThreadHandle,
        site_ptr: *const c_void,
        type_name: AbiStr,
        size: u32,
        frame_id_ptr: *mut u32,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Direct-bind `StructAlloc` on a [`NativeFrame`].
    pub struct_alloc_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        dst: u32,
        type_ptr: *const u8,
        type_len: usize,
        size: u32,
        site_ptr: *const c_void,
    ),
    pub method_struct_alloc: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        frame_id_ptr: *mut u32,
        mta: AbiOpaqueSpan,
        param_index: u32,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub struct_copy: unsafe extern "C" fn(
        thread: ThreadHandle,
        dst: AbiValue,
        src: AbiValue,
        size: u32,
    ) -> ComponentStatus,
    /// Direct-bind `StructCopy` on a [`NativeFrame`] (`0` = ok, `1` = exception pending).
    pub struct_copy_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        dst: u32,
        src: u32,
        size: u32,
    ) -> u8,
    pub struct_copy_dynamic: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        dst: AbiValue,
        src: AbiValue,
    ) -> ComponentStatus,
    pub struct_field_get_prim: unsafe extern "C" fn(
        thread: ThreadHandle,
        base: AbiValue,
        root_type: AbiStr,
        path: AbiU16Span,
        kind: u8,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub struct_field_set_prim: unsafe extern "C" fn(
        thread: ThreadHandle,
        base: AbiValue,
        root_type: AbiStr,
        path: AbiU16Span,
        kind: u8,
        val: AbiValue,
    ) -> ComponentStatus,
    pub box_struct_slot: unsafe extern "C" fn(
        thread: ThreadHandle,
        slot_idx: u32,
        owner_frame_id: u32,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub ref_op: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        op: RefOpKind,
        frame_id_ptr: *mut u32,
        a: AbiValue,
        b: AbiValue,
        slot_or_idx: u32,
        name: AbiStr,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
}
unsafe impl ComponentInterface for StructService {
    // ASCII "z42.svc.struct.1"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e7376632e7374727563742e31);
    const VERSION: u32 = 3;
}

// ── 6. DispatchService ──────────────────────────────────────────────────────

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
        wrapper_func: FuncHandle,
        forward_token: u32,
        has_this: u8,
        this_val: AbiValue,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        arg_indices_ptr: *const u32,
        arg_indices_len: usize,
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
    /// Direct-bind `VCall` on a [`NativeFrame`]: stamps caller PC, probes `VCallIC`,
    /// handles immediates / field-readers / `StructValueEq` inline, and invokes local methods
    /// via tiered optimizing engine or baseline fallback (`0` = ok, `1` = exception pending).
    pub vcall_frame: unsafe extern "C" fn(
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
    /// Baseline-engine `VCall` resolver/dispatcher: handles field-reader cache, `VCallIC`,
    /// immediates, `StructValueEq`, `[Native]` forwarder fold, and optimizing-tier handoff
    /// in one call; returns `0` = done (`frame.regs[dst]` written, including when a callee
    /// suspended so the caller proceeds to `__async_suspend`), `1` = exception pending,
    /// `3` = invoke local baseline callee (`out_callee` + `out_this` set), `4` = fatal error.
    pub vcall_interp: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        module: ModuleHandle,
        dst: u32,
        obj: u32,
        method: AbiStr,
        args_ptr: *const u32,
        argc: usize,
        ic_ptr: *const c_void,
        caller_offset: u32,
        mta: AbiOpaqueSpan,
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
        fn_id: u32,
        frame_id_ptr: *mut u32,
        has_env: u8,
        env_val: AbiValue,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        arg_indices_ptr: *const u32,
        arg_indices_len: usize,
        caller_offset: u32,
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
        mod_name: AbiStr,
        type_name: AbiStr,
        symbol: AbiStr,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        arg_indices_ptr: *const u32,
        arg_indices_len: usize,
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
        target_kind: crate::types::AbiTierTargetKind,
        site_id: usize,
        func: FuncHandle,
        args: *const AbiCallArgs,
        mta: AbiOpaqueSpan,
        out_outcome: *mut AbiExecOutcome,
    ) -> crate::types::AbiTryStatus,
    /// Speculatively hand off a hot loop back-edge from baseline to the installed optimizing tier (OSR).
    pub try_tier_osr: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        loop_header: usize,
        state: *const crate::types::AbiOsrState,
        out_outcome: *mut AbiExecOutcome,
    ) -> crate::types::AbiTryStatus,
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
}
unsafe impl ComponentInterface for DispatchService {
    // ASCII "z42.svc.disp.v1\0"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e7376632e646973702e763100);
    const VERSION: u32 = 3;
}

// ── 7. CodegenService ───────────────────────────────────────────────────────

/// Core-side VM memory layout and native codegen support service.
/// Both `z42-jit` and `z42-interp` may query `vm_layout` for inline fast paths.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CodegenService {
    pub header: ApiHeader,
    /// Return Core's process-constant [`VmLayout`] descriptor.
    pub vm_layout: unsafe extern "C" fn() -> *const VmLayout,
    /// Optional extra direct-bind symbols supplied by Core (currently empty — `z42-jit` owns all `jit_*` helpers).
    pub helper_symbols:
        unsafe extern "C" fn(out_span: *mut HelperSymbolSpan) -> ComponentStatus,
}
unsafe impl ComponentInterface for CodegenService {
    // ASCII "z42.svc.codegen1"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e7376632e636f646567656e31);
    const VERSION: u32 = 1;
}

#[cfg(test)]
#[path = "services_tests.rs"]
mod tests;
