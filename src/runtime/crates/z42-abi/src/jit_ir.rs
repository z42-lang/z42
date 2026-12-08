//! Pure `no_std` `#[repr(C)]` JIT IR structures passed from Core to `z42-jit`
//! across [`crate::component::JitCompilerApi`].
//!
//! Every slice / pointer field (`JitByteSpan`, `JitRegSpan`, `JitPathSpan`,
//! `JitOpaqueSpan`, IC pointers, site pointers, static cell pointers) borrows
//! directly from Core's immutable module/function storage, which outlives the
//! compiled native code. `z42-jit` never links Core's Rust internals or `z42-zpkg`.

use core::ffi::c_void;

/// Current wire version of [`JitFunctionIr`].
pub const JIT_IR_VERSION: u32 = 1;

/// Borrowed UTF-8 byte slice pointing into Core's immutable module storage.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JitByteSpan {
    pub ptr: *const u8,
    pub len: usize,
}

impl JitByteSpan {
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

    /// Borrow as UTF-8 `&str` (empty string when `ptr` is null or `len == 0`).
    ///
    /// # Safety
    /// If `ptr` is non-null, it must point to `len` valid UTF-8 bytes alive for `'a`.
    #[inline]
    pub unsafe fn as_str<'a>(self) -> &'a str {
        if self.ptr.is_null() || self.len == 0 {
            return "";
        }
        let bytes = unsafe { core::slice::from_raw_parts(self.ptr, self.len) };
        unsafe { core::str::from_utf8_unchecked(bytes) }
    }
}

/// Borrowed slice of `u32` register indices pointing into Core's immutable IR.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JitRegSpan {
    pub ptr: *const u32,
    pub len: usize,
}

impl JitRegSpan {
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
    /// If `ptr` is non-null, it must point to `len` initialized `u32` elements alive for `'a`.
    #[inline]
    pub unsafe fn as_slice<'a>(self) -> &'a [u32] {
        if self.ptr.is_null() || self.len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
    }
}

/// Borrowed slice of `u16` struct field-path indices pointing into Core's immutable IR.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JitPathSpan {
    pub ptr: *const u16,
    pub len: usize,
}

impl JitPathSpan {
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
}

/// Opaque borrowed slice (e.g., Core's `&[String]` for `method_type_args` / `Typeof.type_args`)
/// passed straight through to Core's runtime helpers as `(ptr, len)` constants.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JitOpaqueSpan {
    pub ptr: *const c_void,
    pub len: usize,
}

impl JitOpaqueSpan {
    pub const EMPTY: Self = Self {
        ptr: core::ptr::null(),
        len: 0,
    };
}

/// Static register IR type tag (exact mirror of `z42_zpkg::IrType`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum JitIrType {
    #[default]
    Unknown = 0,
    I8 = 1,
    I16 = 2,
    I32 = 3,
    I64 = 4,
    U8 = 5,
    U16 = 6,
    U32 = 7,
    U64 = 8,
    F32 = 9,
    F64 = 10,
    Bool = 11,
    Char = 12,
    Str = 13,
    Ref = 14,
    Void = 15,
}

impl JitIrType {
    #[inline]
    pub const fn is_integer(self) -> bool {
        matches!(
            self,
            Self::I8
                | Self::I16
                | Self::I32
                | Self::I64
                | Self::U8
                | Self::U16
                | Self::U32
                | Self::U64
        )
    }
}

/// Pre-classified inline string intrinsic on a `Call` or `VCall` site.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum JitStrIntrinsic {
    #[default]
    None = 0,
    Length = 1,
    CharAt = 2,
}

/// Pre-resolved direct scalar field getter metadata baked into a `Call` site.
/// `entry` is null when the site is not an inlineable direct field reader.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JitDirectFieldReader {
    pub entry: *const c_void,
    pub ready: *const c_void,
    pub epoch: *const c_void,
    pub ambiguous: *const c_void,
}

impl JitDirectFieldReader {
    pub const NONE: Self = Self {
        entry: core::ptr::null(),
        ready: core::ptr::null(),
        epoch: core::ptr::null(),
        ambiguous: core::ptr::null(),
    };
}

/// Compiler options passed at `JitCompilerApi::create` time.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct JitCompilerConfig {
    pub profile: u8,
    pub debug_promote: u8,
    pub _reserved: [u8; 6],
}

