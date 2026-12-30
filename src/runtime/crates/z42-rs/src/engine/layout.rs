//! Pure C ABI VM memory-layout descriptor and helper symbol span shared between
//! Core and execution engine components (`z42-jit`, `z42-interp`).
//!
//! `no_std`, zero dependency on Core: Core populates [`VmLayout`] from its
//! live `offset_of!` / representation constants so engines can emit or inline
//! exact memory fast paths without linking Core's Rust internals.

use core::ffi::c_void;

/// Current wire version of [`VmLayout`].
pub const VM_LAYOUT_VERSION: u32 = 7;

/// High-bit tag on `ConstStr.idx` in offline AOT IR marking a package-local string index
/// (remapped at runtime via the active frame's `Function::resolve_str_id`).
pub const AOT_LOCAL_STR_BIT: u32 = 1 << 31;

/// Low-bit pointer tag marking an offline AOT site cookie (`((linear_offset << 1) | 1)`).
/// Aligned Rust pointers (`AtomicU32`, `FieldIc`, `VCallIc`, `Arc<str>`, etc.) always have bit 0 == 0.
pub const AOT_SITE_TAG_BIT: usize = 1;

/// Encode a function-local `linear_offset` (`(block_idx << 16) | instr_idx`) as a non-null,
/// odd-valued opaque site cookie safe to embed as an integer immediate in AOT `.o` code.
#[inline(always)]
pub const fn encode_aot_site(linear_offset: u32) -> *const c_void {
    (((linear_offset as usize) << 1) | AOT_SITE_TAG_BIT) as *const c_void
}

/// True when `ptr` is an odd-tagged offline AOT site cookie rather than a live heap/static pointer.
#[inline(always)]
pub fn is_aot_site(ptr: *const c_void) -> bool {
    (ptr as usize) & AOT_SITE_TAG_BIT != 0
}

/// Decode an odd-tagged offline AOT site cookie back into its 32-bit `linear_offset`.
#[inline(always)]
pub fn decode_aot_site(ptr: *const c_void) -> Option<u32> {
    let raw = ptr as usize;
    if (raw & AOT_SITE_TAG_BIT) != 0 {
        Some((raw >> 1) as u32)
    } else {
        None
    }
}

/// Sentinel returned by `jit_get_bool` when condition evaluation threw an exception.
pub const GET_BOOL_ERR: u8 = 255;

/// Pure `#[repr(C)]` native JIT activation frame shared by `z42-jit` compiled code,
/// `z42-jit` runtime helpers, and Core's GC root scanner (via `regs: AbiRegBuffer`).
///
/// Field layout invariants (enforced at compile time):
/// - `regs.ptr` is at byte offset `0` (`NATIVE_FRAME_REGS_PTR_OFFSET`) — loaded by
///   every compiled function prologue without extra offset arithmetic.
/// - `ret` is at byte offset `24` (`NATIVE_FRAME_RET_OFFSET`, 8-byte aligned) — written
///   directly by compiled `Ret %r` as two 8-byte stores.
/// - `has_ret` is at byte offset `40` (`NATIVE_FRAME_HAS_RET_OFFSET`).
#[repr(C)]
pub struct NativeFrame {
    pub regs: crate::engine::services::AbiRegBuffer,
    pub ret: z42_abi::types::AbiValue,
    pub has_ret: u8,
    pub _pad: [u8; 3],
    pub frame_id: u32,
    pub method_type_args: z42_abi::types::AbiOpaqueSpan,
}

pub const NATIVE_FRAME_REGS_PTR_OFFSET: usize = core::mem::offset_of!(NativeFrame, regs);
pub const NATIVE_FRAME_RET_OFFSET: usize = core::mem::offset_of!(NativeFrame, ret);
pub const NATIVE_FRAME_HAS_RET_OFFSET: usize = core::mem::offset_of!(NativeFrame, has_ret);

