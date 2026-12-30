//! Engine-neutral pure `no_std` `#[repr(C)]` flat bytecode IR shared by Core
//! and execution engine components (`z42-interp`, `z42-jit`).
//!
//! Core lowers decoded `z42-zpkg` functions lazily into [`IrFunction`] once and
//! caches the flat slice backing it. Every span and IC/site pointer borrows
//! directly from Core's immutable module/function storage, which outlives
//! execution and compiled native code. Tier 2 engines never link `z42-zpkg` or
//! Core's Rust internals.

use core::ffi::c_void;

pub use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiU16Span, AbiU32Span};

/// Current wire version of [`IrFunction`].
pub const IR_VERSION: u32 = 5;

/// Exact mirror of `z42_zpkg::ir::METHOD_FLAG_SRET`: function returns a value struct
/// via hidden sret slot at register `param_count`.
pub const IR_METHOD_FLAG_SRET: u32 = 1 << 3;

/// Core may fold a virtual call to this target. A routing hint only, outside
/// the serialized u8 method flags. Core always rechecks the resolved target.
pub const IR_METHOD_FLAG_VCALL_FORWARD: u32 = 1 << 8;

/// Instance, non-varargs, non-generic method with no `NoInlining`/`NoOptimization`/`Sret`
/// flags and no exception table — eligible for pure field-expression inline specialization.
pub const IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE: u32 = 1 << 9;

/// Static register IR type tag (exact mirror of `z42_zpkg::IrType`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum IrType {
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

impl IrType {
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
pub enum IrStrIntrinsic {
    #[default]
    None = 0,
    Length = 1,
    CharAt = 2,
    ByteLength = 3,
    IndexOf = 4,
    ByteAt = 5,
    FromUtf8 = 6,
}

/// Pre-resolved direct scalar field getter metadata baked into a `Call` site.
/// `entry` is null when the site is not an inlineable direct field reader.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct IrDirectFieldReader {
    pub entry: *const c_void,
    pub ready: *const c_void,
    pub epoch: *const c_void,
    pub ambiguous: *const c_void,
}

impl IrDirectFieldReader {
    pub const NONE: Self = Self {
        entry: core::ptr::null(),
        ready: core::ptr::null(),
        epoch: core::ptr::null(),
        ambiguous: core::ptr::null(),
    };
}

/// Bit flags on [`IrCallSite::guarded_exclude`] recording which inline guarded-IC shapes
/// have been statically ruled out for a known direct callee during IR lowering.
/// `0` leaves all shapes eligible (unknown callee or synthetic test site).
pub const GUARDED_EXCLUDE_APPEND: u8 = 1 << 0;
pub const GUARDED_EXCLUDE_INDEX_GET: u8 = 1 << 1;
pub const GUARDED_EXCLUDE_FIELD_GET: u8 = 1 << 2;
pub const GUARDED_EXCLUDE_KEY_GET: u8 = 1 << 3;
pub const GUARDED_EXCLUDE_ALL: u8 = GUARDED_EXCLUDE_APPEND
    | GUARDED_EXCLUDE_INDEX_GET
    | GUARDED_EXCLUDE_FIELD_GET
    | GUARDED_EXCLUDE_KEY_GET;

/// Out-of-line metadata for [`IrInsn::Call`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct IrCallSite {
    pub func: AbiStr,
    pub args: AbiU32Span,
    pub mta: AbiOpaqueSpan,
    pub token_ptr: *const c_void,
    pub direct_reader: IrDirectFieldReader,
    pub method_id: u32,
    pub linear_offset: u32,
    pub has_forwarded_mta: u8,
    pub str_intrinsic: IrStrIntrinsic,
    pub guarded_exclude: u8,
    pub _pad: [u8; 5],
}

/// Out-of-line metadata for [`IrInsn::VCall`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct IrVCallSite {
    pub method: AbiStr,
    pub args: AbiU32Span,
    pub mta: AbiOpaqueSpan,
    pub ic_ptr: *const c_void,
    pub field_reader_entry_ptr: *const c_void,
    pub linear_offset: u32,
    pub has_forwarded_mta: u8,
    pub str_intrinsic: IrStrIntrinsic,
    pub _pad: [u8; 2],
}

