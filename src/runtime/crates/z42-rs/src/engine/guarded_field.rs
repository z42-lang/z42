//! Shared tag-guarded field getter recognition and execution over flat
//! [`crate::engine::ir::IrFunction`] and [`crate::engine::layout::VmLayout`].
//!
//! Recognizes 1-arg (`this`) tagged-union accessors and predicates:
//! - `return this.tag == K;` / `return this.tag != K;`
//! - `if (this.tag != K) throw ...; return this.val;`
//! - `if (this.tag != K) throw ...; return this.val != 0;`
//!
//! Used by `z42-jit` (and usable by `z42-interp`) so methods such as
//! `JsonValue.AsLong`, `AsBool`, `AsString`, `Length`, and `Is*` execute
//! inline with zero callee frame and exact fallback semantics on tag mismatch.

use core::ffi::c_void;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};

use crate::engine::append::MONO_EMPTY;
#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
use crate::engine::append::{match_field_ic_tid, object_header_and_tid_payload};
use crate::engine::index_get::match_leading_tag_guard;
use crate::engine::ir::{IrBlock, IrFunction, IrInsn, IrTerm};
use crate::engine::layout::VmLayout;
use crate::engine::scalar::reg_is_u64;
use z42_abi::types::{value_tag, AbiValue};

pub const GUARDED_FIELD_OP_LOAD: u8 = 0;
pub const GUARDED_FIELD_OP_LOAD_NE_ZERO: u8 = 1;
pub const GUARDED_FIELD_OP_TAG_EQ: u8 = 2;
pub const GUARDED_FIELD_OP_TAG_NE: u8 = 3;

/// A 1-arg (`this`) tag-guarded field getter or tag predicate.
#[derive(Debug)]
pub struct GuardedFieldGet {
    pub tag_ic: *const c_void,
    pub val_ic: *const c_void,
    pub expected: i32,
    pub op: u8,
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    fast_mono: AtomicU64,
    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    fast_meta: AtomicU64,
}

// SAFETY: `tag_ic` and `val_ic` reference Core's immutable `ResolvedTokens` entries
// owned by the module for the lifetime of the VM; `fast_mono`/`fast_meta` are atomics.
unsafe impl Send for GuardedFieldGet {}
unsafe impl Sync for GuardedFieldGet {}

impl GuardedFieldGet {
    #[inline]
    pub const fn new(tag_ic: *const c_void, val_ic: *const c_void, expected: i32, op: u8) -> Self {
        Self {
            tag_ic,
            val_ic,
            expected,
            op,
            #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
            fast_mono: AtomicU64::new(MONO_EMPTY),
            #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
            fast_meta: AtomicU64::new(0),
        }
    }