const _: () = assert!(NATIVE_FRAME_REGS_PTR_OFFSET == 0);
const _: () = assert!(NATIVE_FRAME_RET_OFFSET % 8 == 0);

/// Encode a `tparam_cell` primitive marker word (`PRIM(k) = k << 4`).
#[inline(always)]
pub const fn tparam_prim_word(k: u64) -> u64 {
    k << 4
}

/// One named runtime helper entry bound into a native codegen module.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HelperSymbol {
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub addr: *const c_void,
}

// SAFETY: `HelperSymbol` holds immutable static UTF-8 names and process-lifetime function pointers.
unsafe impl Sync for HelperSymbol {}
unsafe impl Send for HelperSymbol {}

impl HelperSymbol {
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

/// Borrowed slice of [`HelperSymbol`] entries passed across C ABI.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HelperSymbolSpan {
    pub data: *const HelperSymbol,
    pub len: usize,
}

impl HelperSymbolSpan {
    pub const EMPTY: Self = Self {
        data: core::ptr::null(),
        len: 0,
    };

    pub const fn from_slice(slice: &[HelperSymbol]) -> Self {
        Self {
            data: slice.as_ptr(),
            len: slice.len(),
        }
    }
}

/// Packed primitive array mode tag + shift used by inline element reads.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackedArrayMode {
    I32 = 0,
    I64 = 1,
    Chars = 2,
    F64 = 3,
    Bytes = 4,
}

impl PackedArrayMode {
    /// `log2` of the element byte width (1 B for `Bytes`, 4 B for `I32`/`Chars`, 8 B for `I64`/`F64`).
    #[inline(always)]
    pub const fn shift(self) -> u8 {
        match self {
            Self::Bytes => 0,
            Self::I32 | Self::Chars => 2,
            Self::I64 | Self::F64 => 3,
        }
    }
}

/// Pure `#[repr(C)]` bundle of VM memory-layout offsets, bitmasks, tags, and
/// process-global lookup-table pointers shared with execution engine components.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct VmLayout {
    pub abi_version: u32,
    pub struct_size: u32,

    // ── VmContext / JitHead / NativeFrame offsets ───────────────────────────
    pub vm_stack_limit_offset: i32,
    pub vm_safepoint_skip_offset: i32,
    pub vm_cctors_offset: i32,
    pub vm_async_pending_offset: i32,
    /// Byte offset inside `VmContext` (`ThreadHandle`) of the cached `EngineHandle`
    /// (`AtomicPtr<c_void>`) pointing at the VM's active optimizing engine.
    pub vm_optimizing_engine_offset: i32,
    /// Byte offset inside `VmContext` (`ThreadHandle`) of the cached `EngineHandle`
    /// (`AtomicPtr<c_void>`) pointing at the VM's active AOT engine.
    pub vm_aot_engine_offset: i32,
    /// Byte offset inside `VmContext` (`ThreadHandle`) of the per-thread contiguous
    /// register-slab header (`AbiRegBuffer`) shared by baseline and optimizing engines.
    pub vm_reg_slab_offset: i32,
    /// Byte offset inside `VmContext` (`ThreadHandle`) of the owner-thread call-frame
    /// stack header (`AbiFrameStack`) for inline push/pop/pc updates.
    pub vm_frame_stack_offset: i32,
    pub jit_frame_regs_ptr_offset: i32,
    pub jit_frame_ret_offset: i32,
    pub jit_frame_has_ret_offset: i32,

    // ── Value register slot layout ──────────────────────────────────────────
    pub value_stride: i64,
    pub value_tag_offset: i32,
    pub value_payload_offset: i32,

    // ── ScriptObject header & field layout (`object_jit_layout`) ───────────────
    pub obj_handle_addr_mask: u64,
    pub obj_type_desc_offset: i32,
    pub obj_type_id_offset: i32,
    pub obj_fields_offset: i32,
    pub obj_type_tag_offset: i32,
    pub obj_remembered_bit: i64,
    pub obj_age_shift: i64,
    pub obj_age_mask: i64,

    // ── FieldIc & FieldLoc encoding ─────────────────────────────────────────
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
    pub arr_mode_bytes: u8,
    pub arr_mode_i32: u8,
    pub arr_mode_i64: u8,
    pub arr_mode_chars: u8,
    pub arr_mode_f64: u8,
    pub arr_mode_ref: u8,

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

    // ── VCallIc inline PIC layout ───────────────────────────────────────────
    pub vcall_ic_slots: u32,
    pub vcall_boxed_id_limit: u32,
    pub vcall_boxed_id_or: u32,
    pub vcall_prim_i64_id: u32,

    // ── Token sentinel ──────────────────────────────────────────────────────
    pub unresolved_token: u32,
}