/// Out-of-line metadata for cold/wide instructions whose payloads exceed 24 bytes.
#[repr(C, u8)]
#[derive(Clone, Copy, Debug)]
pub enum IrAuxSite {
    Builtin {
        name: AbiStr,
        args: AbiU32Span,
        builtin_id: u32,
    } = 0,
    CallNative {
        module: AbiStr,
        type_name: AbiStr,
        symbol: AbiStr,
        args: AbiU32Span,
        linear_offset: u32,
    } = 1,
    LoadFn {
        func: AbiStr,
        baked_id: u32,
        token_ptr: *const c_void,
    } = 2,
    MkClos {
        fn_name: AbiStr,
        captures: AbiU32Span,
        baked_id: u32,
        token_ptr: *const c_void,
    } = 3,
    CallIndirect {
        args: AbiU32Span,
        linear_offset: u32,
    } = 4,
    ArrayNew {
        elem_tag: u8,
        stack_alloc: u8,
        type_param_kind: u8,
        type_param_index: i32,
        array_type_raw: *const c_void,
    } = 5,
    ArrayNewLit {
        elems: AbiU32Span,
        stack_alloc: u8,
        array_type_raw: *const c_void,
    } = 6,
    ObjNew {
        class_name: AbiStr,
        ctor_name: AbiStr,
        args: AbiU32Span,
        object_args_raw: *const c_void,
        site_ptr: *const c_void,
        ctor_known: u8,
        stack_alloc: u8,
    } = 7,
    Typeof {
        type_name: AbiStr,
        type_args: AbiOpaqueSpan,
    } = 8,
    TypeCheck {
        class_name: AbiStr,
        type_key_ptr: *const c_void,
    } = 9,
    StaticField {
        field: AbiStr,
        field_id: u32,
        token_ptr: *const c_void,
    } = 10,
    StructAlloc {
        type_name: AbiStr,
        size: u32,
        site_ptr: *const c_void,
    } = 11,
    StructFieldPrim {
        root_type: AbiStr,
        path: AbiU16Span,
        cache_ptr: *const c_void,
        kind: u8,
    } = 12,
    CallNativeVtable {
        slot: u32,
        args: AbiU32Span,
        linear_offset: u32,
    } = 13,
}

/// Compiler options passed when creating a native compiler instance.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct IrCompilerConfig {
    pub profile: u8,
    pub debug_promote: u8,
    pub _reserved: [u8; 6],
}

/// One SSA instruction in compact 32-byte `#[repr(C, u8)]` layout covering the complete
/// z42 bytecode opcode set (consumed by both `z42-interp` and `z42-jit`).
///
/// Hot inline operands (`dst`, source regs, `ic_ptr`, `cell_ptr`/`epoch_ptr`) stay directly
/// inside the 32-byte instruction; cold or wide payloads live in typed side tables on
/// [`IrFunction`] indexed by `site` / `name_idx`.
#[repr(C, u8)]
#[derive(Clone, Copy, Debug)]
pub enum IrInsn {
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
    Call { dst: u32, site: u32 } = 32,
    Builtin { dst: u32, site: u32 } = 33,
    CallNative { dst: u32, site: u32 } = 34,
    LoadFn { dst: u32, site: u32 } = 35,
    MkClos { dst: u32, site: u32 } = 36,
    CallIndirect { dst: u32, callee: u32, site: u32 } = 37,

    // ── Array ───────────────────────────────────────────────────────────────
    ArrayNew { dst: u32, size: u32, site: u32 } = 38,
    ArrayNewLit { dst: u32, site: u32 } = 39,
    ArrayGet { dst: u32, arr: u32, idx: u32, erased: u8 } = 40,
    ArraySet { arr: u32, idx: u32, val: u32 } = 41,
    ArrayLen { dst: u32, arr: u32 } = 42,

    // ── Object / Field / VCall / Static ─────────────────────────────────────
    ObjNew { dst: u32, site: u32 } = 43,
    Typeof { dst: u32, site: u32 } = 44,
    FieldGet { dst: u32, obj: u32, ic_ptr: *const c_void, name_idx: u32 } = 45,
    FieldSet { obj: u32, val: u32, ic_ptr: *const c_void, name_idx: u32 } = 46,
    VCall { dst: u32, obj: u32, site: u32 } = 47,
    IsInstance { dst: u32, obj: u32, site: u32 } = 48,
    AsCast { dst: u32, obj: u32, site: u32 } = 49,
    StaticGet { dst: u32, site: u32, cell_ptr: *const c_void, epoch_ptr: *const c_void } = 50,
    StaticSet { val: u32, site: u32, cell_ptr: *const c_void, epoch_ptr: *const c_void } = 51,

