//! Core-side value-type struct arena, boxing, and `ref`/`out`/`in` lvalue service table.

use core::ffi::c_void;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus, InterfaceId};
use crate::engine::layout::NativeFrame;
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiU16Span, AbiValue, ModuleHandle, ThreadHandle};

/// Tagged sub-operations for `ref` / `out` / `in` lvalue addressing under [`StructService::ref_op`].
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefOpKind {
    LoadLocalAddr = 0,
    LoadElemAddr = 1,
    LoadFieldAddr = 2,
    CopyIn = 3,
    WriteBack = 4,
    /// Resolve & stage a returned `Value::Ref` before `pop_frame` truncates the callee's arena.
    StageReturn = 5,
    /// Re-allocate the staged return `RefKind` in the caller's arena after `pop_frame`.
    FinishReturn = 6,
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
    /// Fast 4-register `StructAlloc` on a [`NativeFrame`] when `site_ptr` already caches a
    /// resolved `TypeDesc` (`0` = hit & allocated, `1` = cold fallback).
    pub struct_alloc_cached_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        dst: u32,
        site_ptr: *const c_void,
    ) -> u8,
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
        cache_ptr: *const c_void,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    /// Fast 6-register `StructFieldGetPrim` on a [`NativeFrame`] when `cache_ptr` holds a
    /// resolved offset (`0` = hit & written, `1` = cold miss / error fallback).
    pub struct_field_get_cached_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        dst: u32,
        base: u32,
        kind: u8,
        cache_ptr: *const c_void,
    ) -> u8,
    /// Fast 6-register scalar `StructFieldGetPrim` returning raw `u64` bits directly to a
    /// JIT-promoted register without touching `frame.regs[dst]` (`0` = hit, `1` = cold fallback).
    pub struct_field_get_scalar_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        base: u32,
        kind: u8,
        cache_ptr: *const c_void,
        out_bits: *mut u64,
    ) -> u8,
    pub struct_field_set_prim: unsafe extern "C" fn(
        thread: ThreadHandle,
        base: AbiValue,
        root_type: AbiStr,
        path: AbiU16Span,
        kind: u8,
        cache_ptr: *const c_void,
        val: AbiValue,
    ) -> ComponentStatus,
    /// Fast 6-register `StructFieldSetPrim` on a [`NativeFrame`] when `cache_ptr` holds a
    /// resolved offset (`0` = hit & written, `1` = cold miss / error fallback).
    pub struct_field_set_cached_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        base: u32,
        val: u32,
        kind: u8,
        cache_ptr: *const c_void,
    ) -> u8,
    /// Fast 6-register scalar `StructFieldSetPrim` taking raw `u64` bits directly from a
    /// JIT-promoted register without spilling to `frame.regs[val]` (`0` = hit, `1` = cold fallback).
    pub struct_field_set_scalar_frame: unsafe extern "C" fn(
        frame: *mut NativeFrame,
        thread: ThreadHandle,
        base: u32,
        raw_bits: u64,
        kind: u8,
        cache_ptr: *const c_void,
    ) -> u8,
    pub box_struct_slot: unsafe extern "C" fn(
        thread: ThreadHandle,
        slot_idx: u32,
        owner_frame_id: u32,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub ref_op: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        req: *const AbiRefOpReq,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
}

/// Request descriptor for [`StructService::ref_op`], fitting the `extern "C"` call into 4 registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiRefOpReq {
    pub op: RefOpKind,
    pub _pad: [u8; 3],
    pub slot_or_idx: u32,
    pub frame_id_ptr: *mut u32,
    pub a: AbiValue,
    pub b: AbiValue,
    pub name: AbiStr,
}

impl AbiRefOpReq {
    #[inline]
    pub const fn new(op: RefOpKind, frame_id_ptr: *mut u32) -> Self {
        Self {
            op,
            _pad: [0; 3],
            slot_or_idx: 0,
            frame_id_ptr,
            a: AbiValue::NULL,
            b: AbiValue::NULL,
            name: AbiStr::EMPTY,
        }
    }
}

unsafe impl ComponentInterface for StructService {
    const ID: InterfaceId = InterfaceId::from_ascii(b"z42.svc.struc.v1");
    const VERSION: u32 = 7;
}

