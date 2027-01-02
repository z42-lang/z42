//! VM-free offline IR lowering for AOT compilation (`--compile-aot`).
//!
//! Lowers decoded [`Function`] bodies into pure C ABI [`LoweredFunction`]s without
//! constructing a live VM or running static constructors. Process-dependent pointers
//! (`token_ptr`, `ic_ptr`, `site_ptr`, `type_key_ptr`, `catch_key_ptr`, `cache_ptr`,
//! non-empty `array_type_raw` / `object_args_raw` / `mta.ptr` / `type_args.ptr`) are
//! encoded as odd-tagged site cookies ([`encode_aot_site`]) resolved lazily by Core's
//! domain `*Service` tables against the active caller frame's `Function` at runtime.

use core::ptr;

use anyhow::{bail, Result};
use z42_abi::types::AbiOpaqueSpan;
use z42_rs::engine::ir::{
    AbiStr, AbiU16Span, IrAuxSite, IrBlock, IrCallSite, IrDirectFieldReader, IrException, IrInsn,
    IrStrIntrinsic, IrType as AbiIrType, IrVCallSite,
};
use z42_rs::engine::layout::{encode_aot_site, AOT_LOCAL_STR_BIT};

use crate::metadata::lowered_ir::LoweredFunction;
use crate::metadata::Function;
use crate::object::tokens::UNRESOLVED;
use crate::zpkg::Instruction;

use super::{
    check_source, check_sources, has_forwarded_mta_flag, lower_terminator, resolve_label,
    to_abi_ir_type, unsupported, LowerTables,
};

/// Lower `func` offline for AOT compilation.
///
/// Returns `Ok(None)` when `func` uses baseline-only opcodes (`CallNativeVtable` or typed
/// `CallNative`) or load-time `available!(...)` probes so the runtime seamlessly falls back
/// to `jit` or `interp` for that function.
pub(crate) fn lower_function_for_aot(func: &Function) -> Result<Option<(LoweredFunction, bool)>> {
    if unsupported::jit_unsupported_reason(func).is_some() {
        return Ok(None);
    }
    let ir = func.body();
    if ir.blocks.is_empty() {
        return Ok(None);
    }
    // Load-time `available!(...)` folding (`loader::availability`) rewrites `__sym_available`
    // probes and prunes dead blocks against the VM's actual loaded dependency set. Leave those
    // functions out of offline AOT images so the pruned CFG runs cleanly on the fallback tier.
    if ir.blocks.iter().any(|b| {
        b.instructions.iter().any(|ins| {
            matches!(
                ins,
                Instruction::Builtin(bi) if &*bi.name == crate::metadata::builtin_catalog::SYM_AVAILABLE
            )
        })
    }) {
        return Ok(None);
    }
    let max_reg = (ir.reg_file_len() as usize).saturating_sub(1);
    let reg_types: Vec<AbiIrType> = ir.reg_types.iter().copied().map(to_abi_ir_type).collect();
    let total_insns: usize = ir.blocks.iter().map(|b| b.instructions.len()).sum();
    let mut blocks = Vec::with_capacity(ir.blocks.len());
    let mut insns = Vec::with_capacity(total_insns);
    let mut tables = LowerTables::new();

    for (bi, block) in ir.blocks.iter().enumerate() {
        let start = insns.len() as u32;
        for (ii, instr) in block.instructions.iter().enumerate() {
            insns.push(lower_insn_offline(func, (bi, ii), instr, max_reg, &mut tables)?);
        }
        let len = (insns.len() as u32) - start;
        let term = lower_terminator(
            func,
            bi,
            block.instructions.len(),
            &block.terminator,
            max_reg,
            true,
            &mut tables,
        )?;
        blocks.push(IrBlock {
            insns_start: start,
            insns_len: len,
            terminator: term,
        });
    }

    let mut exceptions = Vec::with_capacity(ir.exception_table().len());
    for (ei, entry) in ir.exception_table().iter().enumerate() {
        let Some(range) = crate::metadata::protected_range(ir, entry) else {
            continue;
        };
        let catch_block = resolve_label(ir, &entry.catch_label)?;
        let (catch_type, catch_key_ptr) = match entry.catch_type.as_deref() {
            None | Some("*") => (AbiStr::EMPTY, ptr::null()),
            Some(t) => (AbiStr::from_str(t), encode_aot_site(ei as u32)),
        };
        exceptions.push(IrException {
            try_start_block: range.start as u32,
            try_end_block: range.end as u32,
            catch_block,
            catch_reg: entry.catch_reg,
            catch_type,
            catch_key_ptr,
        });
    }

    let owner_type = crate::exec::forward::owner_type(&func.name)
        .map(AbiStr::from_str)
        .unwrap_or(AbiStr::EMPTY);
    let has_direct_field_reader = u8::from(crate::exec::forward::direct_reader_site(func).is_some());
    let mut method_flags = u32::from(func.method_flags);
    if crate::exec::forward::integer_leaf(func).is_some() {
        method_flags |= z42_rs::engine::ir::IR_METHOD_FLAG_VCALL_FORWARD;
    }

    let is_async = !func.blocks_async_suspend();
    Ok(Some((
        LoweredFunction {
            name: AbiStr::from_str(&func.name),
            owner_type,
            max_reg: max_reg as u32,
            param_count: func.param_count as u32,
            method_flags,
            forward_token: UNRESOLVED,
            has_direct_field_reader,
            jit_valid: true,
            has_unresolved_jit_sites: tables.has_unresolved_jit_sites,
            reg_types: reg_types.into_boxed_slice(),
            blocks: blocks.into_boxed_slice(),
            insns: insns.into_boxed_slice(),
            exceptions: exceptions.into_boxed_slice(),
            call_sites: tables.call_sites.into_boxed_slice(),
            vcall_sites: tables.vcall_sites.into_boxed_slice(),
            aux_sites: tables.aux_sites.into_boxed_slice(),
            strs: tables.strs.into_boxed_slice(),
            call_init_ready_ptr: ptr::null(),
            barrier_epoch_ptr: ptr::null(),
            symbol_ambiguity_ptr: ptr::null(),
            barrier_mode_ptr: ptr::null(),
            barrier_promo_ptr: ptr::null(),
        },
        is_async,
    )))
}

