//! Lower a Core [`Function`] + compile-time [`ForwardLookup`] into a pure C ABI
//! [`z42_abi::jit_ir::JitFunctionIr`] for [`z42_abi::component::JitCompilerApi::compile_function`].

use core::ffi::c_void;
use core::ptr;
use std::sync::atomic::Ordering;

use anyhow::{bail, Result};
use z42_abi::jit_ir::{
    JitBlock, JitByteSpan, JitDirectFieldReader, JitExceptionEntry, JitFunctionIr, JitInsn,
    JitIrType, JitOpaqueSpan, JitPathSpan, JitRegSpan, JitStrIntrinsic, JitTerminator,
    JIT_IR_VERSION,
};

use crate::metadata::Function;
use crate::object::tokens::UNRESOLVED;
use crate::zpkg::{BranchTargets, Instruction, IrType, Terminator};

use super::lookup::{ForwardLookup, StrIntrinsic};

/// Temporary storage backing the slices inside [`JitFunctionIr`] for the duration
/// of one `JitCompilerApi::compile_function` call.
pub(crate) struct LoweredFunction {
    name: JitByteSpan,
    max_reg: u32,
    reg_types: Vec<JitIrType>,
    blocks: Vec<JitBlock>,
    insns: Vec<JitInsn>,
    exceptions: Vec<JitExceptionEntry>,
    barrier_mode_ptr: *const c_void,
    barrier_promo_ptr: *const c_void,
}

impl LoweredFunction {
    /// Produce the C ABI header borrowing `self` and Core's immutable `Function`.
    pub(crate) fn as_ir(&self) -> JitFunctionIr {
        JitFunctionIr {
            abi_version: JIT_IR_VERSION,
            struct_size: core::mem::size_of::<JitFunctionIr>() as u32,
            name: self.name,
            max_reg: self.max_reg,
            reg_types_ptr: self.reg_types.as_ptr(),
            reg_types_len: self.reg_types.len(),
            blocks_ptr: self.blocks.as_ptr(),
            blocks_len: self.blocks.len(),
            insns_ptr: self.insns.as_ptr(),
            insns_len: self.insns.len(),
            exceptions_ptr: self.exceptions.as_ptr(),
            exceptions_len: self.exceptions.len(),
            barrier_mode_ptr: self.barrier_mode_ptr,
            barrier_promo_ptr: self.barrier_promo_ptr,
        }
    }
}

#[inline]
fn to_jit_ir_type(ty: IrType) -> JitIrType {
    match ty {
        IrType::Unknown => JitIrType::Unknown,
        IrType::I8 => JitIrType::I8,
        IrType::I16 => JitIrType::I16,
        IrType::I32 => JitIrType::I32,
        IrType::I64 => JitIrType::I64,
        IrType::U8 => JitIrType::U8,
        IrType::U16 => JitIrType::U16,
        IrType::U32 => JitIrType::U32,
        IrType::U64 => JitIrType::U64,
        IrType::F32 => JitIrType::F32,
        IrType::F64 => JitIrType::F64,
        IrType::Bool => JitIrType::Bool,
        IrType::Char => JitIrType::Char,
        IrType::Str => JitIrType::Str,
        IrType::Ref => JitIrType::Ref,
        IrType::Void => JitIrType::Void,
    }
}

#[inline]
fn idx_int_ok(func: &Function, reg: u32) -> bool {
    matches!(
        func.reg_types.get(reg as usize).copied(),
        Some(IrType::I64 | IrType::I32)
    )
}

#[inline]
fn to_jit_str_intrinsic(k: StrIntrinsic) -> JitStrIntrinsic {
    match k {
        StrIntrinsic::Length => JitStrIntrinsic::Length,
        StrIntrinsic::CharAt => JitStrIntrinsic::CharAt,
    }
}

