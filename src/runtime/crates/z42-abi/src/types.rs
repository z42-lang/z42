//! Common `no_std` `#[repr(C)]` foundation types shared across Core and all
//! Tier 2 components (`z42-interp`, `z42-jit`, `z42-profiler`, `z42-debugger`).
//!
//! External C embedding SDK types stay prefixed with `Z42*` at the crate root;
//! internal component-boundary value, span, handle, and invocation types live
//! here under the `Abi*` / `*Handle` naming convention.

use core::ffi::c_void;

/// One parameter's copy-out destination, valid only for the current activation.
/// Core resolves the transient handle before unwinding and supplies fresh handles on resume.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AbiRefWriteback {
    pub reg: u32,
    pub idx: u32,
    pub frame_id: u32,
}

// ── Opaque handles ──────────────────────────────────────────────────────────

/// Opaque per-VM service context passed to `ServiceLocator::get_service`.
pub type VmHandle = *mut c_void;
/// Opaque component instance state returned by `CreateVm` and freed by `DestroyVm`.
pub type InstanceHandle = *mut c_void;
/// Opaque mutator thread execution context (`*const VmContext` on Core).
pub type ThreadHandle = *const c_void;
/// Opaque linked module reference (`*const Module` on Core).
pub type ModuleHandle = *const c_void;
/// Opaque linked function reference (`*const Function` on Core).
pub type FuncHandle = *const c_void;
/// Opaque per-VM execution engine state owned by a Tier 2 engine component.
pub type EngineHandle = *mut c_void;
/// Opaque profiler instance owned by Core until `ProfilerApi::destroy_backend`.
pub type ProfilerHandle = *mut c_void;
/// Opaque debugger instance owned by Core until `DebuggerApi::destroy_backend`.
pub type DebuggerHandle = *mut c_void;

// ── Borrowed C-layout spans ─────────────────────────────────────────────────

/// Borrowed UTF-8 byte slice crossing the component C ABI boundary.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiStr {
    pub ptr: *const u8,
    pub len: usize,
}

impl AbiStr {
    pub const EMPTY: Self = Self {
        ptr: core::ptr::null(),
        len: 0,
    };

    #[inline]
    pub const fn from_str(s: &str) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }

    #[inline]
    pub const fn is_null(self) -> bool {
        self.ptr.is_null()
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Borrow as UTF-8 `&str` (empty string when `ptr` is null or `len == 0`).
    ///
    /// # Safety
    /// If `ptr` is non-null and `len > 0`, it must point to `len` valid UTF-8 bytes alive for `'a`.
    #[inline]
    pub unsafe fn as_str<'a>(self) -> &'a str {
        if self.ptr.is_null() || self.len == 0 {
            return "";
        }
        let bytes = unsafe { core::slice::from_raw_parts(self.ptr, self.len) };
        unsafe { core::str::from_utf8_unchecked(bytes) }
    }

    /// Validate UTF-8 and borrow as `&str` (`None` if null with `len > 0` or invalid UTF-8).
    ///
    /// # Safety
    /// If `ptr` is non-null and `len > 0`, it must point to `len` readable bytes alive for `'a`.
    #[inline]
    pub unsafe fn try_as_str<'a>(self) -> Option<&'a str> {
        if self.len == 0 {
            return Some("");
        }
        if self.ptr.is_null() {
            return None;
        }
        let bytes = unsafe { core::slice::from_raw_parts(self.ptr, self.len) };
        core::str::from_utf8(bytes).ok()
    }
}

/// Borrowed slice of `u32` values (e.g. register indices) crossing the component ABI.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiU32Span {
    pub ptr: *const u32,
    pub len: usize,
}

impl AbiU32Span {
    pub const EMPTY: Self = Self {
        ptr: core::ptr::null(),
        len: 0,
    };

    #[inline]
    pub const fn from_slice(s: &[u32]) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }

    /// Borrow as `&[u32]` (empty slice when `ptr` is null or `len == 0`).
    ///
    /// # Safety
    /// If `ptr` is non-null and `len > 0`, it must point to `len` initialized `u32` elements alive for `'a`.
    #[inline]
    pub unsafe fn as_slice<'a>(self) -> &'a [u32] {
        if self.ptr.is_null() || self.len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
    }
}