    // ── Structs & Generics ──────────────────────────────────────────────────
    StructAlloc { dst: u32, site: u32 } = 52,
    StructCopy { dst: u32, src: u32, size: u32 } = 53,
    StructCopyDynamic { dst: u32, src: u32 } = 54,
    StructFieldGetPrim { dst: u32, base: u32, site: u32 } = 55,
    StructFieldSetPrim { base: u32, val: u32, site: u32 } = 56,
    DefaultOf { dst: u32, param_index: u8 } = 57,
    MethodTypeArg { dst: u32, param_index: u8 } = 58,
    LoadMethodWitness { dst: u32, slot: u16 } = 59,
    MethodStructAlloc { dst: u32, param_index: u16 } = 60,
    MethodDefault { dst: u32, param_index: u8 } = 61,

    // ── Address-of & Native Pinning (baseline engine) ───────────────────────
    LoadLocalAddr { dst: u32, slot: u32 } = 62,
    LoadElemAddr { dst: u32, arr: u32, idx: u32 } = 63,
    LoadFieldAddr { dst: u32, obj: u32, name_idx: u32 } = 64,
    CallNativeVtable { dst: u32, obj: u32, site: u32 } = 65,
    PinPtr { dst: u32, src: u32 } = 66,
    UnpinPtr { view: u32 } = 67,
}

const _: () = assert!(core::mem::size_of::<IrInsn>() <= 32);

impl IrInsn {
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
            | Self::MethodDefault { dst, .. }
            | Self::LoadLocalAddr { dst, .. }
            | Self::LoadElemAddr { dst, .. }
            | Self::LoadFieldAddr { dst, .. }
            | Self::CallNativeVtable { dst, .. }
            | Self::PinPtr { dst, .. } => Some(dst),
            Self::ArraySet { .. }
            | Self::FieldSet { .. }
            | Self::StaticSet { .. }
            | Self::StructFieldSetPrim { .. }
            | Self::UnpinPtr { .. } => None,
        }
    }
}

/// Pre-resolved block terminator (branch labels already mapped to block indices by Core).
#[repr(C, u8)]
#[derive(Clone, Copy, Debug)]
pub enum IrTerm {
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

/// One basic block in [`IrFunction`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct IrBlock {
    pub insns_start: u32,
    pub insns_len: u32,
    pub terminator: IrTerm,
}

/// One exception-table row with labels pre-resolved to block indices.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct IrException {
    pub try_start_block: u32,
    pub try_end_block: u32,
    pub catch_block: u32,
    pub catch_reg: u32,
    /// `ptr.is_null()` for wildcard / untyped catch (`*` / finally).
    pub catch_type: AbiStr,
    pub catch_key_ptr: *const c_void,
}

/// Complete, self-contained pure C ABI function IR shared by Core, `z42-interp`, and `z42-jit`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct IrFunction {
    pub abi_version: u32,
    pub struct_size: u32,
    pub name: AbiStr,
    pub owner_type: AbiStr,
    pub max_reg: u32,
    pub param_count: u32,
    pub method_flags: u32,
    /// Folded `[Native]` builtin token (`UNRESOLVED` if not a forwarder).
    pub forward_token: u32,
    /// `1` if this function is eligible for direct scalar field-reader short-circuiting.
    pub has_direct_field_reader: u8,
    pub _pad: [u8; 3],
    pub reg_types_ptr: *const IrType,
    pub reg_types_len: usize,
    pub blocks_ptr: *const IrBlock,
    pub blocks_len: usize,
    pub insns_ptr: *const IrInsn,
    pub insns_len: usize,
    pub exceptions_ptr: *const IrException,
    pub exceptions_len: usize,
    pub call_sites_ptr: *const IrCallSite,
    pub call_sites_len: usize,
    pub vcall_sites_ptr: *const IrVCallSite,
    pub vcall_sites_len: usize,
    pub aux_sites_ptr: *const IrAuxSite,
    pub aux_sites_len: usize,
    pub strs_ptr: *const AbiStr,
    pub strs_len: usize,
    /// Process-stable `*const AtomicU32` (`Function::call_init_ready`) for inline barrier skip.
    pub call_init_ready_ptr: *const c_void,
    /// Process-stable `*const AtomicU32` (`CctorRegistry::barrier_epoch`) for inline barrier skip.
    pub barrier_epoch_ptr: *const c_void,
    /// Process-stable `*const AtomicBool` (`FunctionRegistry::symbol_ambiguity`) for inline check.
    pub symbol_ambiguity_ptr: *const c_void,
    /// Null when generational barrier bytes are unavailable (disables inline ref field stores).
    pub barrier_mode_ptr: *const c_void,
    pub barrier_promo_ptr: *const c_void,
    /// Process-unique monotonic identifier for this lowered IR instance (0 = uncached/ephemeral).
    pub ir_id: u64,
}