fn resolve_label(func: &Function, label: &str) -> Result<u32> {
    let idx = crate::metadata::block_position(func, label)
        .ok_or_else(|| anyhow::anyhow!("JIT lowering: branch label `{label}` not found"))?;
    Ok(idx as u32)
}

fn method_token_at(
    func: &Function,
    bi: usize,
    ii: usize,
) -> Option<&std::sync::atomic::AtomicU32> {
    let r = func.resolved.get()?;
    let site = *r.site_index.get(bi)?.get(ii)?;
    r.method_tokens.get(site as usize)
}

#[cfg(test)]
pub(crate) fn method_id_at(func: &Function, bi: usize, ii: usize) -> u32 {
    method_token_at(func, bi, ii).map_or(UNRESOLVED, |a| a.load(Ordering::Relaxed))
}

fn fn_ref_token_at(
    func: &Function,
    bi: usize,
    ii: usize,
) -> Option<&std::sync::atomic::AtomicU32> {
    let r = func.resolved.get()?;
    let site = *r.site_index.get(bi)?.get(ii)?;
    r.fn_ref_tokens.get(site as usize)
}

fn vcall_ic_at(
    func: &Function,
    bi: usize,
    ii: usize,
) -> Option<&crate::metadata::dispatch::VCallIC> {
    let r = func.resolved.get()?;
    let site = *r.site_index.get(bi)?.get(ii)?;
    r.vcall_ic.get(site as usize)
}

fn field_ic_ptr_at(func: &Function, bi: usize, ii: usize) -> *const c_void {
    func.resolved
        .get()
        .and_then(|r| {
            let site = *r.site_index.get(bi)?.get(ii)?;
            r.field_ic.get(site as usize)
        })
        .map_or(ptr::null(), |ic| ptr::from_ref(ic).cast::<c_void>())
}

fn obj_new_site_ptr_at(func: &Function, bi: usize, ii: usize) -> *const c_void {
    func.resolved
        .get()
        .and_then(|r| {
            let site = *r.site_index.get(bi)?.get(ii)?;
            r.obj_new.get(site as usize)
        })
        .map_or(ptr::null(), |s| ptr::from_ref(s).cast::<c_void>())
}

fn static_field_id_at(func: &Function, bi: usize, ii: usize) -> u32 {
    func.resolved
        .get()
        .and_then(|r| {
            let site = *r.site_index.get(bi)?.get(ii)?;
            r.static_field_tokens.get(site as usize)
        })
        .map(|atom| atom.load(Ordering::Relaxed))
        .filter(|&id| id != UNRESOLVED)
        .unwrap_or(UNRESOLVED)
}

fn str_intrinsic_of_call(
    func: &Function,
    callees: &dyn ForwardLookup,
    mid: u32,
    insn: &crate::zpkg::CallInsn,
) -> JitStrIntrinsic {
    if !cfg!(target_pointer_width = "64")
        || !insn.method_type_args.is_empty()
        || mid == UNRESOLVED
    {
        return JitStrIntrinsic::None;
    }
    let Some(fwd) = callees.forward_of_id(mid) else {
        return JitStrIntrinsic::None;
    };
    let Some(k) = StrIntrinsic::of_builtin(fwd, callees.builtins()) else {
        return JitStrIntrinsic::None;
    };
    let operands_ok = insn.args.len() == k.argc()
        && (k == StrIntrinsic::Length || idx_int_ok(func, insn.args[1]));
    if operands_ok {
        to_jit_str_intrinsic(k)
    } else {
        JitStrIntrinsic::None
    }
}

