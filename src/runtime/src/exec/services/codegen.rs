//! Core implementation of [`z42_rs::engine::services::CodegenService`] and engine-neutral [`VmLayout`].

use core::ffi::c_void;
use std::sync::OnceLock;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus};
use z42_rs::engine::layout::{
    HelperSymbolSpan, VmLayout, NATIVE_FRAME_HAS_RET_OFFSET, NATIVE_FRAME_REGS_PTR_OFFSET,
    NATIVE_FRAME_RET_OFFSET, VM_LAYOUT_VERSION,
};
use z42_rs::engine::services::CodegenService;

use crate::gc::{satb, GcMode};
use crate::metadata::dispatch::FIELD_IC_GUARD_MASK;
use crate::metadata::statics::{CctorRegistry, StaticCell};
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use crate::object::array::jit_layout as arr_layout;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use crate::object::object_jit_layout as obj_layout;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use crate::object::string::jit_layout as str_layout;
use crate::object::tokens::UNRESOLVED;
use crate::object::value::{ref_word, tparam_cell};
use crate::object::{
    ArrayMode, FieldLoc, Value, TAG_BOOL, TAG_CHAR, TAG_F64, TAG_I16, TAG_I32, TAG_I64, TAG_I8,
    TAG_U16, TAG_U32, TAG_U64, TAG_U8,
};
use crate::vm::{
    VM_CONTEXT_AOT_ENGINE_OFFSET, VM_CONTEXT_ASYNC_PENDING_OFFSET, VM_CONTEXT_CCTORS_OFFSET,
    VM_CONTEXT_FRAME_STACK_OFFSET, VM_CONTEXT_OPTIMIZING_ENGINE_OFFSET, VM_CONTEXT_REG_SLAB_OFFSET,
    VM_CONTEXT_SAFEPOINT_SKIP_OFFSET, VM_CONTEXT_STACK_LIMIT_OFFSET,
};

#[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
mod obj_layout {
    pub const HANDLE_ADDR_MASK: u64 = 0;
    pub const TYPE_DESC_OFFSET: i32 = 0;
    pub const TYPE_ID_OFFSET: i32 = 0;
    pub const FIELDS_OFFSET: i32 = 0;
    pub const TYPE_TAG_OFFSET: i32 = 0;
    pub const REMEMBERED_BIT: i64 = 0;
    pub const AGE_SHIFT: i64 = 0;
    pub const AGE_MASK: i64 = 0;
}

#[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
mod arr_layout {
    pub const HANDLE_ADDR_MASK: u64 = 0;
    pub const HANDLE_GEN_SHIFT: u32 = 0;
    pub const GEN_OFFSET: i32 = 0;
    pub const SIZE_OFFSET: i32 = 0;
    pub const DATA_OFFSET: i64 = 0;
    pub const KIND_OFFSET: i32 = 0;
    pub const MODE_MASK_BITS: i64 = 0;
    pub const STRUCT_MODE: i64 = 0;
    pub const PACKED_SHIFTS: i64 = 0;
}

#[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
mod str_layout {
    pub const HANDLE_ADDR_MASK: u64 = 0;
    pub const LEN_OFFSET: i32 = 0;
    pub const FLAGS_OFFSET: i32 = 0;
    pub const ASCII_BIT: u8 = 0;
    pub const DATA_OFFSET: i32 = 0;
}

static VM_LAYOUT: OnceLock<VmLayout> = OnceLock::new();

