//! Core-side array allocation, element access, length, and raw-buffer service table.

use core::ffi::c_void;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus, InterfaceId};
use crate::engine::layout::NativeFrame;
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue, ThreadHandle};

/// Request descriptor for [`ArrayService::array_new`], fitting the `extern "C"` call into 3 registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiArrayNewReq {
    pub size_val: AbiValue,
    pub elem_tag: u8,
    pub stack_alloc: u8,
    pub tp_kind: u8,
    pub _pad: u8,
    pub tp_index: i32,
    pub frame_id_ptr: *mut u32,
    pub elem_type_raw: *const c_void,
    pub owner: AbiStr,
    pub mta: AbiOpaqueSpan,
    pub recv0: *const AbiValue,
}

/// Request descriptor for [`ArrayService::array_new_lit`], fitting the `extern "C"` call into 3 registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiArrayNewLitReq {
    pub regs_ptr: *const AbiValue,
    pub regs_len: usize,
    pub elems_ptr: *const u32,
    pub elems_len: usize,
    pub stack_alloc: u8,
    pub _pad: [u8; 7],
    pub frame_id_ptr: *mut u32,
    pub elem_type_raw: *const c_void,
    pub mta: AbiOpaqueSpan,
    pub recv0: *const AbiValue,
}

/// Core-side managed array allocation, element access, length, and raw data pointer primitives.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ArrayService {
    pub header: ApiHeader,
    pub array_new: unsafe extern "C" fn(
        thread: ThreadHandle,
        req: *const AbiArrayNewReq,
        out_val: *mut AbiValue,
    ) -> ComponentStatus,
    pub array_new_lit: unsafe extern "C" fn(
        thread: ThreadHandle,
        req: *const AbiArrayNewLitReq,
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
    /// Fast concrete zero-initialized heap array allocation (`0` = ok, `1` = slow fallback).
    pub array_new_zeroed_fast: unsafe extern "C" fn(
        thread: ThreadHandle,
        len: i64,
        elem_type_raw: *const c_void,
        elem_tag: u8,
        desc_cache: *const c_void,
        out_val: *mut AbiValue,
    ) -> u8,
    /// Fast `String.FromUtf8(byte[], int, int)` (`0` = ok, `1` = slow fallback).
    pub str_from_utf8_fast: unsafe extern "C" fn(
        thread: ThreadHandle,
        arr_payload: u64,
        offset: i64,
        count: i64,
        out_val: *mut AbiValue,
    ) -> u8,
    pub array_len: unsafe extern "C" fn(
        thread: ThreadHandle,
        arr: AbiValue,
        out_len: *mut i64,
    ) -> ComponentStatus,
    /// Fast `ArrayMode::Ref` heap element store with GC write barrier (`0` = ok, `1` = slow fallback).
    pub array_set_ref_fast: unsafe extern "C" fn(
        thread: ThreadHandle,
        arr_payload: u64,
        idx: usize,
        val: AbiValue,
    ) -> u8,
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
    const ID: InterfaceId = InterfaceId::from_ascii(b"z42.svc.array.v1");
    const VERSION: u32 = 7;
}

