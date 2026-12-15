//! Domain-scoped Core → Component C ABI service tables (`*Service`).
//!
//! Instead of exposing a single monolithic runtime callback table, Core provides
//! small, independently versioned domain service tables queried once during
//! `create_vm` via [`crate::component::ServiceLocator::get_service`]:
//!
//! - [`VmInfoService`] — VM identity (available to all components)
//! - [`FrameService`] — register pool, frame stack, safepoints, exceptions, async suspension, debugger probe
//! - [`ObjectService`] — strings, heap objects, fields, static fields, type checks/casts, closures
//! - [`ArrayService`] — array allocation, element access, length, raw data fast-path pointer
//! - [`StructService`] — value-type struct arena ops, boxing, `ref`/`out`/`in` lvalue ops
//! - [`DispatchService`] — lazy [`IrFunction`] preparation, direct/virtual resolution, builtins, native FFI, baseline fallback
//! - [`CodegenService`] — [`VmLayout`], direct-bind helper symbols, compile-time specialization hints
//!
//! Execution services are stateless `'static` vtables on Core: every call passes
//! the mutator's [`ThreadHandle`] (`*const VmContext`) explicitly, avoiding any
//! per-VM allocation or reference cycle.

use core::ffi::c_void;

use crate::component::{ApiHeader, ComponentInterface, ComponentStatus, InterfaceId};
use crate::ir::IrFunction;
use crate::layout::{HelperSymbolSpan, VmLayout};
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

/// Raw register buffer borrowed from Core's per-thread `RegPool`.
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

/// Core-side frame activation, register pool, safepoint, exception, async
/// suspension, and debugger probe primitives.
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
    /// Allocate the next non-zero frame arena staleness-guard id on this thread.
    pub next_frame_id: unsafe extern "C" fn(thread: ThreadHandle) -> u32,
    /// Poll safepoint slow path (when inline `safepoint_skip` reaches 0).
    pub check_safepoint_slow: unsafe extern "C" fn(thread: ThreadHandle),
    /// Record fatal native stack overflow and install the error message on this thread.
    pub report_stack_overflow: unsafe extern "C" fn(thread: ThreadHandle),
    /// Return `1` if a fatal VM error is pending on this thread, `0` otherwise.
    pub is_fatal: unsafe extern "C" fn(thread: ThreadHandle) -> u8,
    /// Store a pending managed exception on this thread.
    pub set_exception: unsafe extern "C" fn(thread: ThreadHandle, exc: AbiValue),
    /// Take the pending managed exception (`1` + writes `out_exc`, or `0` if none).
    pub take_exception:
        unsafe extern "C" fn(thread: ThreadHandle, out_exc: *mut AbiValue) -> u8,
    /// Probe attached debugger at `(block, instr)` when debugging is active.
    pub probe_debugger: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        block: u32,
        instr: u32,
    ),
}
unsafe impl ComponentInterface for FrameService {
    // ASCII "z42.svc.frame.v1"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e7376632e6672616d652e7631);
    const VERSION: u32 = 1;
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
    pub to_str: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        val: AbiValue,
        u64_src: u8,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub obj_new: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        site_ptr: *const c_void,
        class_name: AbiStr,
        ctor_name: AbiStr,
        object_args_raw: *const c_void,
        args_ptr: *const AbiValue,
        args_len: usize,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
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
        arg_u32: u32,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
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
        captures_ptr: *const AbiValue,
        captures_len: usize,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
}
unsafe impl ComponentInterface for ObjectService {
    // ASCII "z42.svc.obj.v1\0\0"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e7376632e6f626a2e76310000);
    const VERSION: u32 = 1;
}

// ── 4. ArrayService ─────────────────────────────────────────────────────────