    /// Read the cached `(mono, meta)` pair for inline JIT IC publishing.
    /// - `mono`: `(tid << 32) | (tag_off << 16) | val_off`, or `MONO_EMPTY`
    /// - `meta`: `(op << 40) | (val_kind << 32) | (expected as u32)`
    #[inline]
    pub fn fast_mono_and_meta(&self) -> (u64, u64) {
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            let mono = self.fast_mono.load(Ordering::Acquire);
            if mono == MONO_EMPTY || mono == 0 {
                return (MONO_EMPTY, 0);
            }
            (mono, self.fast_meta.load(Ordering::Relaxed))
        }
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            (MONO_EMPTY, 0)
        }
    }

    /// Recognize a 1-arg (`this`) tag predicate or tag-guarded field getter from flat IR.
    pub fn from_ir(ir: &IrFunction, reg_count: u32) -> Option<Self> {
        let disallowed_flags = ir.method_flags & !crate::engine::ir::IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE;
        if ir.param_count != 1 || ir.exceptions_len != 0 || disallowed_flags != 0 || ir.blocks_len == 0
        {
            return None;
        }
        let reg_types = unsafe { ir.reg_types() };
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let body = |b: &IrBlock| {
            insns
                .get(b.insns_start as usize..)?
                .get(..b.insns_len as usize)
        };
        let valid_tmp = |r: u32| r >= 1 && r < reg_count;

        // Shape 1: single-block `return this.tag == K;` / `return this.tag != K;`.
        let b0 = blocks.first()?;
        if let IrTerm::RetVal { reg: ret_reg } = b0.terminator {
            let [IrInsn::FieldGet {
                dst: tag_reg,
                obj: 0,
                ic_ptr: tag_ic,
                ..
            }, const_insn, cmp_insn] = body(b0)?
            else {
                return None;
            };
            if !valid_tmp(*tag_reg) || reg_is_u64(reg_types, *tag_reg) {
                return None;
            }
            let (k_reg, expected) = match *const_insn {
                IrInsn::ConstI32 { dst, val } => (dst, val),
                IrInsn::ConstI64 { dst, val } => (dst, i32::try_from(val).ok()?),
                _ => return None,
            };
            if !valid_tmp(k_reg) {
                return None;
            }
            let (cmp_dst, op) = match *cmp_insn {
                IrInsn::Eq { dst, a, b }
                    if (a == *tag_reg && b == k_reg) || (a == k_reg && b == *tag_reg) =>
                {
                    (dst, GUARDED_FIELD_OP_TAG_EQ)
                }
                IrInsn::Ne { dst, a, b }
                    if (a == *tag_reg && b == k_reg) || (a == k_reg && b == *tag_reg) =>
                {
                    (dst, GUARDED_FIELD_OP_TAG_NE)
                }
                _ => return None,
            };
            if cmp_dst != ret_reg || !valid_tmp(cmp_dst) {
                return None;
            }
            return Some(Self::new(*tag_ic, core::ptr::null(), expected, op));
        }

        // Shape 2 / 3: leading `if (this.tag != K) { throw ...; }` followed by value return block.
        let (tag_ic, expected, next_idx) =
            match_leading_tag_guard(blocks, body, reg_types, valid_tmp)?;
        let tail = blocks.get(next_idx as usize)?;
        let IrTerm::RetVal { reg: ret_reg } = tail.terminator else {
            return None;
        };
        let tail_insns = body(tail)?;
        if let [IrInsn::FieldGet {
            dst: val_reg,
            obj: 0,
            ic_ptr: val_ic,
            ..
        }] = tail_insns
        {
            if *val_reg == ret_reg && valid_tmp(*val_reg) && !reg_is_u64(reg_types, *val_reg) {
                return Some(Self::new(tag_ic, *val_ic, expected, GUARDED_FIELD_OP_LOAD));
            }
        } else if let [IrInsn::FieldGet {
            dst: val_reg,
            obj: 0,
            ic_ptr: val_ic,
            ..
        }, zero_insn, IrInsn::Ne { dst: cmp_dst, a, b }] = tail_insns
        {
            let zero_reg = match *zero_insn {
                IrInsn::ConstI32 { dst, val: 0 } | IrInsn::ConstI64 { dst, val: 0 } => dst,
                _ => return None,
            };
            let matches_pair =
                (*a == *val_reg && *b == zero_reg) || (*a == zero_reg && *b == *val_reg);
            if matches_pair
                && *cmp_dst == ret_reg
                && valid_tmp(*val_reg)
                && valid_tmp(zero_reg)
                && valid_tmp(*cmp_dst)
                && !reg_is_u64(reg_types, *val_reg)
            {
                return Some(Self::new(
                    tag_ic,
                    *val_ic,
                    expected,
                    GUARDED_FIELD_OP_LOAD_NE_ZERO,
                ));
            }
        }
        None
    }

    /// Execute the guarded field read directly on `regs`.
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - `regs` must be rooted in the active frame.
    #[inline]
    pub unsafe fn try_get(
        &self,
        layout: &VmLayout,
        regs: &[AbiValue],
        args: &[u32],
    ) -> Option<AbiValue> {
        let &[receiver] = args else {
            return None;
        };
        let &obj = regs.get(receiver as usize)?;
        unsafe { self.try_get_value(layout, obj) }
    }

    /// Execute the guarded field read directly on a pre-fetched receiver `obj`.
    ///
    /// # Safety
    /// - `layout` must be the validated [`VmLayout`] of the active VM.
    /// - `obj` must be rooted in the active frame.
    #[inline]
    pub unsafe fn try_get_value(&self, layout: &VmLayout, obj: AbiValue) -> Option<AbiValue> {
        #[cfg(not(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little"))))]
        {
            let _ = (layout, obj);
            None
        }
        #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
        {
            if obj.tag != value_tag::OBJECT {
                return None;
            }
            let Some((hdr, tid)) = (unsafe { object_header_and_tid_payload(layout, obj.payload) })
            else {
                return None;
            };
            let fields = unsafe { hdr.offset(layout.obj_fields_offset as isize) };

            let mono = self.fast_mono.load(Ordering::Acquire);
            if mono != 0 && mono != MONO_EMPTY && (mono >> 32) as u32 == tid {
                let meta = self.fast_meta.load(Ordering::Relaxed);
                let tag_off = ((mono >> 16) & 0xFFFF) as usize;
                let val_off = (mono & 0xFFFF) as usize;
                let val_kind = ((meta >> 32) & 0xFF) as u8;
                return unsafe {
                    exec_at_offsets(layout, fields, tag_off, val_off, val_kind, self.expected, self.op)
                };
            }

            unsafe { self.try_get_slow(layout, fields, tid) }
        }
    }

    #[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
    #[cold]
    unsafe fn try_get_slow(
        &self,
        layout: &VmLayout,
        fields: *const u8,
        tid: u32,
    ) -> Option<AbiValue> {
        let (tag_kind, tag_off) = unsafe { match_field_ic_tid(layout, tid, self.tag_ic)? };
        if tag_kind != layout.field_tag_i32 || tag_off > usize::from(u16::MAX) {
            return None;
        }
        let (val_kind, val_off) = if self.op == GUARDED_FIELD_OP_TAG_EQ || self.op == GUARDED_FIELD_OP_TAG_NE
        {
            (0u8, 0usize)
        } else {
            let (vk, vo) = unsafe { match_field_ic_tid(layout, tid, self.val_ic)? };
            if vo > usize::from(u16::MAX) {
                return None;
            }
            if self.op == GUARDED_FIELD_OP_LOAD_NE_ZERO && vk != layout.field_tag_i32 {
                return None;
            }
            let supported = vk == layout.field_tag_i32
                || vk == layout.field_tag_i64
                || vk == layout.field_tag_f64
                || vk == layout.field_tag_bool
                || vk == layout.field_loc_kind_ref;
            if !supported {
                return None;
            }
            (vk, vo)
        };

        let result = unsafe {
            exec_at_offsets(layout, fields, tag_off, val_off, val_kind, self.expected, self.op)?
        };
        let mono = ((tid as u64) << 32) | ((tag_off as u64) << 16) | (val_off as u64);
        let meta = (u64::from(self.op) << 40)
            | (u64::from(val_kind) << 32)
            | u64::from(self.expected as u32);
        self.fast_meta.store(meta, Ordering::Relaxed);
        self.fast_mono.store(mono, Ordering::Release);
        Some(result)
    }
}