/// One translatable SSA instruction in pure `#[repr(C, u8)]` layout.
///
/// Core rejects untranslatable functions before lowering into [`JitFunctionIr`],
/// so every variant here is handled by `z42-jit`'s Cranelift translator.
#[repr(C, u8)]
#[derive(Clone, Copy, Debug)]
pub enum JitInsn {
    // ── Value ───────────────────────────────────────────────────────────────
    ConstStr { dst: u32, idx: u32 } = 0,
    ConstI32 { dst: u32, val: i32 } = 1,
    ConstI64 { dst: u32, val: i64 } = 2,
    ConstF64 { dst: u32, val: f64 } = 3,
    ConstBool { dst: u32, val: u8 } = 4,
    ConstChar { dst: u32, val: u32 } = 5,
    ConstNull { dst: u32 } = 6,
    Copy { dst: u32, src: u32 } = 7,
    StrConcat { dst: u32, a: u32, b: u32 } = 8,
    ToStr { dst: u32, src: u32 } = 9,

    // ── Arith / Logic / Bitwise ─────────────────────────────────────────────
    Add { dst: u32, a: u32, b: u32 } = 10,
    Sub { dst: u32, a: u32, b: u32 } = 11,
    Mul { dst: u32, a: u32, b: u32 } = 12,
    Div { dst: u32, a: u32, b: u32 } = 13,
    Rem { dst: u32, a: u32, b: u32 } = 14,
    And { dst: u32, a: u32, b: u32 } = 15,
    Or { dst: u32, a: u32, b: u32 } = 16,
    Not { dst: u32, src: u32 } = 17,
    Neg { dst: u32, src: u32 } = 18,
    BitAnd { dst: u32, a: u32, b: u32 } = 19,
    BitOr { dst: u32, a: u32, b: u32 } = 20,
    BitXor { dst: u32, a: u32, b: u32 } = 21,
    BitNot { dst: u32, src: u32 } = 22,
    Shl { dst: u32, a: u32, b: u32 } = 23,
    Shr { dst: u32, a: u32, b: u32 } = 24,

    // ── Compare ─────────────────────────────────────────────────────────────
    Eq { dst: u32, a: u32, b: u32 } = 25,
    Ne { dst: u32, a: u32, b: u32 } = 26,
    Lt { dst: u32, a: u32, b: u32 } = 27,
    Le { dst: u32, a: u32, b: u32 } = 28,
    Gt { dst: u32, a: u32, b: u32 } = 29,
    Ge { dst: u32, a: u32, b: u32 } = 30,

    // ── Convert ─────────────────────────────────────────────────────────────
    Convert { dst: u32, src: u32, to_tag: u8 } = 31,

    // ── Call / Builtin / Native / Closure ───────────────────────────────────
    Call {
        dst: u32,
        func: JitByteSpan,
        args: JitRegSpan,
        mta: JitOpaqueSpan,
        method_id: u32,
        token_ptr: *const c_void,
        linear_offset: u32,
        str_intrinsic: JitStrIntrinsic,
        direct_reader: JitDirectFieldReader,
    } = 32,
    Builtin {
        dst: u32,
        name: JitByteSpan,
        args: JitRegSpan,
        builtin_id: u32,
    } = 33,
    CallNative {
        dst: u32,
        module: JitByteSpan,
        symbol: JitByteSpan,
        args: JitRegSpan,
    } = 34,
    LoadFn {
        dst: u32,
        func: JitByteSpan,
        baked_id: u32,
        token_ptr: *const c_void,
    } = 35,
    MkClos {
        dst: u32,
        fn_name: JitByteSpan,
        captures: JitRegSpan,
        baked_id: u32,
        token_ptr: *const c_void,
    } = 36,
    CallIndirect {
        dst: u32,
        callee: u32,
        args: JitRegSpan,
        linear_offset: u32,
    } = 37,

    // ── Array ───────────────────────────────────────────────────────────────
    ArrayNew {
        dst: u32,
        size: u32,
        elem_tag: u8,
        array_type_raw: *const c_void,
        type_param_index: i32,
        type_param_kind: u8,
    } = 38,
    ArrayNewLit {
        dst: u32,
        elems: JitRegSpan,
        array_type_raw: *const c_void,
    } = 39,
    ArrayGet {
        dst: u32,
        arr: u32,
        idx: u32,
        erased: u8,
    } = 40,
    ArraySet {
        arr: u32,
        idx: u32,
        val: u32,
    } = 41,
    ArrayLen { dst: u32, arr: u32 } = 42,

