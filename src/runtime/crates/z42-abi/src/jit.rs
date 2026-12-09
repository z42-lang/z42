//! Pure C ABI JIT layout constants and helper symbol descriptors shared between
//! Core and `z42-jit`.
//!
//! `no_std`, zero dependency on Core: Core populates [`JitVmLayout`] from its
//! live `offset_of!` / representation constants and passes it by pointer to the
//! JIT translator so Cranelift codegen emits exact native fast paths without
//! linking Core's Rust internals.

use core::ffi::c_void;

/// Current wire version of [`JitVmLayout`].
pub const JIT_VM_LAYOUT_VERSION: u32 = 1;

/// Sentinel returned by `jit_get_bool` when condition evaluation threw an exception.
pub const JIT_GET_BOOL_ERR: u8 = 255;

/// Encode a `tparam_cell` primitive marker word (`PRIM(k) = k << 4`).
#[inline(always)]
pub const fn tparam_prim_word(k: u64) -> u64 {
    k << 4
}

/// One named runtime helper entry bound into a Cranelift `JITBuilder`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct JitSymbol {
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub addr: *const c_void,
}

// SAFETY: `JitSymbol` holds immutable static UTF-8 names and process-lifetime function pointers.
unsafe impl Sync for JitSymbol {}
unsafe impl Send for JitSymbol {}

impl JitSymbol {
    pub const fn new(name: &'static str, addr: *const c_void) -> Self {
        Self {
            name_ptr: name.as_ptr(),
            name_len: name.len(),
            addr,
        }
    }

    /// Borrow the symbol's UTF-8 name slice.
    ///
    /// # Safety
    /// `name_ptr` must be valid for `name_len` UTF-8 bytes.
    pub unsafe fn name(&self) -> Option<&str> {
        if self.name_ptr.is_null() {
            return None;
        }
        let bytes = unsafe { core::slice::from_raw_parts(self.name_ptr, self.name_len) };
        core::str::from_utf8(bytes).ok()
    }
}

/// Borrowed slice of [`JitSymbol`] entries passed across C ABI.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct JitSymbolSpan {
    pub data: *const JitSymbol,
    pub len: usize,
}

impl JitSymbolSpan {
    pub const EMPTY: Self = Self {
        data: core::ptr::null(),
        len: 0,
    };

    pub const fn from_slice(slice: &[JitSymbol]) -> Self {
        Self {
            data: slice.as_ptr(),
            len: slice.len(),
        }
    }
}

/// Packed primitive array mode tag + shift used by JIT inline element reads.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitPackedArrayMode {
    I32 = 0,
    I64 = 1,
    Chars = 2,
    F64 = 3,
}

impl JitPackedArrayMode {
    /// `log2` of the element byte width (4 B for `I32`/`Chars`, 8 B for `I64`/`F64`).
    #[inline(always)]
    pub const fn shift(self) -> u8 {
        match self {
            Self::I32 | Self::Chars => 2,
            Self::I64 | Self::F64 => 3,
        }
    }
}

/// Pure `#[repr(C)]` bundle of every VM memory-layout offset, bitmask, tag, and
/// process-global lookup-table pointer read by `z42-jit`'s Cranelift translator.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JitVmLayout {
    pub abi_version: u32,
    pub struct_size: u32,

    // ── VmContext / JitHead / JitFrame offsets ──────────────────────────────
    pub vm_stack_limit_offset: i32,
    pub vm_safepoint_skip_offset: i32,
    pub vm_cctors_offset: i32,
    pub vm_async_pending_offset: i32,
    pub jit_frame_regs_ptr_offset: i32,
    pub jit_frame_ret_offset: i32,
    pub jit_frame_has_ret_offset: i32,

    // ── Value register slot layout ──────────────────────────────────────────
    pub value_stride: i64,
    pub value_tag_offset: i32,
    pub value_payload_offset: i32,

    // ── ScriptObject header & field layout (`obj_jit_layout`) ───────────────
    pub obj_handle_addr_mask: u64,
    pub obj_type_desc_offset: i32,
    pub obj_type_id_offset: i32,
    pub obj_fields_offset: i32,
    pub obj_type_tag_offset: i32,
    pub obj_remembered_bit: i64,
    pub obj_age_shift: i64,
    pub obj_age_mask: i64,

    // ── FieldIC & FieldLoc encoding ─────────────────────────────────────────
    pub field_ic_guard_mask: u64,
    pub field_loc_kind_ref: u8,
    pub field_loc_offset_shift: u32,
    pub field_tag_i8: u8,
    pub field_tag_i16: u8,
    pub field_tag_i32: u8,
    pub field_tag_i64: u8,
    pub field_tag_u8: u8,
    pub field_tag_u16: u8,
    pub field_tag_u32: u8,
    pub field_tag_u64: u8,
    pub field_tag_f64: u8,
    pub field_tag_bool: u8,
    pub field_tag_char: u8,

    // ── Heap array layout (`array::jit_layout`) ─────────────────────────────
    pub arr_handle_addr_mask: u64,
    pub arr_handle_gen_shift: u32,
    pub arr_gen_offset: i32,
    pub arr_size_offset: i32,
    pub arr_data_offset: i64,
    pub arr_kind_offset: i32,
    pub arr_mode_mask_bits: i64,
    pub arr_struct_mode: i64,
    pub arr_packed_shifts: i64,
    pub arr_mode_i32: u8,
    pub arr_mode_i64: u8,
    pub arr_mode_chars: u8,
    pub arr_mode_f64: u8,

    // ── Heap string layout (`string::jit_layout`) ───────────────────────────
    pub str_handle_addr_mask: u64,
    pub str_len_offset: i32,
    pub str_flags_offset: i32,
    pub str_ascii_bit: u8,
    pub str_data_offset: i32,

    // ── StaticCell & CctorRegistry offsets ──────────────────────────────────
    pub static_ready_offset: i32,
    pub static_tag_offset: i32,
    pub static_payload_offset: i32,
    pub cctor_module_pending_offset: i32,
    pub cctor_module_failed_offset: i32,

    // ── Reference word / tparam_cell / GC barrier constants & tables ────────
    pub ref_word_kind_mask: u64,
    pub ref_word_rk_array: u64,
    pub ref_word_rk_boxed_value: u64,
    pub ref_word_slow_path_kind: u8,
    pub ref_word_slow_path_tag: u8,
    pub tparam_null_flag: u64,
    pub value_tag_to_kind_ptr: *const u8,
    pub kind_to_value_tag_ptr: *const u8,
    pub prim_kind_to_value_tag_ptr: *const u8,
    pub satb_marking_heaps_addr: *const c_void,
    pub gc_mode_generational: u8,

    // ── Token sentinel ──────────────────────────────────────────────────────
    pub unresolved_token: u32,
}

// SAFETY: `JitVmLayout` holds immutable layout numbers and process-static table/atomic pointers.
unsafe impl Sync for JitVmLayout {}
unsafe impl Send for JitVmLayout {}

impl JitVmLayout {
    #[inline(always)]
    pub const fn array_mode_value(&self, mode: JitPackedArrayMode) -> u8 {
        match mode {
            JitPackedArrayMode::I32 => self.arr_mode_i32,
            JitPackedArrayMode::I64 => self.arr_mode_i64,
            JitPackedArrayMode::Chars => self.arr_mode_chars,
            JitPackedArrayMode::F64 => self.arr_mode_f64,
        }
    }
}

#[cfg(test)]
#[path = "jit_tests.rs"]
mod tests;