/// Borrowed slice of `u16` values (e.g. struct field-path indices) crossing the component ABI.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiU16Span {
    pub ptr: *const u16,
    pub len: usize,
}

impl AbiU16Span {
    pub const EMPTY: Self = Self {
        ptr: core::ptr::null(),
        len: 0,
    };

    #[inline]
    pub const fn from_slice(s: &[u16]) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }

    /// Borrow as `&[u16]` (empty slice when `ptr` is null or `len == 0`).
    ///
    /// # Safety
    /// If `ptr` is non-null and `len > 0`, it must point to `len` initialized `u16` elements alive for `'a`.
    #[inline]
    pub unsafe fn as_slice<'a>(self) -> &'a [u16] {
        if self.ptr.is_null() || self.len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
    }
}

/// Opaque borrowed slice (e.g. Core's `&[Arc<str>]` for `method_type_args` / `Typeof.type_args`)
/// passed straight through to Core services as `(ptr, len)` without copying.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiOpaqueSpan {
    pub ptr: *const c_void,
    pub len: usize,
}

impl AbiOpaqueSpan {
    pub const EMPTY: Self = Self {
        ptr: core::ptr::null(),
        len: 0,
    };
}

/// Borrowed slice of [`AbiStr`] entries.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiStrSpan {
    pub ptr: *const AbiStr,
    pub len: usize,
}

impl AbiStrSpan {
    pub const EMPTY: Self = Self {
        ptr: core::ptr::null(),
        len: 0,
    };

    #[inline]
    pub const fn from_slice(s: &[AbiStr]) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }
}

// ── Internal 16-byte register value (exact mirror of Core `object::Value`) ──

/// Discriminant tags of Core's `#[repr(C, u8)]` `object::Value` (16 bytes).
///
/// Discriminants 11 (`StackClosure`) and 13 (`Boxed`) are retired and intentionally skipped.
pub mod value_tag {
    pub const I64: u8 = 0;
    pub const F64: u8 = 1;
    pub const BOOL: u8 = 2;
    pub const CHAR: u8 = 3;
    pub const STR: u8 = 4;
    pub const NULL: u8 = 5;
    pub const ARRAY: u8 = 6;
    pub const OBJECT: u8 = 7;
    pub const PINNED_VIEW: u8 = 8;
    pub const FUNC_REF: u8 = 9;
    pub const CLOSURE: u8 = 10;
    pub const REF: u8 = 12;
    pub const STACK_OBJECT: u8 = 14;
    pub const STACK_ARRAY: u8 = 15;
    pub const STRUCT_REF: u8 = 16;
    pub const BOXED_STRUCT: u8 = 17;
    pub const STRUCT_REF_HEAP: u8 = 18;
    pub const INTERFACE_REF: u8 = 19;
}

/// Wire type tags shared by `Convert`, `ArrayNew`, and field layout descriptors.
/// Mirrors `z42::object::TAG_*`.
pub mod type_tag {
    pub const UNKNOWN: u8 = 0x00;
    pub const BOOL: u8 = 0x01;
    pub const I8: u8 = 0x02;
    pub const I16: u8 = 0x03;
    pub const I32: u8 = 0x04;
    pub const I64: u8 = 0x05;
    pub const U8: u8 = 0x06;
    pub const U16: u8 = 0x07;
    pub const U32: u8 = 0x08;
    pub const U64: u8 = 0x09;
    pub const F32: u8 = 0x0A;
    pub const F64: u8 = 0x0B;
    pub const CHAR: u8 = 0x0C;
    pub const STR: u8 = 0x0D;
    pub const OBJECT: u8 = 0x20;
    pub const ARRAY: u8 = 0x21;

    /// True when `tag` denotes one of the 8 primitive integer widths (`i8`..`u64`).
    #[inline]
    pub const fn is_int(tag: u8) -> bool {
        matches!(tag, I8 | I16 | I32 | I64 | U8 | U16 | U32 | U64)
    }