/// Core-side managed array allocation, element access, length, and raw data pointer primitives.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ArrayService {
    pub header: ApiHeader,
    pub array_new: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        elem_tag: u8,
        array_type_raw: *const c_void,
        len: i64,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub array_new_lit: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        array_type_raw: *const c_void,
        elems_ptr: *const AbiValue,
        elems_len: usize,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub array_get: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        arr: AbiValue,
        idx: i64,
        erased: u8,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub array_set: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        arr: AbiValue,
        idx: i64,
        val: AbiValue,
    ) -> ComponentStatus,
    pub array_len: unsafe extern "C" fn(
        thread: ThreadHandle,
        arr: AbiValue,
        out_len: *mut i64,
    ) -> ComponentStatus,
    pub array_data_ptr: unsafe extern "C" fn(
        thread: ThreadHandle,
        arr: AbiValue,
        want_ref: u8,
        out_ptr: *mut *mut u8,
        out_len: *mut usize,
    ) -> ComponentStatus,
}
unsafe impl ComponentInterface for ArrayService {
    // ASCII "z42.svc.array.v1"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e7376632e61727261792e7631);
    const VERSION: u32 = 1;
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
        module: ModuleHandle,
        site_ptr: *const c_void,
        type_name: AbiStr,
        size: u32,
        frame_id: u32,
        mta: AbiOpaqueSpan,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub struct_copy: unsafe extern "C" fn(
        thread: ThreadHandle,
        src: AbiValue,
        size: u32,
        frame_id: u32,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub struct_copy_dynamic: unsafe extern "C" fn(
        thread: ThreadHandle,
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
        frame_id: u32,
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
    const VERSION: u32 = 1;
}

// ── 6. DispatchService ──────────────────────────────────────────────────────

/// Tagged sub-operations for native FFI pinning under [`DispatchService::pin_op`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinOpKind {
    PinPtr = 0,
    UnpinPtr = 1,
}

/// Core-side function IR preparation, call/vcall resolution, builtins, native FFI,
/// and baseline engine fallback.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DispatchService {
    pub header: ApiHeader,
    /// Lazily prepare and borrow Core's cached [`IrFunction`] for `func`.
    pub prepare_function: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        out_ir: *mut *const IrFunction,
    ) -> ComponentStatus,
    /// Resolve a direct `Call` target (including cctor / module init barriers).
    pub resolve_call: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        site_fn_id: u32,
        token_ptr: *const c_void,
        func_name: AbiStr,
        out_func: *mut FuncHandle,
        out_module: *mut ModuleHandle,
    ) -> ComponentStatus,
    /// Resolve a virtual / interface `VCall` target (updating PIC when present).
    pub resolve_vcall: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        ic_ptr: *const c_void,
        obj: AbiValue,
        method_name: AbiStr,
        argc: usize,
        out_func: *mut FuncHandle,
        out_module: *mut ModuleHandle,
    ) -> ComponentStatus,
    /// Dispatch a Core builtin by id or name.
    pub call_builtin: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        builtin_id: u32,
        name: AbiStr,
        args_ptr: *const AbiValue,
        args_len: usize,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Dispatch a native module function (`CallNative`).
    pub call_native: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        mod_name: AbiStr,
        symbol: AbiStr,
        args_ptr: *const AbiValue,
        args_len: usize,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Pin or unpin a managed `String` / `Array<u8>` view for native FFI.
    pub pin_op: unsafe extern "C" fn(
        thread: ThreadHandle,
        op: PinOpKind,
        frame_id: u32,
        val: AbiValue,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Invoke a function on this VM's registered baseline engine (e.g. JIT cold fallback).
    pub invoke_baseline: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        args: *const AbiCallArgs,
        mta: AbiOpaqueSpan,
        out_outcome: *mut AbiExecOutcome,
    ) -> ComponentStatus,
}
unsafe impl ComponentInterface for DispatchService {
    // ASCII "z42.svc.disp.v1\0"
    const ID: InterfaceId = InterfaceId::new(0x7a34322e7376632e646973702e763100);
    const VERSION: u32 = 1;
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
    /// Return Core's direct-bind helper symbol table for native JIT modules.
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