#[inline]
fn encode_mta_cookie(mta: &[std::sync::Arc<str>], linear_offset: u32) -> AbiOpaqueSpan {
    if mta.is_empty() {
        AbiOpaqueSpan::EMPTY
    } else {
        AbiOpaqueSpan {
            ptr: encode_aot_site(linear_offset),
            len: mta.len(),
        }
    }
}

fn lower_insn_offline(
    func: &Function,
    (bi, ii): (usize, usize),
    instr: &Instruction,
    max_reg: usize,
    tables: &mut LowerTables,
) -> Result<IrInsn> {
    macro_rules! src {
        ($r:expr) => {
            check_source(func, $r, max_reg, true, tables)?
        };
    }
    macro_rules! srcs {
        ($rs:expr) => {
            check_sources(func, $rs, max_reg, true, tables)?
        };
    }
    let linear_offset = func.linear_offset(bi as u32, ii as u32);
    let cookie = encode_aot_site(linear_offset);

    Ok(match instr {
        Instruction::ConstStr { dst, idx } => IrInsn::ConstStr {
            dst: *dst,
            idx: AOT_LOCAL_STR_BIT | func.resolve_str_id(*idx),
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
        Instruction::StrConcat { dst, a, b } => IrInsn::StrConcat {
            dst: *dst,
            a: src!(*a),
            b: src!(*b),
        },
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
        Instruction::BitAnd { dst, a, b } => IrInsn::BitAnd { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::BitOr { dst, a, b } => IrInsn::BitOr { dst: *dst, a: src!(*a), b: src!(*b) },
        Instruction::BitXor { dst, a, b } => IrInsn::BitXor { dst: *dst, a: src!(*a), b: src!(*b) },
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
            tables.has_unresolved_jit_sites = true;
            let args = srcs!(&insn.args);
            let site = tables.push_call(IrCallSite {
                func: AbiStr::from_str(&insn.func),
                args,
                mta: encode_mta_cookie(&insn.method_type_args, linear_offset),
                token_ptr: cookie,
                direct_reader: IrDirectFieldReader::NONE,
                method_id: UNRESOLVED,
                linear_offset,
                has_forwarded_mta: has_forwarded_mta_flag(&insn.method_type_args),
                str_intrinsic: IrStrIntrinsic::None,
                guarded_exclude: 0,
                _pad: [0; 5],
            });
            IrInsn::Call { dst: insn.dst, site }
        }
        Instruction::Builtin(insn) => {
            let args = srcs!(&insn.args);
            let builtin_id = if matches!(&*insn.name, "__async_suspend" | "__await_task") {
                AOT_LOCAL_STR_BIT | linear_offset
            } else {
                UNRESOLVED
            };
            let site = tables.push_aux(IrAuxSite::Builtin {
                name: AbiStr::from_str(&insn.name),
                args,
                builtin_id,
            });
            IrInsn::Builtin { dst: insn.dst, site }
        }
        Instruction::CallNative(insn) if insn.type_name.is_empty() => {
            let args = srcs!(&insn.args);
            let site = tables.push_aux(IrAuxSite::CallNative {
                module: AbiStr::from_str(&insn.module),
                type_name: AbiStr::EMPTY,
                symbol: AbiStr::from_str(&insn.symbol),
                args,
                linear_offset,
            });
            IrInsn::CallNative { dst: insn.dst, site }
        }
        Instruction::LoadFn(insn) => {
            tables.has_unresolved_jit_sites = true;
            let site = tables.push_aux(IrAuxSite::LoadFn {
                func: AbiStr::from_str(&insn.func),
                baked_id: UNRESOLVED,
                token_ptr: cookie,
            });
            IrInsn::LoadFn { dst: insn.dst, site }
        }
        Instruction::MkClos(insn) => {
            tables.has_unresolved_jit_sites = true;
            let captures = srcs!(&insn.captures);
            let site = tables.push_aux(IrAuxSite::MkClos {
                fn_name: AbiStr::from_str(&insn.fn_name),
                captures,
                baked_id: UNRESOLVED,
                token_ptr: cookie,
            });
            IrInsn::MkClos { dst: insn.dst, site }
        }
        Instruction::CallIndirect { dst, callee, args } => {
            let callee = src!(*callee);
            let args = srcs!(args);
            let site = tables.push_aux(IrAuxSite::CallIndirect {
                args,
                linear_offset,
            });
            IrInsn::CallIndirect {
                dst: *dst,
                callee,
                site,
            }
        }
        Instruction::ArrayNew(insn) => {
            let size = src!(insn.size);
            let array_type_raw = if insn.element_type.is_empty() {
                ptr::null()
            } else {
                cookie
            };
            let site = tables.push_aux(IrAuxSite::ArrayNew {
                elem_tag: insn.elem_tag,
                stack_alloc: u8::from(insn.stack_alloc),
                type_param_kind: insn.type_param_kind,
                type_param_index: insn.type_param_index,
                array_type_raw,
            });
            IrInsn::ArrayNew {
                dst: insn.dst,
                size,
                site,
            }
        }
        Instruction::ArrayNewLit(insn) => {
            let elems = srcs!(&insn.elems);
            let array_type_raw = if insn.element_type.is_empty() {
                ptr::null()
            } else {
                cookie
            };
            let site = tables.push_aux(IrAuxSite::ArrayNewLit {
                elems,
                stack_alloc: u8::from(insn.stack_alloc),
                array_type_raw,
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
            let object_args_raw = if insn.type_args.is_empty() {
                ptr::null()
            } else {
                cookie
            };
            let site = tables.push_aux(IrAuxSite::ObjNew {
                class_name: AbiStr::from_str(&insn.class_name),
                ctor_name: AbiStr::from_str(&insn.ctor_name),
                args,
                object_args_raw,
                site_ptr: cookie,
                ctor_known: u8::from(insn.ctor_known),
                stack_alloc: u8::from(insn.stack_alloc),
            });
            IrInsn::ObjNew { dst: insn.dst, site }
        }
        Instruction::Typeof(insn) => {
            let site = tables.push_aux(IrAuxSite::Typeof {
                type_name: AbiStr::from_str(&insn.type_name),
                type_args: encode_mta_cookie(&insn.type_args, linear_offset),
            });
            IrInsn::Typeof { dst: insn.dst, site }
        }
        Instruction::FieldGet(insn) => {
            let obj = src!(insn.obj);
            let name_idx = tables.push_str(AbiStr::from_str(&insn.field_name));
            IrInsn::FieldGet {
                dst: insn.dst,
                obj,
                ic_ptr: cookie,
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
                ic_ptr: cookie,
                name_idx,
            }
        }
        Instruction::VCall(insn) => {
            let obj = src!(insn.obj);
            let args = srcs!(&insn.args);
            let site = tables.push_vcall(IrVCallSite {
                method: AbiStr::from_str(&insn.method),
                args,
                mta: encode_mta_cookie(&insn.method_type_args, linear_offset),
                ic_ptr: cookie,
                field_reader_entry_ptr: ptr::null(),
                linear_offset,
                has_forwarded_mta: has_forwarded_mta_flag(&insn.method_type_args),
                str_intrinsic: IrStrIntrinsic::None,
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
                type_key_ptr: cookie,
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
                type_key_ptr: cookie,
            });
            IrInsn::AsCast {
                dst: insn.dst,
                obj,
                site,
            }
        }
        Instruction::StaticGet(insn) => {
            tables.has_unresolved_jit_sites = true;
            let site = tables.push_aux(IrAuxSite::StaticField {
                field: AbiStr::from_str(&insn.field),
                field_id: UNRESOLVED,
                token_ptr: cookie,
            });
            IrInsn::StaticGet {
                dst: insn.dst,
                site,
                cell_ptr: ptr::null(),
                epoch_ptr: ptr::null(),
            }
        }
        Instruction::StaticSet(insn) => {
            tables.has_unresolved_jit_sites = true;
            let val = src!(insn.val);
            let site = tables.push_aux(IrAuxSite::StaticField {
                field: AbiStr::from_str(&insn.field),
                field_id: UNRESOLVED,
                token_ptr: cookie,
            });
            IrInsn::StaticSet {
                val,
                site,
                cell_ptr: ptr::null(),
                epoch_ptr: ptr::null(),
            }
        }
        Instruction::StructAlloc(insn) => {
            let site = tables.push_aux(IrAuxSite::StructAlloc {
                type_name: AbiStr::from_str(&insn.type_name),
                size: insn.size,
                site_ptr: cookie,
            });
            IrInsn::StructAlloc { dst: insn.dst, site }
        }
        Instruction::StructCopy { dst, src, size } => IrInsn::StructCopy {
            dst: *dst,
            src: src!(*src),
            size: *size,
        },
        Instruction::StructCopyDynamic { dst, src } => IrInsn::StructCopyDynamic {
            dst: src!(*dst),
            src: src!(*src),
        },
        Instruction::StructFieldGetPrim(i) => {
            let base = src!(i.base);
            let site = tables.push_aux(IrAuxSite::StructFieldPrim {
                root_type: AbiStr::from_str(&i.root_type),
                path: AbiU16Span::from_slice(&i.path),
                cache_ptr: cookie,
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
                cache_ptr: cookie,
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
            arr: src!(*arr),
            idx: src!(*idx),
        },
        Instruction::LoadFieldAddr(insn) => {
            let obj = src!(insn.obj);
            let name_idx = tables.push_str(AbiStr::from_str(&insn.field_name));
            IrInsn::LoadFieldAddr {
                dst: insn.dst,
                obj,
                name_idx,
            }
        }
        Instruction::PinPtr { dst, src } => IrInsn::PinPtr {
            dst: *dst,
            src: src!(*src),
        },
        Instruction::UnpinPtr { pinned } => IrInsn::UnpinPtr {
            view: src!(*pinned),
        },
        other => {
            let reason = unsupported::unsupported_reason(other).unwrap_or("unsupported opcode");
            bail!("AOT offline lowering rejected opcode: {reason}");
        }
    })
}