    /// True when `tag` denotes a primitive floating-point width (`f32` or `f64`).
    #[inline]
    pub const fn is_float(tag: u8) -> bool {
        matches!(tag, F32 | F64)
    }
}

/// Exact 16-byte `#[repr(C)]` layout mirror of Core's `object::Value`.
///
/// Byte 0 stores the discriminant (`value_tag::*`), bytes 1..8 are zero padding,
/// and bytes 8..16 store the 64-bit payload (`i64`, `f64` bits, `bool` byte,
/// `char` code point, GC handle word, or packed `(idx: u32, frame_id: u32)`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiValue {
    pub tag: u8,
    pub _pad: [u8; 7],
    pub payload: u64,
}

impl PartialEq for AbiValue {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        if self.tag != other.tag {
            return false;
        }
        match self.tag {
            value_tag::NULL => true,
            value_tag::BOOL => (self.payload as u8 != 0) == (other.payload as u8 != 0),
            value_tag::CHAR | value_tag::FUNC_REF => (self.payload as u32) == (other.payload as u32),
            _ => self.payload == other.payload,
        }
    }
}

impl Eq for AbiValue {}

impl AbiValue {
    pub const NULL: Self = Self {
        tag: value_tag::NULL,
        _pad: [0; 7],
        payload: 0,
    };

    #[inline(always)]
    pub const fn from_i64(v: i64) -> Self {
        Self {
            tag: value_tag::I64,
            _pad: [0; 7],
            payload: v as u64,
        }
    }

    #[inline(always)]
    pub const fn from_f64(v: f64) -> Self {
        Self {
            tag: value_tag::F64,
            _pad: [0; 7],
            payload: v.to_bits(),
        }
    }

    #[inline(always)]
    pub const fn from_bool(v: bool) -> Self {
        Self {
            tag: value_tag::BOOL,
            _pad: [0; 7],
            payload: v as u64,
        }
    }

    #[inline(always)]
    pub const fn from_char(v: char) -> Self {
        Self {
            tag: value_tag::CHAR,
            _pad: [0; 7],
            payload: v as u32 as u64,
        }
    }

    #[inline(always)]
    pub const fn is_null(self) -> bool {
        self.tag == value_tag::NULL
    }

    #[inline(always)]
    pub const fn as_i64(self) -> Option<i64> {
        if self.tag == value_tag::I64 {
            Some(self.payload as i64)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_f64(self) -> Option<f64> {
        if self.tag == value_tag::F64 {
            Some(f64::from_bits(self.payload))
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_bool(self) -> Option<bool> {
        if self.tag == value_tag::BOOL {
            Some((self.payload as u8) != 0)
        } else {
            None
        }
    }

    #[inline(always)]
    pub const fn as_char(self) -> Option<char> {
        if self.tag == value_tag::CHAR {
            char::from_u32(self.payload as u32)
        } else {
            None
        }
    }

    /// True when this value carries a heap reference that participates in GC tracing.
    #[inline(always)]
    pub const fn is_heap_ref(self) -> bool {
        matches!(
            self.tag,
            value_tag::STR
                | value_tag::ARRAY
                | value_tag::OBJECT
                | value_tag::CLOSURE
                | value_tag::BOXED_STRUCT
                | value_tag::INTERFACE_REF
        )
    }
}

// ── Engine invocation arguments, outcomes, and tier-up payloads ─────────────

/// Selects which fields of [`AbiCallArgs`] carry the call's arguments.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbiCallArgsKind {
    /// Contiguous slice `values_ptr[0..values_len]`.
    Values = 0,
    /// Indirect gather `values_ptr[indices_ptr[i]]` for `i in 0..indices_len`.
    Registers = 1,
    /// `receiver` followed by indirect gather `values_ptr[indices_ptr[i]]`.
    Receiver = 2,
}

/// Borrowed call-argument view crossing `BaselineEngineApi` / `OptimizingEngineApi`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiCallArgs {
    pub kind: AbiCallArgsKind,
    pub _pad: [u8; 7],
    pub receiver: AbiValue,
    pub values_ptr: *const AbiValue,
    pub values_len: usize,
    pub indices_ptr: *const u32,
    pub indices_len: usize,
}

impl AbiCallArgs {
    #[inline]
    pub const fn values(ptr: *const AbiValue, len: usize) -> Self {
        Self {
            kind: AbiCallArgsKind::Values,
            _pad: [0; 7],
            receiver: AbiValue::NULL,
            values_ptr: ptr,
            values_len: len,
            indices_ptr: core::ptr::null(),
            indices_len: 0,
        }
    }

    #[inline]
    pub const fn registers(
        regs_ptr: *const AbiValue,
        regs_len: usize,
        indices_ptr: *const u32,
        indices_len: usize,
    ) -> Self {
        Self {
            kind: AbiCallArgsKind::Registers,
            _pad: [0; 7],
            receiver: AbiValue::NULL,
            values_ptr: regs_ptr,
            values_len: regs_len,
            indices_ptr,
            indices_len,
        }
    }

    #[inline]
    pub const fn receiver(
        receiver: AbiValue,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        indices_ptr: *const u32,
        indices_len: usize,
    ) -> Self {
        Self {
            kind: AbiCallArgsKind::Receiver,
            _pad: [0; 7],
            receiver,
            values_ptr: regs_ptr,
            values_len: regs_len,
            indices_ptr,
            indices_len,
        }
    }
}

/// Outcome tag returned by engine execution entry points.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbiOutcomeKind {
    ReturnedVoid = 0,
    ReturnedValue = 1,
    Thrown = 2,
    Suspended = 3,
    InternalError = 4,
}

/// Managed execution result returned across engine C ABI boundaries.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbiExecOutcome {
    pub kind: AbiOutcomeKind,
    pub _pad: [u8; 7],
    pub value: AbiValue,
}