/// Build or borrow Core's process-constant [`VmLayout`].
pub(crate) fn vm_layout() -> &'static VmLayout {
    VM_LAYOUT.get_or_init(|| VmLayout {
        abi_version: VM_LAYOUT_VERSION,
        struct_size: core::mem::size_of::<VmLayout>() as u32,

        vm_stack_limit_offset: VM_CONTEXT_STACK_LIMIT_OFFSET as i32,
        vm_safepoint_skip_offset: VM_CONTEXT_SAFEPOINT_SKIP_OFFSET as i32,
        vm_cctors_offset: VM_CONTEXT_CCTORS_OFFSET as i32,
        vm_async_pending_offset: VM_CONTEXT_ASYNC_PENDING_OFFSET as i32,
        vm_optimizing_engine_offset: VM_CONTEXT_OPTIMIZING_ENGINE_OFFSET as i32,
        vm_aot_engine_offset: VM_CONTEXT_AOT_ENGINE_OFFSET as i32,
        vm_reg_slab_offset: VM_CONTEXT_REG_SLAB_OFFSET as i32,
        vm_frame_stack_offset: VM_CONTEXT_FRAME_STACK_OFFSET as i32,
        jit_frame_regs_ptr_offset: NATIVE_FRAME_REGS_PTR_OFFSET as i32,
        jit_frame_ret_offset: NATIVE_FRAME_RET_OFFSET as i32,
        jit_frame_has_ret_offset: NATIVE_FRAME_HAS_RET_OFFSET as i32,

        value_stride: core::mem::size_of::<Value>() as i64,
        value_tag_offset: 0,
        value_payload_offset: 8,

        obj_handle_addr_mask: obj_layout::HANDLE_ADDR_MASK,
        obj_type_desc_offset: obj_layout::TYPE_DESC_OFFSET,
        obj_type_id_offset: obj_layout::TYPE_ID_OFFSET,
        obj_fields_offset: obj_layout::FIELDS_OFFSET,
        obj_type_tag_offset: obj_layout::TYPE_TAG_OFFSET,
        obj_remembered_bit: obj_layout::REMEMBERED_BIT,
        obj_age_shift: obj_layout::AGE_SHIFT,
        obj_age_mask: obj_layout::AGE_MASK,

        field_ic_guard_mask: FIELD_IC_GUARD_MASK,
        field_loc_kind_ref: FieldLoc::KIND_REF,
        field_loc_offset_shift: FieldLoc::OFFSET_SHIFT,
        field_tag_i8: TAG_I8,
        field_tag_i16: TAG_I16,
        field_tag_i32: TAG_I32,
        field_tag_i64: TAG_I64,
        field_tag_u8: TAG_U8,
        field_tag_u16: TAG_U16,
        field_tag_u32: TAG_U32,
        field_tag_u64: TAG_U64,
        field_tag_f64: TAG_F64,
        field_tag_bool: TAG_BOOL,
        field_tag_char: TAG_CHAR,

        arr_handle_addr_mask: arr_layout::HANDLE_ADDR_MASK,
        arr_handle_gen_shift: arr_layout::HANDLE_GEN_SHIFT,
        arr_gen_offset: arr_layout::GEN_OFFSET,
        arr_size_offset: arr_layout::SIZE_OFFSET,
        arr_data_offset: arr_layout::DATA_OFFSET,
        arr_kind_offset: arr_layout::KIND_OFFSET,
        arr_mode_mask_bits: arr_layout::MODE_MASK_BITS,
        arr_struct_mode: arr_layout::STRUCT_MODE,
        arr_packed_shifts: arr_layout::PACKED_SHIFTS,
        arr_mode_bytes: ArrayMode::Bytes as u8,
        arr_mode_i32: ArrayMode::I32 as u8,
        arr_mode_i64: ArrayMode::I64 as u8,
        arr_mode_chars: ArrayMode::Chars as u8,
        arr_mode_f64: ArrayMode::F64 as u8,
        arr_mode_ref: ArrayMode::Ref as u8,

        str_handle_addr_mask: str_layout::HANDLE_ADDR_MASK,
        str_len_offset: str_layout::LEN_OFFSET,
        str_flags_offset: str_layout::FLAGS_OFFSET,
        str_ascii_bit: str_layout::ASCII_BIT,
        str_data_offset: str_layout::DATA_OFFSET,

        static_ready_offset: StaticCell::JIT_READY_OFFSET as i32,
        static_tag_offset: StaticCell::JIT_TAG_OFFSET,
        static_payload_offset: StaticCell::JIT_PAYLOAD_OFFSET,
        cctor_module_pending_offset: CctorRegistry::MODULE_PENDING_OFFSET as i32,
        cctor_module_failed_offset: CctorRegistry::MODULE_FAILED_OFFSET as i32,

        ref_word_kind_mask: ref_word::KIND_MASK,
        ref_word_rk_array: ref_word::RK_ARRAY,
        ref_word_rk_boxed_value: ref_word::RK_BOXED_VALUE,
        ref_word_slow_path_kind: ref_word::SLOW_PATH_KIND,
        ref_word_slow_path_tag: ref_word::SLOW_PATH_TAG,
        tparam_null_flag: tparam_cell::NULL_FLAG,
        value_tag_to_kind_ptr: ref_word::VALUE_TAG_TO_KIND.as_ptr(),
        kind_to_value_tag_ptr: ref_word::KIND_TO_VALUE_TAG.as_ptr(),
        prim_kind_to_value_tag_ptr: tparam_cell::PRIM_KIND_TO_VALUE_TAG.as_ptr(),
        satb_marking_heaps_addr: satb::marking_heaps_addr().cast::<c_void>(),
        gc_mode_generational: GcMode::GenerationalMarkSweep as u8,

        vcall_ic_slots: crate::metadata::dispatch::ic::IC_SLOTS as u32,
        vcall_boxed_id_limit: crate::object::tokens::PRIM_TYPE_BASE
            - crate::object::tokens::IMPORT_BASE,
        vcall_boxed_id_or: crate::object::tokens::IMPORT_BASE,
        vcall_prim_i64_id: crate::object::tokens::PRIM_TYPE_I64,

        unresolved_token: UNRESOLVED,
    })
}

unsafe extern "C" fn get_vm_layout() -> *const VmLayout {
    vm_layout() as *const VmLayout
}

unsafe extern "C" fn helper_symbols(out_span: *mut HelperSymbolSpan) -> ComponentStatus {
    let Some(out_span) = (unsafe { out_span.as_mut() }) else {
        return ComponentStatus::INVALID_ARGUMENT;
    };
    *out_span = HelperSymbolSpan::EMPTY;
    ComponentStatus::OK
}

pub(super) static SERVICE: CodegenService = CodegenService {
    header: ApiHeader::of::<CodegenService>(CodegenService::VERSION),
    vm_layout: get_vm_layout,
    helper_symbols,
};