fn str_intrinsic_of_vcall(
    func: &Function,
    callees: &dyn ForwardLookup,
    insn: &crate::zpkg::VCallInsn,
) -> JitStrIntrinsic {
    if !cfg!(target_pointer_width = "64")
        || !insn.method_type_args.is_empty()
        || func.reg_types.get(insn.obj as usize).copied() != Some(IrType::Str)
    {
        return JitStrIntrinsic::None;
    }
    let target = format!(
        "{}.{}",
        crate::zpkg::index::well_known_names::STD_STRING,
        insn.method
    );
    let Some(fwd) = callees.forward_of_name(&target) else {
        return JitStrIntrinsic::None;
    };
    let Some(k) = StrIntrinsic::of_builtin(fwd, callees.builtins()) else {
        return JitStrIntrinsic::None;
    };
    let ok = insn.args.len() + 1 == k.argc()
        && insn.args.first().is_none_or(|&i| idx_int_ok(func, i));
    if ok {
        to_jit_str_intrinsic(k)
    } else {
        JitStrIntrinsic::None
    }
}

/// Lower `func` and all compile-time lookup facts into [`LoweredFunction`].
pub(crate) fn lower_function(
    func: &Function,
    max_reg: usize,
    callees: &dyn ForwardLookup,
) -> Result<LoweredFunction> {
    let reg_types: Vec<JitIrType> = func.reg_types.iter().copied().map(to_jit_ir_type).collect();
    let total_insns: usize = func.blocks.iter().map(|b| b.instructions.len()).sum();
    let mut blocks = Vec::with_capacity(func.blocks.len());
    let mut insns = Vec::with_capacity(total_insns);

    // Native guards and hoisted probes may read operands before any helper.
    // Type hints do not allocate slots. Null and type checks stay at execution.
    let source = |reg: u32| -> Result<u32> {
        if reg as usize > max_reg {
            bail!("JIT: source register %{reg} outside frame of `{}`", func.name);
        }
        Ok(reg)
    };
    for (bi, block) in func.blocks.iter().enumerate() {
        let start = insns.len() as u32;
        for (ii, instr) in block.instructions.iter().enumerate() {
            insns.push(lower_insn(func, callees, bi, ii, instr, &source)?);
        }
        let len = (insns.len() as u32) - start;
        let term = lower_terminator(func, bi, block.instructions.len(), &block.terminator, &source)?;
        blocks.push(JitBlock {
            insns_start: start,
            insns_len: len,
            terminator: term,
        });
    }

    let mut exceptions = Vec::with_capacity(func.exception_table().len());
    for (ei, entry) in func.exception_table().iter().enumerate() {
        let Some(range) = crate::metadata::protected_range(func, entry) else { continue };
        let catch_block = resolve_label(func, &entry.catch_label)?;
        let (catch_type, catch_key_ptr) = match entry.catch_type.as_deref() {
            None | Some("*") => (JitByteSpan::EMPTY, ptr::null()),
            Some(t) => (
                JitByteSpan::from_str(t),
                ptr::from_ref(func.catch_key(ei)).cast::<c_void>(),
            ),
        };
        exceptions.push(JitExceptionEntry {
            try_start_block: range.start as u32,
            try_end_block: range.end as u32,
            catch_block,
            catch_reg: entry.catch_reg,
            catch_type,
            catch_key_ptr,
        });
    }

    let (barrier_mode_ptr, barrier_promo_ptr) = match callees.barrier_bytes() {
        Some((mode, promo)) => (mode.cast::<c_void>(), promo.cast::<c_void>()),
        None => (ptr::null(), ptr::null()),
    };

    Ok(LoweredFunction {
        name: JitByteSpan::from_str(&func.name),
        max_reg: max_reg as u32,
        reg_types,
        blocks,
        insns,
        exceptions,
        barrier_mode_ptr,
        barrier_promo_ptr,
    })
}