impl AbiExecOutcome {
    pub const VOID: Self = Self {
        kind: AbiOutcomeKind::ReturnedVoid,
        _pad: [0; 7],
        value: AbiValue::NULL,
    };
    pub const SUSPENDED: Self = Self {
        kind: AbiOutcomeKind::Suspended,
        _pad: [0; 7],
        value: AbiValue::NULL,
    };
    pub const INTERNAL_ERROR: Self = Self {
        kind: AbiOutcomeKind::InternalError,
        _pad: [0; 7],
        value: AbiValue::NULL,
    };

    #[inline]
    pub const fn returned(value: AbiValue) -> Self {
        Self {
            kind: AbiOutcomeKind::ReturnedValue,
            _pad: [0; 7],
            value,
        }
    }

    #[inline]
    pub const fn thrown(value: AbiValue) -> Self {
        Self {
            kind: AbiOutcomeKind::Thrown,
            _pad: [0; 7],
            value,
        }
    }
}

/// Result of a speculative tier-up / OSR handoff query.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbiTryStatus {
    /// Engine declined the handoff; caller stays on the baseline path.
    Fallthrough = 0,
    /// Engine executed the target; `out_outcome` is populated.
    Handled = 1,
}

/// Target selector for `OptimizingEngineApi::try_invoke_tiered`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbiTierTargetKind {
    /// Call-site `FnId` (`target_id`); counts toward tier-up threshold.
    SiteId = 0,
    /// Already-resolved `FuncHandle` (`target_func`); uses peek/interp-tierup policy.
    ExistingFunc = 1,
}

/// Live interpreter frame snapshot handed to `OptimizingEngineApi::try_osr`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiOsrState {
    pub regs_ptr: *const AbiValue,
    pub regs_len: usize,
    pub method_type_args: AbiOpaqueSpan,
    pub frame_id: u32,
    pub has_ref_writebacks: u8,
    pub _pad: [u8; 3],
}

/// Per-VM tiering and compiler policy passed when attaching an optimizing engine.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbiTierConfig {
    pub threshold: u32,
    pub osr_threshold: u32,
    pub interp_tierup: u32,
    pub profile: u8,
    pub debug_promote: u8,
    pub _pad: [u8; 2],
}

#[cfg(test)]
#[path = "types_tests.rs"]
mod tests;