#[cfg(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")))]
#[inline(always)]
unsafe fn exec_at_offsets(
    layout: &VmLayout,
    fields: *const u8,
    tag_off: usize,
    val_off: usize,
    val_kind: u8,
    expected: i32,
    op: u8,
) -> Option<AbiValue> {
    let actual_tag =
        unsafe { (&*fields.add(tag_off).cast::<AtomicU32>()).load(Ordering::Relaxed) } as i32;
    if op == GUARDED_FIELD_OP_TAG_EQ {
        return Some(AbiValue::from_bool(actual_tag == expected));
    }
    if op == GUARDED_FIELD_OP_TAG_NE {
        return Some(AbiValue::from_bool(actual_tag != expected));
    }
    if actual_tag != expected {
        return None;
    }
    if op == GUARDED_FIELD_OP_LOAD_NE_ZERO {
        let v =
            unsafe { (&*fields.add(val_off).cast::<AtomicU32>()).load(Ordering::Relaxed) } as i32;
        return Some(AbiValue::from_bool(v != 0));
    }
    if val_kind == layout.field_tag_i32 {
        let v =
            unsafe { (&*fields.add(val_off).cast::<AtomicU32>()).load(Ordering::Relaxed) } as i32;
        return Some(AbiValue::from_i64(i64::from(v)));
    }
    if val_kind == layout.field_tag_i64 {
        let v = unsafe { (&*fields.add(val_off).cast::<AtomicU64>()).load(Ordering::Relaxed) };
        return Some(AbiValue::from_i64(v as i64));
    }
    if val_kind == layout.field_tag_f64 {
        let v = unsafe { (&*fields.add(val_off).cast::<AtomicU64>()).load(Ordering::Relaxed) };
        return Some(AbiValue {
            tag: value_tag::F64,
            _pad: [0; 7],
            payload: v,
        });
    }
    if val_kind == layout.field_tag_bool {
        let v = unsafe { (&*fields.add(val_off).cast::<AtomicU8>()).load(Ordering::Relaxed) };
        return Some(AbiValue::from_bool(v != 0));
    }
    if val_kind == layout.field_loc_kind_ref {
        let raw = unsafe { (&*fields.add(val_off).cast::<AtomicU64>()).load(Ordering::Acquire) };
        let rk = (raw & layout.ref_word_kind_mask) as usize;
        let tag = unsafe { *layout.kind_to_value_tag_ptr.add(rk) };
        if tag != layout.ref_word_slow_path_tag {
            return Some(AbiValue {
                tag,
                _pad: [0; 7],
                payload: raw & !layout.ref_word_kind_mask,
            });
        }
    }
    None
}

#[cfg(test)]
#[path = "guarded_field_tests.rs"]
mod tests;