fn lower_terminator(
    func: &Function,
    bi: usize,
    block_instr_count: usize,
    term: &Terminator,
    source: &impl Fn(u32) -> Result<u32>,
) -> Result<JitTerminator> {
    Ok(match term {
        Terminator::Ret { reg: None } => JitTerminator::RetVoid,
        Terminator::Ret { reg: Some(reg) } => JitTerminator::RetVal { reg: source(*reg)? },
        Terminator::Br { label } => {
            let target = match func.branch_targets.get(bi) {
                Some(BranchTargets::Br(t)) => *t as u32,
                _ => resolve_label(func, label)?,
            };
            JitTerminator::Br { target }
        }
        Terminator::BrCond {
            cond,
            true_label,
            false_label,
        } => {
            let (true_target, false_target) = match func.branch_targets.get(bi) {
                Some(BranchTargets::BrCond(t, f)) => (*t as u32, *f as u32),
                _ => (
                    resolve_label(func, true_label)?,
                    resolve_label(func, false_label)?,
                ),
            };
            JitTerminator::BrCond {
                cond: source(*cond)?,
                true_target,
                false_target,
            }
        }
        Terminator::Throw { reg } => JitTerminator::Throw {
            reg: source(*reg)?,
            linear_offset: func.linear_offset(bi as u32, block_instr_count as u32),
        },
    })
}

