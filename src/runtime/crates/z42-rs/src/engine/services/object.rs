//! Core-side string, object, field, static field, type-op, and closure service table.

use core::ffi::c_void;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus, InterfaceId};
use crate::engine::layout::NativeFrame;
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ModuleHandle, ThreadHandle};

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

/// Request descriptor for [`ObjectService::obj_new_interp`], keeping the `extern "C"` entry within 6 registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiObjNewReq {
    pub dst: u32,
    pub ctor_known: u8,
    pub _pad: [u8; 3],
    pub cls_ptr: *const u8,
    pub cls_len: usize,
    pub ctor_ptr: *const u8,
    pub ctor_len: usize,
    pub args_ptr: *const u32,
    pub argc: usize,
    pub type_args: *const c_void,
    pub site_ptr: *const c_void,
}

/// Request descriptor for [`ObjectService::type_op`], avoiding 13-argument stack spills across `extern "C"`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiTypeOpReq {
    pub op: TypeOpKind,
    pub _pad: [u8; 3],
    pub arg_u32: u32,
    pub site_ptr: *const c_void,
    pub val: AbiValue,
    pub aux_val: AbiValue,
    pub target_name: AbiStr,
    pub type_args: AbiOpaqueSpan,
    pub mta: AbiOpaqueSpan,
    pub recv0: *const AbiValue,
    pub frame_id_ptr: *mut u32,
}

impl AbiTypeOpReq {
    #[inline]
    pub const fn new(op: TypeOpKind) -> Self {
        Self {
            op,
            _pad: [0; 3],
            arg_u32: 0,
            site_ptr: core::ptr::null(),
            val: AbiValue::NULL,
            aux_val: AbiValue::NULL,
            target_name: AbiStr::EMPTY,
            type_args: AbiOpaqueSpan::EMPTY,
            mta: AbiOpaqueSpan::EMPTY,
            recv0: core::ptr::null(),
            frame_id_ptr: core::ptr::null_mut(),
        }
    }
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
    /// Compact 3-argument fast path for warmed 0-arg, non-generic, ctorless heap `ObjNew`:
    /// validates the cached `ObjNewSite` + barriers + single-TLS TLAB allocation and writes
    /// the fresh `AbiValue::Object` into `*out_val`, returning `0` on hit or `1` to fall back
    /// to `obj_new_frame`.
    pub obj_new_ctorless_fast: unsafe extern "C" fn(
        thread: ThreadHandle,
        site_ptr: *const c_void,
        out_val: *mut AbiValue,
    ) -> u8,
    /// Compact 3-argument fast path for warmed non-generic heap `ObjNew` with an inline
    /// JIT-to-JIT constructor IC: caller already validated `site.init_ready == barrier_epoch`,
    /// so this only checks symbol ambiguity + `plain_alloc_meta` and performs single-TLS TLAB
    /// allocation, writing `AbiValue::Object` into `*out_val` (`0` = hit, `1` = fallback).
    pub obj_new_plain_alloc_fast: unsafe extern "C" fn(
        thread: ThreadHandle,
        site_ptr: *const c_void,
        out_val: *mut AbiValue,
    ) -> u8,
    /// Cold probe invoked after `obj_new_frame` succeeds on a direct-ctor `ObjNew` site:
    /// returns `0` and writes `(ctor_fn_id, &site.init_ready, barrier_epoch_ptr)` when the
    /// site is settled, unambiguous, plain-allocatable, and has a cached constructor `FnId`.
    pub obj_new_direct_probe: unsafe extern "C" fn(
        thread: ThreadHandle,
        site_ptr: *const c_void,
        out_ctor_id: *mut u32,
        out_ready_ptr: *mut *const c_void,
        out_epoch_ptr: *mut *const c_void,
    ) -> u8,
    /// Baseline-interpreter `ObjNew`: the caller module selects the private bindings.
    /// Only a local constructor can be handed back to the caller's interpreter.
    /// `0` = done (`frame.regs[dst]` written, including after a shared constructor);
    /// `1` = exception pending; `4` = internal error; `3` = the caller must run `*out_ctor`
    /// with receiver `*out_obj` and the `req.args_ptr` registers, then store `*out_obj` into
    /// `frame.regs[req.dst]`. On `3` the new object is referenced only by `*out_obj`: the caller
    /// must keep it in a scanned register from before its next safepoint until it is stored.
    pub obj_new_interp: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        module: ModuleHandle,
        req: *const AbiObjNewReq,
        out_ctor: *mut FuncHandle,
        out_obj: *mut AbiValue,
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
        req: *const AbiTypeOpReq,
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
        req: *const AbiMkClosureReq,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
}

/// Request descriptor for [`ObjectService::mk_closure`], fitting the `extern "C"` call into 4 registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiMkClosureReq {
    pub baked_id: u32,
    pub _pad: u32,
    pub token_ptr: *const c_void,
    pub fn_name: AbiStr,
    pub regs_ptr: *const AbiValue,
    pub regs_len: usize,
    pub cap_indices_ptr: *const u32,
    pub cap_indices_len: usize,
}

unsafe impl ComponentInterface for ObjectService {
    const ID: InterfaceId = InterfaceId::from_ascii(b"z42.svc.obj.v1");
    const VERSION: u32 = 8;
}