    // ── Object / Field / VCall / Static ─────────────────────────────────────
    ObjNew {
        dst: u32,
        class_name: JitByteSpan,
        ctor_name: JitByteSpan,
        args: JitRegSpan,
        object_args_raw: *const c_void,
        site_ptr: *const c_void,
        ctor_known: u8,
    } = 43,
    Typeof {
        dst: u32,
        type_name: JitByteSpan,
        type_args: JitOpaqueSpan,
    } = 44,
    FieldGet {
        dst: u32,
        obj: u32,
        field_name: JitByteSpan,
        ic_ptr: *const c_void,
    } = 45,
    FieldSet {
        obj: u32,
        val: u32,
        field_name: JitByteSpan,
        ic_ptr: *const c_void,
    } = 46,
    VCall {
        dst: u32,
        obj: u32,
        method: JitByteSpan,
        args: JitRegSpan,
        mta: JitOpaqueSpan,
        ic_ptr: *const c_void,
        field_reader_entry_ptr: *const c_void,
        linear_offset: u32,
        str_intrinsic: JitStrIntrinsic,
    } = 47,
    IsInstance {
        dst: u32,
        obj: u32,
        class_name: JitByteSpan,
        type_key_ptr: *const c_void,
    } = 48,
    AsCast {
        dst: u32,
        obj: u32,
        class_name: JitByteSpan,
        type_key_ptr: *const c_void,
    } = 49,
    StaticGet {
        dst: u32,
        field: JitByteSpan,
        field_id: u32,
        cell_ptr: *const c_void,
        epoch_ptr: *const c_void,
    } = 50,
    StaticSet {
        val: u32,
        field: JitByteSpan,
        field_id: u32,
        cell_ptr: *const c_void,
        epoch_ptr: *const c_void,
    } = 51,

    // ── Structs & Generics ──────────────────────────────────────────────────
    StructAlloc {
        dst: u32,
        type_name: JitByteSpan,
        size: u32,
        site_ptr: *const c_void,
    } = 52,
    StructCopy { dst: u32, src: u32, size: u32 } = 53,
    StructCopyDynamic { dst: u32, src: u32 } = 54,
    StructFieldGetPrim {
        dst: u32,
        base: u32,
        root_type: JitByteSpan,
        path: JitPathSpan,
        kind: u8,
    } = 55,
    StructFieldSetPrim {
        base: u32,
        val: u32,
        root_type: JitByteSpan,
        path: JitPathSpan,
        kind: u8,
    } = 56,
    DefaultOf { dst: u32, param_index: u8 } = 57,
    MethodTypeArg { dst: u32, param_index: u8 } = 58,
    LoadMethodWitness { dst: u32, slot: u16 } = 59,
    MethodStructAlloc { dst: u32, param_index: u16 } = 60,
    MethodDefault { dst: u32, param_index: u8 } = 61,
}

impl JitInsn {
    /// Register written by this instruction (`dst`), or `None` for store-only opcodes.
    #[inline]
    pub const fn written_reg(&self) -> Option<u32> {
        match *self {
            Self::ConstStr { dst, .. }
            | Self::ConstI32 { dst, .. }
            | Self::ConstI64 { dst, .. }
            | Self::ConstF64 { dst, .. }
            | Self::ConstBool { dst, .. }
            | Self::ConstChar { dst, .. }
            | Self::ConstNull { dst }
            | Self::Copy { dst, .. }
            | Self::StrConcat { dst, .. }
            | Self::ToStr { dst, .. }
            | Self::Add { dst, .. }
            | Self::Sub { dst, .. }
            | Self::Mul { dst, .. }
            | Self::Div { dst, .. }
            | Self::Rem { dst, .. }
            | Self::And { dst, .. }
            | Self::Or { dst, .. }
            | Self::Not { dst, .. }
            | Self::Neg { dst, .. }
            | Self::BitAnd { dst, .. }
            | Self::BitOr { dst, .. }
            | Self::BitXor { dst, .. }
            | Self::BitNot { dst, .. }
            | Self::Shl { dst, .. }
            | Self::Shr { dst, .. }
            | Self::Eq { dst, .. }
            | Self::Ne { dst, .. }
            | Self::Lt { dst, .. }
            | Self::Le { dst, .. }
            | Self::Gt { dst, .. }
            | Self::Ge { dst, .. }
            | Self::Convert { dst, .. }
            | Self::Call { dst, .. }
            | Self::Builtin { dst, .. }
            | Self::CallNative { dst, .. }
            | Self::LoadFn { dst, .. }
            | Self::MkClos { dst, .. }
            | Self::CallIndirect { dst, .. }
            | Self::ArrayNew { dst, .. }
            | Self::ArrayNewLit { dst, .. }
            | Self::ArrayGet { dst, .. }
            | Self::ArrayLen { dst, .. }
            | Self::ObjNew { dst, .. }
            | Self::Typeof { dst, .. }
            | Self::FieldGet { dst, .. }
            | Self::VCall { dst, .. }
            | Self::IsInstance { dst, .. }
            | Self::AsCast { dst, .. }
            | Self::StaticGet { dst, .. }
            | Self::StructAlloc { dst, .. }
            | Self::StructCopy { dst, .. }
            | Self::StructCopyDynamic { dst, .. }
            | Self::StructFieldGetPrim { dst, .. }
            | Self::DefaultOf { dst, .. }
            | Self::MethodTypeArg { dst, .. }
            | Self::LoadMethodWitness { dst, .. }
            | Self::MethodStructAlloc { dst, .. }
            | Self::MethodDefault { dst, .. } => Some(dst),
            Self::ArraySet { .. }
            | Self::FieldSet { .. }
            | Self::StaticSet { .. }
            | Self::StructFieldSetPrim { .. } => None,
        }
    }
}