// SAFETY: `VmLayout` holds immutable layout numbers and process-static table/atomic pointers.
unsafe impl Sync for VmLayout {}
unsafe impl Send for VmLayout {}

impl VmLayout {
    #[inline(always)]
    pub const fn array_mode_value(&self, mode: PackedArrayMode) -> u8 {
        match mode {
            PackedArrayMode::Bytes => self.arr_mode_bytes,
            PackedArrayMode::I32 => self.arr_mode_i32,
            PackedArrayMode::I64 => self.arr_mode_i64,
            PackedArrayMode::Chars => self.arr_mode_chars,
            PackedArrayMode::F64 => self.arr_mode_f64,
        }
    }
    /// Resolve the active thread's `AbiFrameStack` pointer from `vm_frame_stack_offset`
    /// (returns null when `thread` is null or inline frame-stack access is disabled).
    ///
    /// # Safety
    /// `thread` must be null or a valid Core `VmContext` pointer matching `self`.
    #[inline(always)]
    pub unsafe fn frame_stack_ptr(
        &self,
        thread: z42_abi::types::ThreadHandle,
    ) -> *mut super::services::AbiFrameStack {
        if thread.is_null() || self.vm_frame_stack_offset < 0 {
            return core::ptr::null_mut();
        }
        unsafe {
            thread
                .cast::<u8>()
                .offset(self.vm_frame_stack_offset as isize)
                .cast::<super::services::AbiFrameStack>()
                .cast_mut()
        }
    }

    /// Resolve the active thread's `RegSlab` header (`AbiRegBuffer`) pointer from
    /// `vm_reg_slab_offset` without loading cold chunk management callbacks.
    ///
    /// # Safety
    /// `thread` must be null or a valid Core `VmContext` pointer matching `self`.
    #[inline(always)]
    pub unsafe fn reg_slab_ptr(
        &self,
        thread: z42_abi::types::ThreadHandle,
    ) -> *mut super::services::AbiRegBuffer {
        if thread.is_null() || self.vm_reg_slab_offset < 0 {
            return core::ptr::null_mut();
        }
        unsafe {
            thread
                .cast::<u8>()
                .offset(self.vm_reg_slab_offset as isize)
                .cast::<super::services::AbiRegBuffer>()
                .cast_mut()
        }
    }
}

/// Extract the resolved runtime `TypeId` from a live heap `Object` handle payload without
/// crossing Core FFI, returning `None` when the type carries `unresolved_token`.
///
/// # Safety
/// `payload` must be the payload word of a live `value_tag::OBJECT` handle matching `layout`.
#[inline(always)]
pub unsafe fn object_type_id_payload(layout: &VmLayout, payload: u64) -> Option<u32> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, payload);
        None
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        let hdr = (payload & layout.obj_handle_addr_mask) as *const u8;
        let td = unsafe { *(hdr.offset(layout.obj_type_desc_offset as isize).cast::<*const u8>()) };
        let tid = unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) };
        (tid != layout.unresolved_token).then_some(tid)
    }
}

