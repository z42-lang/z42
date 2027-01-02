//! Per-instruction and block-terminator lowering into flat [`IrInsn`] and [`IrTerm`].

use core::ffi::c_void;
use core::ptr;
use std::sync::atomic::Ordering;

use anyhow::{bail, Result};
use z42_rs::engine::ir::{
    AbiStr, AbiU16Span, AbiU32Span, IrAuxSite, IrCallSite, IrDirectFieldReader, IrInsn,
    IrStrIntrinsic, IrTerm, IrVCallSite,
};

use crate::metadata::Function;
use crate::object::tokens::UNRESOLVED;
use crate::zpkg::{BranchTargets, Instruction, Terminator};

use super::lookup::ForwardLookup;
use super::{
    field_ic_ptr_at, fn_ref_token_at, lowered_mta_span, method_token_at, obj_new_site_ptr_at,
    resolve_label, static_field_token_at, str_intrinsic_of_call, str_intrinsic_of_vcall,
    struct_field_ic_ptr_at, vcall_ic_at, LowerTables, INLINE_LAYOUT_SUPPORTED,
};

#[inline]
pub(super) fn check_source(
    func: &Function,
    reg: u32,
    jit_max_reg: usize,
    strict_jit: bool,
    tables: &mut LowerTables,
) -> Result<u32> {
    if reg as usize > jit_max_reg {
        if strict_jit {
            bail!("JIT: source register %{reg} outside frame of `{}`", func.name);
        }
        tables.jit_valid = false;
    }
    Ok(reg)
}

pub(super) fn check_sources(
    func: &Function,
    regs: &[u32],
    jit_max_reg: usize,
    strict_jit: bool,
    tables: &mut LowerTables,
) -> Result<AbiU32Span> {
    for &reg in regs {
        check_source(func, reg, jit_max_reg, strict_jit, tables)?;
    }
    Ok(AbiU32Span::from_slice(regs))
}

pub(super) fn lower_terminator(
    func: &Function,
    bi: usize,
    block_instr_count: usize,
    term: &Terminator,
    jit_max_reg: usize,
    strict_jit: bool,
    tables: &mut LowerTables,
) -> Result<IrTerm> {
    let mut resolve = |label: &str| -> Result<u32> {
        match resolve_label(func.body(), label) {
            Ok(b) => Ok(b),
            Err(e) if strict_jit => Err(e),
            Err(_) => {
                tables.jit_valid = false;
                Ok(u32::MAX)
            }
        }
    };
    Ok(match term {
        Terminator::Ret { reg: None } => IrTerm::RetVoid,
        Terminator::Ret { reg: Some(reg) } => IrTerm::RetVal {
            reg: check_source(func, *reg, jit_max_reg, strict_jit, tables)?,
        },
        Terminator::Br { label } => {
            let target = match func.body().branch_targets.get(bi) {
                Some(BranchTargets::Br(t)) => *t as u32,
                _ => resolve(label)?,
            };
            IrTerm::Br { target }
        }
        Terminator::BrCond {
            cond,
            true_label,
            false_label,
        } => {
            let (true_target, false_target) = match func.body().branch_targets.get(bi) {
                Some(BranchTargets::BrCond(t, f)) => (*t as u32, *f as u32),
                _ => (resolve(true_label)?, resolve(false_label)?),
            };
            IrTerm::BrCond {
                cond: check_source(func, *cond, jit_max_reg, strict_jit, tables)?,
                true_target,
                false_target,
            }
        }
        Terminator::Throw { reg } => IrTerm::Throw {
            reg: check_source(func, *reg, jit_max_reg, strict_jit, tables)?,
            linear_offset: func.linear_offset(bi as u32, block_instr_count as u32),
        },
    })
}