impl IrFunction {
    pub const EMPTY: Self = Self {
        abi_version: 0,
        struct_size: 0,
        name: AbiStr::EMPTY,
        owner_type: AbiStr::EMPTY,
        max_reg: 0,
        param_count: 0,
        method_flags: 0,
        forward_token: u32::MAX,
        has_direct_field_reader: 0,
        _pad: [0; 3],
        reg_types_ptr: core::ptr::null(),
        reg_types_len: 0,
        blocks_ptr: core::ptr::null(),
        blocks_len: 0,
        insns_ptr: core::ptr::null(),
        insns_len: 0,
        exceptions_ptr: core::ptr::null(),
        exceptions_len: 0,
        call_sites_ptr: core::ptr::null(),
        call_sites_len: 0,
        vcall_sites_ptr: core::ptr::null(),
        vcall_sites_len: 0,
        aux_sites_ptr: core::ptr::null(),
        aux_sites_len: 0,
        strs_ptr: core::ptr::null(),
        strs_len: 0,
        call_init_ready_ptr: core::ptr::null(),
        barrier_epoch_ptr: core::ptr::null(),
        symbol_ambiguity_ptr: core::ptr::null(),
        barrier_mode_ptr: core::ptr::null(),
        barrier_promo_ptr: core::ptr::null(),
        ir_id: 0,
    };

    /// Borrow the static register-type slice.
    ///
    /// # Safety
    /// `reg_types_ptr` must be valid for `reg_types_len` elements if non-null.
    #[inline]
    pub unsafe fn reg_types(&self) -> &[IrType] {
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
    pub unsafe fn blocks(&self) -> &[IrBlock] {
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
    pub unsafe fn insns(&self) -> &[IrInsn] {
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
    pub unsafe fn exceptions(&self) -> &[IrException] {
        if self.exceptions_ptr.is_null() || self.exceptions_len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.exceptions_ptr, self.exceptions_len) }
    }

    /// Borrow the out-of-line `Call` site table.
    ///
    /// # Safety
    /// `call_sites_ptr` must be valid for `call_sites_len` elements if non-null.
    #[inline]
    pub unsafe fn call_sites(&self) -> &[IrCallSite] {
        if self.call_sites_ptr.is_null() || self.call_sites_len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.call_sites_ptr, self.call_sites_len) }
    }

    /// Borrow the out-of-line `VCall` site table.
    ///
    /// # Safety
    /// `vcall_sites_ptr` must be valid for `vcall_sites_len` elements if non-null.
    #[inline]
    pub unsafe fn vcall_sites(&self) -> &[IrVCallSite] {
        if self.vcall_sites_ptr.is_null() || self.vcall_sites_len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.vcall_sites_ptr, self.vcall_sites_len) }
    }

    /// Borrow the out-of-line auxiliary site table.
    ///
    /// # Safety
    /// `aux_sites_ptr` must be valid for `aux_sites_len` elements if non-null.
    #[inline]
    pub unsafe fn aux_sites(&self) -> &[IrAuxSite] {
        if self.aux_sites_ptr.is_null() || self.aux_sites_len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.aux_sites_ptr, self.aux_sites_len) }
    }

    /// Borrow the out-of-line field/member name table.
    ///
    /// # Safety
    /// `strs_ptr` must be valid for `strs_len` elements if non-null.
    #[inline]
    pub unsafe fn strs(&self) -> &[AbiStr] {
        if self.strs_ptr.is_null() || self.strs_len == 0 {
            return &[];
        }
        unsafe { core::slice::from_raw_parts(self.strs_ptr, self.strs_len) }
    }
}

#[cfg(test)]
#[path = "ir_tests.rs"]
mod tests;