/// Read the resolved runtime `TypeId` from a live heap `Object` value without crossing Core FFI.
///
/// # Safety
/// `obj` must be a live VM value whose handle points into the VM heap matching `layout`.
#[inline(always)]
pub unsafe fn object_type_id(layout: &VmLayout, obj: z42_abi::types::AbiValue) -> Option<u32> {
    if obj.tag != z42_abi::types::value_tag::OBJECT {
        return None;
    }
    unsafe { object_type_id_payload(layout, obj.payload) }
}

/// Inline polymorphic `VCallIc` lookup for heap `Object`, `BoxedStruct`, and `I64` receivers.
///
/// Matches Core's `metadata::dispatch::vcall::vcall_ic_hit` + `receiver_type_id` exactly:
/// scans `VCallIc::entries` (at offset 0) with early exit on `unresolved_token` and returns
/// the cached callee `FnId` without crossing Core FFI.
///
/// # Safety
/// The receiver must be a live VM value. A non-null cache must refer to a
/// VCallIc for this site and use the supplied layout for its entire lifetime.
#[inline(always)]
pub unsafe fn try_inline_vcall_ic(
    layout: &VmLayout,
    obj: z42_abi::types::AbiValue,
    ic_ptr: *const c_void,
) -> Option<u32> {
    #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
    {
        let _ = (layout, obj, ic_ptr);
        return None;
    }
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    {
        use core::sync::atomic::{AtomicU64, Ordering};
        use z42_abi::types::value_tag;
        if ic_ptr.is_null() || is_aot_site(ic_ptr) {
            return None;
        }
        let tid = if let Some(tid) = unsafe { object_type_id(layout, obj) } {
            tid
        } else if obj.tag == value_tag::I64 {
            let id = layout.vcall_prim_i64_id;
            if id == 0 || id == layout.unresolved_token {
                return None;
            }
            id
        } else if obj.tag == value_tag::BOXED_STRUCT {
            let hdr = (obj.payload & layout.obj_handle_addr_mask) as *const u8;
            let td = unsafe { *(hdr.offset(layout.obj_type_desc_offset as isize).cast::<*const u8>()) };
            let raw = unsafe { *(td.offset(layout.obj_type_id_offset as isize).cast::<u32>()) };
            if raw >= layout.vcall_boxed_id_limit {
                return None;
            }
            raw | layout.vcall_boxed_id_or
        } else {
            return None;
        };
        let entries = ic_ptr.cast::<AtomicU64>();
        let unresolved = layout.unresolved_token;
        let slots = layout.vcall_ic_slots as usize;
        if slots >= 2 {
            let w0 = unsafe { (&*entries).load(Ordering::Relaxed) };
            let t0 = (w0 >> 32) as u32;
            if t0 == tid {
                let fn_id = w0 as u32;
                return (fn_id != unresolved).then_some(fn_id);
            }
            if t0 == unresolved {
                return None;
            }
            let w1 = unsafe { (&*entries.add(1)).load(Ordering::Relaxed) };
            let t1 = (w1 >> 32) as u32;
            if t1 == tid {
                let fn_id = w1 as u32;
                return (fn_id != unresolved).then_some(fn_id);
            }
            if t1 == unresolved {
                return None;
            }
            for i in 2..slots {
                let word = unsafe { (&*entries.add(i)).load(Ordering::Relaxed) };
                let slot_tid = (word >> 32) as u32;
                if slot_tid == tid {
                    let fn_id = word as u32;
                    return (fn_id != unresolved).then_some(fn_id);
                }
                if slot_tid == unresolved {
                    return None;
                }
            }
            return None;
        }
        for i in 0..slots {
            let word = unsafe { (&*entries.add(i)).load(Ordering::Relaxed) };
            let slot_tid = (word >> 32) as u32;
            if slot_tid == tid {
                let fn_id = word as u32;
                return (fn_id != unresolved).then_some(fn_id);
            }
            if slot_tid == unresolved {
                return None;
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod tests;