/// Pre-resolved block terminator (branch labels already mapped to block indices by Core).
#[repr(C, u8)]
#[derive(Clone, Copy, Debug)]
pub enum JitTerminator {
    RetVoid = 0,
    RetVal { reg: u32 } = 1,
    Br { target: u32 } = 2,
    BrCond {
        cond: u32,
        true_target: u32,
        false_target: u32,
    } = 3,
    Throw { reg: u32, linear_offset: u32 } = 4,
}

/// One basic block in [`JitFunctionIr`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JitBlock {
    pub insns_start: u32,
    pub insns_len: u32,
    pub terminator: JitTerminator,
}

/// One exception-table row with labels pre-resolved to block indices.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JitExceptionEntry {
    pub try_start_block: u32,
    pub try_end_block: u32,
    pub catch_block: u32,
    pub catch_reg: u32,
    /// `ptr.is_null()` for wildcard / untyped catch (`*` / finally).
    pub catch_type: JitByteSpan,
    pub catch_key_ptr: *const c_void,
}

/// Complete, self-contained pure C ABI function IR passed to `JitCompilerApi::compile_function`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct JitFunctionIr {
    pub abi_version: u32,
    pub struct_size: u32,
    pub name: JitByteSpan,
    pub max_reg: u32,
    pub reg_types_ptr: *const JitIrType,
    pub reg_types_len: usize,
    pub blocks_ptr: *const JitBlock,
    pub blocks_len: usize,
    pub insns_ptr: *const JitInsn,
    pub insns_len: usize,
    pub exceptions_ptr: *const JitExceptionEntry,
    pub exceptions_len: usize,
    /// Null when generational barrier bytes are unavailable (disables inline ref field stores).
    pub barrier_mode_ptr: *const c_void,
    pub barrier_promo_ptr: *const c_void,
}

impl JitFunctionIr {
    /// Borrow the static register-type slice.
    ///
    /// # Safety
    /// `reg_types_ptr` must be valid for `reg_types_len` elements if non-null.
    #[inline]
    pub unsafe fn reg_types(&self) -> &[JitIrType] {
        if self.reg_types_ptr.is_null() || self.reg_types_len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.reg_types_ptr, self.reg_types_len) }
    }

    /// Borrow the basic-block slice.
    ///
    /// # Safety
    /// `blocks_ptr` must be valid for `blocks_len` elements if non-null.
    #[inline]
    pub unsafe fn blocks(&self) -> &[JitBlock] {
        if self.blocks_ptr.is_null() || self.blocks_len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.blocks_ptr, self.blocks_len) }
    }

    /// Borrow the flat instruction slice.
    ///
    /// # Safety
    /// `insns_ptr` must be valid for `insns_len` elements if non-null.
    #[inline]
    pub unsafe fn insns(&self) -> &[JitInsn] {
        if self.insns_ptr.is_null() || self.insns_len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.insns_ptr, self.insns_len) }
    }

    /// Borrow the exception-table slice.
    ///
    /// # Safety
    /// `exceptions_ptr` must be valid for `exceptions_len` elements if non-null.
    #[inline]
    pub unsafe fn exceptions(&self) -> &[JitExceptionEntry] {
        if self.exceptions_ptr.is_null() || self.exceptions_len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.exceptions_ptr, self.exceptions_len) }
    }
}

#[cfg(test)]
#[path = "jit_ir_tests.rs"]
mod tests;