pub(super) fn lower_insn(
    func: &Function,
    callees: Option<&dyn ForwardLookup>,
    (bi, ii): (usize, usize),
    instr: &Instruction,
    jit_max_reg: usize,
    strict_jit: bool,
    tables: &mut LowerTables,
) -> Result<IrInsn> {
    macro_rules! src {
        ($r:expr) => {
            check_source(func, $r, jit_max_reg, strict_jit, tables)?
        };
    }
    macro_rules! srcs {
        ($rs:expr) => {
            check_sources(func, $rs, jit_max_reg, strict_jit, tables)?
        };
    }
    Ok(match instr {
        Instruction::ConstStr { dst, idx } => IrInsn::ConstStr {
            dst: *dst,
            idx: func.resolve_str_id(*idx),
        },
        Instruction::ConstI32 { dst, val } => IrInsn::ConstI32 { dst: *dst, val: *val },
        Instruction::ConstI64 { dst, val } => IrInsn::ConstI64 { dst: *dst, val: *val },
        Instruction::ConstF64 { dst, val } => IrInsn::ConstF64 { dst: *dst, val: *val },
        Instruction::ConstBool { dst, val } => IrInsn::ConstBool {
            dst: *dst,
            val: u8::from(*val),
        },
        Instruction::ConstChar { dst, val } => IrInsn::ConstChar {
            dst: *dst,
            val: *val as u32,
        },
        Instruction::ConstNull { dst } => IrInsn::ConstNull { dst: *dst },
        Instruction::Copy { dst, src } => IrInsn::Copy { dst: *dst, src: src!(*src) },
        Instruction::StrConcat { dst, a, b } => {
            IrInsn::StrConcat { dst: *dst, a: src!(*a), b: src!(*b) }
        }
        Instruction::ToStr { dst, src } => IrInsn::ToStr { dst: *dst, src: src!(*src) },

        Instruction::Add { dst, a, b } => IrInsn::Add { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Sub { dst, a, b } => IrInsn::Sub { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Mul { dst, a, b } => IrInsn::Mul { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Div { dst, a, b } => IrInsn::Div { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Rem { dst, a, b } => IrInsn::Rem { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::And { dst, a, b } => IrInsn::And { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Or { dst, a, b } => IrInsn::Or { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Not { dst, src } => IrInsn::Not { dst: *dst, src: src!(*src) },
        Instruction::Neg { dst, src } => IrInsn::Neg { dst: *dst, src: src!(*src) },
        Instruction::BitAnd { dst, a, b } => {
            IrInsn::BitAnd { dst: *dst, a: src!(*a), b: src!(*b) }
        }
        Instruction::BitOr { dst, a, b } => {
            IrInsn::BitOr { dst: *dst, a: src!(*a), b: src!(*b) }
        }
        Instruction::BitXor { dst, a, b } => {
            IrInsn::BitXor { dst: *dst, a: src!(*a), b: src!(*b) }
        }
        Instruction::BitNot { dst, src } => IrInsn::BitNot { dst: *dst, src: src!(*src) },
        Instruction::Shl { dst, a, b } => IrInsn::Shl { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Shr { dst, a, b } => IrInsn::Shr { dst: *dst, a: src!(*a), b: src!(*b) },

        Instruction::Eq { dst, a, b } => IrInsn::Eq { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Ne { dst, a, b } => IrInsn::Ne { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Lt { dst, a, b } => IrInsn::Lt { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Le { dst, a, b } => IrInsn::Le { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Gt { dst, a, b } => IrInsn::Gt { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::Ge { dst, a, b } => IrInsn::Ge { dst: *dst, a: src!(*a), b: src!(*b) },

        Instruction::Convert { dst, src, to_tag } => IrInsn::Convert {
            dst: *dst,
            src: src!(*src),
            to_tag: *to_tag,
        },

        Instruction::Call(insn) => {
            let tok = method_token_at(func, bi, ii);
            let method_id = tok.map_or(UNRESOLVED, |a| a.load(Ordering::Relaxed));
            if method_id == UNRESOLVED {
                tables.has_unresolved_jit_sites = true;
            }
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            let str_intrinsic = callees.map_or(IrStrIntrinsic::None, |c| {
                str_intrinsic_of_call(func, c, method_id, insn)
            });
            let direct_reader = if let Some(c) = callees {
                if INLINE_LAYOUT_SUPPORTED
                    && insn.args.len() == 1
                    && insn.method_type_args.is_empty()
                    && str_intrinsic == IrStrIntrinsic::None
                {
                    c.direct_field_reader(method_id)
                        .map_or(IrDirectFieldReader::NONE, |r| IrDirectFieldReader {
                            entry: r.entry.cast::<c_void>(),
                            ready: r.ready.cast::<c_void>(),
                            epoch: r.epoch.cast::<c_void>(),
                            ambiguous: r.ambiguous.cast::<c_void>(),
                        })
                } else {
                    IrDirectFieldReader::NONE
                }
            } else {
                IrDirectFieldReader::NONE
            };
            let guarded_exclude = callees
                .filter(|_| {
                    (1..=2).contains(&insn.args.len())
                        && insn.method_type_args.is_empty()
                        && str_intrinsic == IrStrIntrinsic::None
                        && direct_reader.entry.is_null()
                })
                .map_or(0, |c| c.guarded_exclude(method_id, &insn.func));
            let args = srcs!(&insn.args);
            let (mta, has_forwarded_mta) = lowered_mta_span(&insn.method_type_args);
            let site = tables.push_call(IrCallSite {
                func: AbiStr::from_str(&insn.func),
                args,
                mta,
                token_ptr,
                direct_reader,
                method_id,
                linear_offset: func.linear_offset(bi as u32, ii as u32),
                has_forwarded_mta,
                str_intrinsic,
                guarded_exclude,
                _pad: [0; 5],
            });
            IrInsn::Call { dst: insn.dst, site }
        }
        Instruction::Builtin(insn) => {
            let builtin_id = func
                .resolved
                .get()
                .and_then(|r| {
                    let site = r.site_at(bi, ii)?;
                    r.builtin_tokens.get(site as usize).copied()
                })
                .filter(|&id| id != UNRESOLVED)
                .or_else(|| callees.and_then(|c| c.builtins().id_of(&insn.name).map(|b| b.0)))
                .unwrap_or(UNRESOLVED);
            let args = srcs!(&insn.args);
            let site = tables.push_aux(IrAuxSite::Builtin {
                name: AbiStr::from_str(&insn.name),
                args,
                builtin_id,
            });
            IrInsn::Builtin { dst: insn.dst, site }
        }
        Instruction::CallNative(insn) if !strict_jit || insn.type_name.is_empty() => {
            if !insn.type_name.is_empty() {
                tables.jit_valid = false;
            }
            let args = srcs!(&insn.args);
            let site = tables.push_aux(IrAuxSite::CallNative {
                module: AbiStr::from_str(&insn.module),
                type_name: AbiStr::from_str(&insn.type_name),
                symbol: AbiStr::from_str(&insn.symbol),
                args,
                linear_offset: func.linear_offset(bi as u32, ii as u32),
            });
            IrInsn::CallNative { dst: insn.dst, site }
        }
        Instruction::LoadFn(insn) => {
            let tok = fn_ref_token_at(func, bi, ii);
            let baked_id = tok.map_or(UNRESOLVED, |a| a.load(Ordering::Relaxed));
            if baked_id == UNRESOLVED {
                tables.has_unresolved_jit_sites = true;
            }
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            let site = tables.push_aux(IrAuxSite::LoadFn {
                func: AbiStr::from_str(&insn.func),
                baked_id,
                token_ptr,
            });
            IrInsn::LoadFn { dst: insn.dst, site }
        }
        Instruction::MkClos(insn) => {
            let tok = fn_ref_token_at(func, bi, ii);
            let baked_id = tok.map_or(UNRESOLVED, |a| a.load(Ordering::Relaxed));
            if baked_id == UNRESOLVED {
                tables.has_unresolved_jit_sites = true;
            }
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            let captures = srcs!(&insn.captures);
            let site = tables.push_aux(IrAuxSite::MkClos {
                fn_name: AbiStr::from_str(&insn.fn_name),
                captures,
                baked_id,
                token_ptr,
            });
            IrInsn::MkClos { dst: insn.dst, site }
        }
        Instruction::CallIndirect { dst, callee, args } => {
            let callee = src!(*callee);
            let args = srcs!(args);
            let site = tables.push_aux(IrAuxSite::CallIndirect {
                args,
                linear_offset: func.linear_offset(bi as u32, ii as u32),
            });
            IrInsn::CallIndirect {
                dst: *dst,
                callee,
                site,
            }
        }

        Instruction::ArrayNew(insn) => {
            let size = src!(insn.size);
            let site = tables.push_aux(IrAuxSite::ArrayNew {
                elem_tag: insn.elem_tag,
                stack_alloc: u8::from(insn.stack_alloc),
                type_param_kind: insn.type_param_kind,
                type_param_index: insn.type_param_index,
                array_type_raw: func.array_type(bi, ii).as_raw().cast::<c_void>(),
            });
            IrInsn::ArrayNew {
                dst: insn.dst,
                size,
                site,
            }
        }
        Instruction::ArrayNewLit(insn) => {
            let elems = srcs!(&insn.elems);
            let site = tables.push_aux(IrAuxSite::ArrayNewLit {
                elems,
                stack_alloc: u8::from(insn.stack_alloc),
                array_type_raw: func.array_type(bi, ii).as_raw().cast::<c_void>(),
            });
            IrInsn::ArrayNewLit { dst: insn.dst, site }
        }
        Instruction::ArrayGet { dst, arr, idx } => IrInsn::ArrayGet {
            dst: *dst,
            arr: src!(*arr),
            idx: src!(*idx),
            erased: u8::from(func.array_get_erased(*dst)),
        },
        Instruction::ArraySet { arr, idx, val } => IrInsn::ArraySet {
            arr: src!(*arr),
            idx: src!(*idx),
            val: src!(*val),
        },
        Instruction::ArrayLen { dst, arr } => IrInsn::ArrayLen { dst: *dst, arr: src!(*arr) },

        Instruction::ObjNew(insn) => {
            let args = srcs!(&insn.args);
            let obj_args = func.object_args(bi, ii);
            let object_args_raw = if obj_args.as_slice().is_empty() {
                core::ptr::null()
            } else {
                obj_args.as_raw().cast::<c_void>()
            };
            let site = tables.push_aux(IrAuxSite::ObjNew {
                class_name: AbiStr::from_str(&insn.class_name),
                ctor_name: AbiStr::from_str(&insn.ctor_name),
                args,
                object_args_raw,
                site_ptr: obj_new_site_ptr_at(func, bi, ii),
                ctor_known: u8::from(insn.ctor_known),
                stack_alloc: u8::from(insn.stack_alloc),
            });
            IrInsn::ObjNew { dst: insn.dst, site }
        }
        Instruction::Typeof(insn) => {
            let site = tables.push_aux(IrAuxSite::Typeof {
                type_name: AbiStr::from_str(&insn.type_name),
                type_args: crate::exec::services::opaque_mta_span(&insn.type_args),
            });
            IrInsn::Typeof { dst: insn.dst, site }
        }
        Instruction::FieldGet(insn) => {
            let obj = src!(insn.obj);
            let name_idx = tables.push_str(AbiStr::from_str(&insn.field_name));
            IrInsn::FieldGet {
                dst: insn.dst,
                obj,
                ic_ptr: field_ic_ptr_at(func, bi, ii),
                name_idx,
            }
        }
        Instruction::FieldSet(insn) => {
            let obj = src!(insn.obj);
            let val = src!(insn.val);
            let name_idx = tables.push_str(AbiStr::from_str(&insn.field_name));
            IrInsn::FieldSet {
                obj,
                val,
                ic_ptr: field_ic_ptr_at(func, bi, ii),
                name_idx,
            }
        }
        Instruction::VCall(insn) => {
            let obj = src!(insn.obj);
            let args = srcs!(&insn.args);
            let ic = vcall_ic_at(func, bi, ii);
            let ic_ptr = ic.map_or(ptr::null(), |c| ptr::from_ref(c).cast::<c_void>());
            let field_reader_entry_ptr = ic
                .filter(|c| {
                    INLINE_LAYOUT_SUPPORTED
                        && insn.args.is_empty()
                        && insn.method_type_args.is_empty()
                        && !c.is_template_site()
                })
                .map_or(ptr::null(), |c| {
                    ptr::from_ref(&c.field_reader).cast::<c_void>()
                });
            let str_intrinsic = callees.map_or(IrStrIntrinsic::None, |c| {
                str_intrinsic_of_vcall(func, c, insn)
            });
            let (mta, has_forwarded_mta) = lowered_mta_span(&insn.method_type_args);
            let site = tables.push_vcall(IrVCallSite {
                method: AbiStr::from_str(&insn.method),
                args,
                mta,
                ic_ptr,
                field_reader_entry_ptr,
                linear_offset: func.linear_offset(bi as u32, ii as u32),
                has_forwarded_mta,
                str_intrinsic,
                _pad: [0; 2],
            });
            IrInsn::VCall {
                dst: insn.dst,
                obj,
                site,
            }
        }
        Instruction::IsInstance(insn) => {
            let obj = src!(insn.obj);
            let site = tables.push_aux(IrAuxSite::TypeCheck {
                class_name: AbiStr::from_str(&insn.class_name),
                type_key_ptr: ptr::from_ref(func.type_key(bi, ii)).cast::<c_void>(),
            });
            IrInsn::IsInstance {
                dst: insn.dst,
                obj,
                site,
            }
        }
        Instruction::AsCast(insn) => {
            let obj = src!(insn.obj);
            let site = tables.push_aux(IrAuxSite::TypeCheck {
                class_name: AbiStr::from_str(&insn.class_name),
                type_key_ptr: ptr::from_ref(func.type_key(bi, ii)).cast::<c_void>(),
            });
            IrInsn::AsCast {
                dst: insn.dst,
                obj,
                site,
            }
        }
        Instruction::StaticGet(insn) => {
            let tok = static_field_token_at(func, bi, ii);
            let field_id = tok
                .map(|a| a.load(Ordering::Relaxed))
                .filter(|&id| id != UNRESOLVED)
                .unwrap_or(UNRESOLVED);
            if field_id == UNRESOLVED {
                tables.has_unresolved_jit_sites = true;
            }
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            let (cell_ptr, epoch_ptr) = if let Some(c) = callees {
                if INLINE_LAYOUT_SUPPORTED && field_id != UNRESOLVED {
                    c.static_cell(field_id)
                        .map_or((ptr::null(), ptr::null()), |(cell, ep)| {
                            (cell.cast::<c_void>(), ep.cast::<c_void>())
                        })
                } else {
                    (ptr::null(), ptr::null())
                }
            } else {
                (ptr::null(), ptr::null())
            };
            let site = tables.push_aux(IrAuxSite::StaticField {
                field: AbiStr::from_str(&insn.field),
                field_id,
                token_ptr,
            });
            IrInsn::StaticGet {
                dst: insn.dst,
                site,
                cell_ptr,
                epoch_ptr,
            }
        }
        Instruction::StaticSet(insn) => {
            let val = src!(insn.val);
            let tok = static_field_token_at(func, bi, ii);
            let field_id = tok
                .map(|a| a.load(Ordering::Relaxed))
                .filter(|&id| id != UNRESOLVED)
                .unwrap_or(UNRESOLVED);
            if field_id == UNRESOLVED {
                tables.has_unresolved_jit_sites = true;
            }
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            let (cell_ptr, epoch_ptr) = if let Some(c) = callees {
                if INLINE_LAYOUT_SUPPORTED && field_id != UNRESOLVED {
                    c.static_cell(field_id)
                        .map_or((ptr::null(), ptr::null()), |(cell, ep)| {
                            (cell.cast::<c_void>(), ep.cast::<c_void>())
                        })
                } else {
                    (ptr::null(), ptr::null())
                }
            } else {
                (ptr::null(), ptr::null())
            };
            let site = tables.push_aux(IrAuxSite::StaticField {
                field: AbiStr::from_str(&insn.field),
                field_id,
                token_ptr,
            });
            IrInsn::StaticSet {
                val,
                site,
                cell_ptr,
                epoch_ptr,
            }
        }

        Instruction::StructAlloc(insn) => {
            let site = tables.push_aux(IrAuxSite::StructAlloc {
                type_name: AbiStr::from_str(&insn.type_name),
                size: insn.size,
                site_ptr: ptr::from_ref(func.struct_type_site(bi, ii)).cast::<c_void>(),
            });
            IrInsn::StructAlloc { dst: insn.dst, site }
        }
        Instruction::StructCopy { dst, src, size } => IrInsn::StructCopy {
            dst: *dst,
            src: src!(*src),
            size: *size,
        },
        Instruction::StructCopyDynamic { dst, src } => IrInsn::StructCopyDynamic {
            // The target is an existing struct handle, not a register definition.
            dst: src!(*dst),
            src: src!(*src),
        },
        Instruction::StructFieldGetPrim(i) => {
            let base = src!(i.base);
            let site = tables.push_aux(IrAuxSite::StructFieldPrim {
                root_type: AbiStr::from_str(&i.root_type),
                path: AbiU16Span::from_slice(&i.path),
                cache_ptr: struct_field_ic_ptr_at(func, bi, ii),
                kind: i.kind,
            });
            IrInsn::StructFieldGetPrim {
                dst: i.dst,
                base,
                site,
            }
        }
        Instruction::StructFieldSetPrim(i) => {
            let base = src!(i.base);
            let val = src!(i.val);
            let site = tables.push_aux(IrAuxSite::StructFieldPrim {
                root_type: AbiStr::from_str(&i.root_type),
                path: AbiU16Span::from_slice(&i.path),
                cache_ptr: struct_field_ic_ptr_at(func, bi, ii),
                kind: i.kind,
            });
            IrInsn::StructFieldSetPrim { base, val, site }
        }
        Instruction::DefaultOf { dst, param_index } => IrInsn::DefaultOf {
            dst: *dst,
            param_index: *param_index,
        },
        Instruction::MethodTypeArg { dst, param_index } => IrInsn::MethodTypeArg {
            dst: *dst,
            param_index: *param_index,
        },
        Instruction::LoadMethodWitness { dst, slot } => IrInsn::LoadMethodWitness {
            dst: *dst,
            slot: *slot,
        },
        Instruction::MethodStructAlloc { dst, param_index } => IrInsn::MethodStructAlloc {
            dst: *dst,
            param_index: *param_index,
        },
        Instruction::MethodDefault { dst, param_index } => IrInsn::MethodDefault {
            dst: *dst,
            param_index: *param_index,
        },

        Instruction::LoadLocalAddr { dst, slot } => IrInsn::LoadLocalAddr {
            dst: *dst,
            slot: *slot,
        },
        Instruction::LoadElemAddr { dst, arr, idx } => IrInsn::LoadElemAddr {
            dst: *dst,
            arr: *arr,
            idx: *idx,
        },
        Instruction::LoadFieldAddr(insn) => {
            let name_idx = tables.push_str(AbiStr::from_str(&insn.field_name));
            IrInsn::LoadFieldAddr {
                dst: insn.dst,
                obj: insn.obj,
                name_idx,
            }
        }
        Instruction::PinPtr { dst, src } => IrInsn::PinPtr {
            dst: *dst,
            src: *src,
        },
        Instruction::UnpinPtr { pinned } => IrInsn::UnpinPtr { view: *pinned },

        // ── Baseline-only opcodes ───────────────────────────────────────────
        Instruction::CallNativeVtable {
            dst,
            recv,
            vtable_slot,
            args,
        } if !strict_jit => {
            tables.jit_valid = false;
            let site = tables.push_aux(IrAuxSite::CallNativeVtable {
                slot: u32::from(*vtable_slot),
                args: AbiU32Span::from_slice(args),
                linear_offset: func.linear_offset(bi as u32, ii as u32),
            });
            IrInsn::CallNativeVtable {
                dst: *dst,
                obj: *recv,
                site,
            }
        }

        other => {
            let reason =
                super::unsupported::unsupported_reason(other).unwrap_or("unsupported opcode");
            bail!("JIT cannot lower untranslatable opcode: {reason}");
        }
    })
}