fn lower_insn(
    func: &Function,
    callees: &dyn ForwardLookup,
    bi: usize,
    ii: usize,
    instr: &Instruction,
    source: &impl Fn(u32) -> Result<u32>,
) -> Result<JitInsn> {
    let sources = |regs: &[u32]| -> Result<JitRegSpan> {
        for &reg in regs {
            source(reg)?;
        }
        Ok(JitRegSpan::from_slice(regs))
    };
    Ok(match instr {
        Instruction::ConstStr { dst, idx } => JitInsn::ConstStr { dst: *dst, idx: *idx },
        Instruction::ConstI32 { dst, val } => JitInsn::ConstI32 { dst: *dst, val: *val },
        Instruction::ConstI64 { dst, val } => JitInsn::ConstI64 { dst: *dst, val: *val },
        Instruction::ConstF64 { dst, val } => JitInsn::ConstF64 { dst: *dst, val: *val },
        Instruction::ConstBool { dst, val } => JitInsn::ConstBool {
            dst: *dst,
            val: u8::from(*val),
        },
        Instruction::ConstChar { dst, val } => JitInsn::ConstChar {
            dst: *dst,
            val: *val as u32,
        },
        Instruction::ConstNull { dst } => JitInsn::ConstNull { dst: *dst },
        Instruction::Copy { dst, src } => JitInsn::Copy { dst: *dst, src: source(*src)? },
        Instruction::StrConcat { dst, a, b } => JitInsn::StrConcat { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::ToStr { dst, src } => JitInsn::ToStr { dst: *dst, src: source(*src)? },

        Instruction::Add { dst, a, b } => JitInsn::Add { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Sub { dst, a, b } => JitInsn::Sub { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Mul { dst, a, b } => JitInsn::Mul { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Div { dst, a, b } => JitInsn::Div { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Rem { dst, a, b } => JitInsn::Rem { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::And { dst, a, b } => JitInsn::And { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Or { dst, a, b } => JitInsn::Or { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Not { dst, src } => JitInsn::Not { dst: *dst, src: source(*src)? },
        Instruction::Neg { dst, src } => JitInsn::Neg { dst: *dst, src: source(*src)? },
        Instruction::BitAnd { dst, a, b } => JitInsn::BitAnd { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::BitOr { dst, a, b } => JitInsn::BitOr { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::BitXor { dst, a, b } => JitInsn::BitXor { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::BitNot { dst, src } => JitInsn::BitNot { dst: *dst, src: source(*src)? },
        Instruction::Shl { dst, a, b } => JitInsn::Shl { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Shr { dst, a, b } => JitInsn::Shr { dst: *dst, a: source(*a)?, b: source(*b)? },

        Instruction::Eq { dst, a, b } => JitInsn::Eq { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Ne { dst, a, b } => JitInsn::Ne { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Lt { dst, a, b } => JitInsn::Lt { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Le { dst, a, b } => JitInsn::Le { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Gt { dst, a, b } => JitInsn::Gt { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Ge { dst, a, b } => JitInsn::Ge { dst: *dst, a: source(*a)?, b: source(*b)? },

        Instruction::Convert { dst, src, to_tag } => JitInsn::Convert {
            dst: *dst,
            src: source(*src)?,
            to_tag: *to_tag,
        },

        Instruction::Call(insn) => {
            let tok = method_token_at(func, bi, ii);
            let method_id = tok.map_or(UNRESOLVED, |a| a.load(Ordering::Relaxed));
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            let str_intrinsic = str_intrinsic_of_call(func, callees, method_id, insn);
            let direct_reader = if cfg!(target_pointer_width = "64")
                && insn.args.len() == 1
                && insn.method_type_args.is_empty()
                && str_intrinsic == JitStrIntrinsic::None
            {
                callees
                    .direct_field_reader(method_id)
                    .map_or(JitDirectFieldReader::NONE, |r| JitDirectFieldReader {
                        entry: r.entry.cast::<c_void>(),
                        ready: r.ready.cast::<c_void>(),
                        epoch: r.epoch.cast::<c_void>(),
                        ambiguous: r.ambiguous.cast::<c_void>(),
                    })
            } else {
                JitDirectFieldReader::NONE
            };
            JitInsn::Call {
                dst: insn.dst,
                func: JitByteSpan::from_str(&insn.func),
                args: sources(&insn.args)?,
                mta: JitOpaqueSpan {
                    ptr: insn.method_type_args.as_ptr().cast::<c_void>(),
                    len: insn.method_type_args.len(),
                },
                method_id,
                token_ptr,
                linear_offset: func.linear_offset(bi as u32, ii as u32),
                str_intrinsic,
                direct_reader,
            }
        }
        Instruction::Builtin(insn) => {
            let builtin_id = func
                .resolved
                .get()
                .and_then(|r| {
                    let site = *r.site_index.get(bi)?.get(ii)?;
                    r.builtin_tokens.get(site as usize).copied()
                })
                .filter(|&id| id != UNRESOLVED)
                .or_else(|| callees.builtins().id_of(&insn.name).map(|b| b.0))
                .unwrap_or(UNRESOLVED);
            JitInsn::Builtin {
                dst: insn.dst,
                name: JitByteSpan::from_str(&insn.name),
                args: sources(&insn.args)?,
                builtin_id,
            }
        }
        Instruction::CallNative(insn) if insn.type_name.is_empty() => JitInsn::CallNative {
            dst: insn.dst,
            module: JitByteSpan::from_str(&insn.module),
            symbol: JitByteSpan::from_str(&insn.symbol),
            args: sources(&insn.args)?,
        },
        Instruction::LoadFn(insn) => {
            let tok = fn_ref_token_at(func, bi, ii);
            let baked_id = tok.map_or(UNRESOLVED, |a| a.load(Ordering::Relaxed));
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            JitInsn::LoadFn {
                dst: insn.dst,
                func: JitByteSpan::from_str(&insn.func),
                baked_id,
                token_ptr,
            }
        }
        Instruction::MkClos(insn) => {
            let tok = fn_ref_token_at(func, bi, ii);
            let baked_id = tok.map_or(UNRESOLVED, |a| a.load(Ordering::Relaxed));
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            JitInsn::MkClos {
                dst: insn.dst,
                fn_name: JitByteSpan::from_str(&insn.fn_name),
                captures: sources(&insn.captures)?,
                baked_id,
                token_ptr,
            }
        }
        Instruction::CallIndirect { dst, callee, args } => JitInsn::CallIndirect {
            dst: *dst,
            callee: source(*callee)?,
            args: sources(args)?,
            linear_offset: func.linear_offset(bi as u32, ii as u32),
        },

        Instruction::ArrayNew(insn) => JitInsn::ArrayNew {
            dst: insn.dst,
            size: source(insn.size)?,
            elem_tag: insn.elem_tag,
            array_type_raw: func.array_type(bi, ii).as_raw().cast::<c_void>(),
            type_param_index: insn.type_param_index,
            type_param_kind: insn.type_param_kind,
        },
        Instruction::ArrayNewLit(insn) => JitInsn::ArrayNewLit {
            dst: insn.dst,
            elems: sources(&insn.elems)?,
            array_type_raw: func.array_type(bi, ii).as_raw().cast::<c_void>(),
        },
        Instruction::ArrayGet { dst, arr, idx } => JitInsn::ArrayGet {
            dst: *dst,
            arr: source(*arr)?,
            idx: source(*idx)?,
            erased: u8::from(func.array_get_erased(*dst)),
        },
        Instruction::ArraySet { arr, idx, val } => JitInsn::ArraySet {
            arr: source(*arr)?,
            idx: source(*idx)?,
            val: source(*val)?,
        },
        Instruction::ArrayLen { dst, arr } => JitInsn::ArrayLen { dst: *dst, arr: source(*arr)? },

        Instruction::ObjNew(insn) => JitInsn::ObjNew {
            dst: insn.dst,
            class_name: JitByteSpan::from_str(&insn.class_name),
            ctor_name: JitByteSpan::from_str(&insn.ctor_name),
            args: sources(&insn.args)?,
            object_args_raw: func.object_args(bi, ii).as_raw().cast::<c_void>(),
            site_ptr: obj_new_site_ptr_at(func, bi, ii),
            ctor_known: u8::from(insn.ctor_known),
        },
        Instruction::Typeof(insn) => JitInsn::Typeof {
            dst: insn.dst,
            type_name: JitByteSpan::from_str(&insn.type_name),
            type_args: JitOpaqueSpan {
                ptr: insn.type_args.as_ptr().cast::<c_void>(),
                len: insn.type_args.len(),
            },
        },
        Instruction::FieldGet(insn) => JitInsn::FieldGet {
            dst: insn.dst,
            obj: source(insn.obj)?,
            field_name: JitByteSpan::from_str(&insn.field_name),
            ic_ptr: field_ic_ptr_at(func, bi, ii),
        },
        Instruction::FieldSet(insn) => JitInsn::FieldSet {
            obj: source(insn.obj)?,
            val: source(insn.val)?,
            field_name: JitByteSpan::from_str(&insn.field_name),
            ic_ptr: field_ic_ptr_at(func, bi, ii),
        },
        Instruction::VCall(insn) => {
            let ic = vcall_ic_at(func, bi, ii);
            let ic_ptr = ic.map_or(ptr::null(), |c| ptr::from_ref(c).cast::<c_void>());
            let field_reader_entry_ptr = ic
                .filter(|c| {
                    cfg!(target_pointer_width = "64")
                        && insn.args.is_empty()
                        && insn.method_type_args.is_empty()
                        && !c.is_template_site()
                })
                .map_or(ptr::null(), |c| {
                    ptr::from_ref(&c.field_reader).cast::<c_void>()
                });
            JitInsn::VCall {
                dst: insn.dst,
                obj: source(insn.obj)?,
                method: JitByteSpan::from_str(&insn.method),
                args: sources(&insn.args)?,
                mta: JitOpaqueSpan {
                    ptr: insn.method_type_args.as_ptr().cast::<c_void>(),
                    len: insn.method_type_args.len(),
                },
                ic_ptr,
                field_reader_entry_ptr,
                linear_offset: func.linear_offset(bi as u32, ii as u32),
                str_intrinsic: str_intrinsic_of_vcall(func, callees, insn),
            }
        }
        Instruction::IsInstance(insn) => JitInsn::IsInstance {
            dst: insn.dst,
            obj: source(insn.obj)?,
            class_name: JitByteSpan::from_str(&insn.class_name),
            type_key_ptr: ptr::from_ref(func.type_key(bi, ii)).cast::<c_void>(),
        },
        Instruction::AsCast(insn) => JitInsn::AsCast {
            dst: insn.dst,
            obj: source(insn.obj)?,
            class_name: JitByteSpan::from_str(&insn.class_name),
            type_key_ptr: ptr::from_ref(func.type_key(bi, ii)).cast::<c_void>(),
        },
        Instruction::StaticGet(insn) => {
            let field_id = static_field_id_at(func, bi, ii);
            let (cell_ptr, epoch_ptr) = if cfg!(target_pointer_width = "64") && field_id != UNRESOLVED
            {
                callees
                    .static_cell(field_id)
                    .map_or((ptr::null(), ptr::null()), |(c, e)| {
                        (c.cast::<c_void>(), e.cast::<c_void>())
                    })
            } else {
                (ptr::null(), ptr::null())
            };
            JitInsn::StaticGet {
                dst: insn.dst,
                field: JitByteSpan::from_str(&insn.field),
                field_id,
                cell_ptr,
                epoch_ptr,
            }
        }
        Instruction::StaticSet(insn) => {
            let field_id = static_field_id_at(func, bi, ii);
            let (cell_ptr, epoch_ptr) = if cfg!(target_pointer_width = "64") && field_id != UNRESOLVED
            {
                callees
                    .static_cell(field_id)
                    .map_or((ptr::null(), ptr::null()), |(c, e)| {
                        (c.cast::<c_void>(), e.cast::<c_void>())
                    })
            } else {
                (ptr::null(), ptr::null())
            };
            JitInsn::StaticSet {
                val: source(insn.val)?,
                field: JitByteSpan::from_str(&insn.field),
                field_id,
                cell_ptr,
                epoch_ptr,
            }
        }

        Instruction::StructAlloc(insn) => JitInsn::StructAlloc {
            dst: insn.dst,
            type_name: JitByteSpan::from_str(&insn.type_name),
            size: insn.size,
            site_ptr: ptr::from_ref(func.struct_type_site(bi, ii)).cast::<c_void>(),
        },
        Instruction::StructCopy { dst, src, size } => JitInsn::StructCopy {
            dst: *dst,
            src: source(*src)?,
            size: *size,
        },
        Instruction::StructCopyDynamic { dst, src } => JitInsn::StructCopyDynamic {
            // The target is an existing struct handle, not a register definition.
            dst: source(*dst)?,
            src: source(*src)?,
        },
        Instruction::StructFieldGetPrim(i) => JitInsn::StructFieldGetPrim {
            dst: i.dst,
            base: source(i.base)?,
            root_type: JitByteSpan::from_str(&i.root_type),
            path: JitPathSpan::from_slice(&i.path),
            kind: i.kind,
        },
        Instruction::StructFieldSetPrim(i) => JitInsn::StructFieldSetPrim {
            base: source(i.base)?,
            val: source(i.val)?,
            root_type: JitByteSpan::from_str(&i.root_type),
            path: JitPathSpan::from_slice(&i.path),
            kind: i.kind,
        },
        Instruction::DefaultOf { dst, param_index } => JitInsn::DefaultOf {
            dst: *dst,
            param_index: *param_index,
        },
        Instruction::MethodTypeArg { dst, param_index } => JitInsn::MethodTypeArg {
            dst: *dst,
            param_index: *param_index,
        },
        Instruction::LoadMethodWitness { dst, slot } => JitInsn::LoadMethodWitness {
            dst: *dst,
            slot: *slot,
        },
        Instruction::MethodStructAlloc { dst, param_index } => JitInsn::MethodStructAlloc {
            dst: *dst,
            param_index: *param_index,
        },
        Instruction::MethodDefault { dst, param_index } => JitInsn::MethodDefault {
            dst: *dst,
            param_index: *param_index,
        },

        other => {
            let reason = super::unsupported::unsupported_reason(other).unwrap_or("unsupported opcode");
            bail!("JIT cannot lower untranslatable opcode: {reason}");
        }
    })
}
