//! Lower a Core [`Function`] + compile-time [`ForwardLookup`] into a pure C ABI
//! [`z42_abi::ir::IrFunction`] shared by optimizing and baseline engines.

pub(crate) mod lookup;
pub(crate) mod unsupported;

use core::ffi::c_void;
use core::ptr;
use std::sync::atomic::Ordering;

use anyhow::{bail, Result};
use z42_abi::ir::{
    AbiOpaqueSpan, AbiStr, AbiU16Span, AbiU32Span, IrBlock, IrDirectFieldReader, IrException,
    IrInsn, IrStrIntrinsic, IrTerm, IrType as AbiIrType,
};

pub(crate) use crate::metadata::lowered_ir::{CachedIrFunction, LoweredFunction};
use crate::metadata::Function;
use crate::object::tokens::UNRESOLVED;
use crate::zpkg::{BranchTargets, Instruction, IrType, Terminator};

use self::lookup::{ForwardLookup, StrIntrinsic};

#[inline]
fn to_abi_ir_type(ty: IrType) -> AbiIrType {
    match ty {
        IrType::Unknown => AbiIrType::Unknown,
        IrType::I8 => AbiIrType::I8,
        IrType::I16 => AbiIrType::I16,
        IrType::I32 => AbiIrType::I32,
        IrType::I64 => AbiIrType::I64,
        IrType::U8 => AbiIrType::U8,
        IrType::U16 => AbiIrType::U16,
        IrType::U32 => AbiIrType::U32,
        IrType::U64 => AbiIrType::U64,
        IrType::F32 => AbiIrType::F32,
        IrType::F64 => AbiIrType::F64,
        IrType::Bool => AbiIrType::Bool,
        IrType::Char => AbiIrType::Char,
        IrType::Str => AbiIrType::Str,
        IrType::Ref => AbiIrType::Ref,
        IrType::Void => AbiIrType::Void,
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
fn to_jit_str_intrinsic(k: StrIntrinsic) -> IrStrIntrinsic {
    match k {
        StrIntrinsic::Length => IrStrIntrinsic::Length,
        StrIntrinsic::CharAt => IrStrIntrinsic::CharAt,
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
) -> Option<&crate::metadata::dispatch::VCallIc> {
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

fn static_field_token_at(
    func: &Function,
    bi: usize,
    ii: usize,
) -> Option<&std::sync::atomic::AtomicU32> {
    let r = func.resolved.get()?;
    let site = *r.site_index.get(bi)?.get(ii)?;
    r.static_field_tokens.get(site as usize)
}

fn str_intrinsic_of_call(
    func: &Function,
    callees: &dyn ForwardLookup,
    mid: u32,
    insn: &crate::zpkg::CallInsn,
) -> IrStrIntrinsic {
    if !cfg!(target_pointer_width = "64")
        || !insn.method_type_args.is_empty()
        || mid == UNRESOLVED
    {
        return IrStrIntrinsic::None;
    }
    let Some(fwd) = callees.forward_of_id(mid) else {
        return IrStrIntrinsic::None;
    };
    let Some(k) = StrIntrinsic::of_builtin(fwd, callees.builtins()) else {
        return IrStrIntrinsic::None;
    };
    let operands_ok = insn.args.len() == k.argc()
        && (k == StrIntrinsic::Length || idx_int_ok(func, insn.args[1]));
    if operands_ok {
        to_jit_str_intrinsic(k)
    } else {
        IrStrIntrinsic::None
    }
}

fn str_intrinsic_of_vcall(
    func: &Function,
    callees: &dyn ForwardLookup,
    insn: &crate::zpkg::VCallInsn,
) -> IrStrIntrinsic {
    if !cfg!(target_pointer_width = "64")
        || !insn.method_type_args.is_empty()
        || func.reg_types.get(insn.obj as usize).copied() != Some(IrType::Str)
    {
        return IrStrIntrinsic::None;
    }
    let target = format!(
        "{}.{}",
        crate::zpkg::index::well_known_names::STD_STRING,
        insn.method
    );
    let Some(fwd) = callees.forward_of_name(&target) else {
        return IrStrIntrinsic::None;
    };
    let Some(k) = StrIntrinsic::of_builtin(fwd, callees.builtins()) else {
        return IrStrIntrinsic::None;
    };
    let ok = insn.args.len() + 1 == k.argc()
        && insn.args.first().is_none_or(|&i| idx_int_ok(func, i));
    if ok {
        to_jit_str_intrinsic(k)
    } else {
        IrStrIntrinsic::None
    }
}

#[inline]
fn has_forwarded_mta_flag(mta: &[String]) -> u8 {
    u8::from(
        mta.iter()
            .any(|s| crate::zpkg::index::type_param_markers::has_markers(s)),
    )
}

/// Lower `func` and all compile-time lookup facts into [`LoweredFunction`] for JIT compilation.
pub(crate) fn lower_function(
    func: &Function,
    max_reg: usize,
    callees: &dyn ForwardLookup,
) -> Result<LoweredFunction> {
    lower_function_inner(func, max_reg, Some(callees), None, None, true)
}

/// Lower `func` into a long-lived [`CachedIrFunction`] covering the entire bytecode opcode set
/// for the baseline execution engine (`z42-interp`). Never rejects baseline-only opcodes or
/// hand-built test functions with out-of-range registers or unresolved labels.
pub(crate) fn lower_function_for_interp(
    ctx: &crate::vm::VmContext,
    module: &crate::metadata::Module,
    func: &Function,
) -> Box<CachedIrFunction> {
    if func.resolved.get().is_none() {
        crate::metadata::resolve::resolve_function_tokens(func, module, &ctx.resolve_services());
    }
    let lowered = lower_function_inner(
        func,
        func.max_reg as usize,
        None,
        Some(ctx),
        Some(module),
        false,
    )
    .unwrap_or_else(|_| unreachable!("interp IR lowering is infallible"));
    CachedIrFunction::new(lowered)
}

fn lower_function_inner(
    func: &Function,
    max_reg: usize,
    callees: Option<&dyn ForwardLookup>,
    ctx: Option<&crate::vm::VmContext>,
    module: Option<&crate::metadata::Module>,
    strict_jit: bool,
) -> Result<LoweredFunction> {
    let reg_types: Vec<AbiIrType> = func.reg_types.iter().copied().map(to_abi_ir_type).collect();
    let total_insns: usize = func.blocks.iter().map(|b| b.instructions.len()).sum();
    let mut blocks = Vec::with_capacity(func.blocks.len());
    let mut insns = Vec::with_capacity(total_insns);

    // Native guards and hoisted probes may read operands before any helper.
    // Type hints do not allocate slots. Null and type checks stay at execution.
    let source = |reg: u32| -> Result<u32> {
        if strict_jit && reg as usize > max_reg {
            bail!("JIT: source register %{reg} outside frame of `{}`", func.name);
        }
        Ok(reg)
    };
    for (bi, block) in func.blocks.iter().enumerate() {
        let start = insns.len() as u32;
        for (ii, instr) in block.instructions.iter().enumerate() {
            insns.push(lower_insn(func, callees, bi, ii, instr, &source, strict_jit)?);
        }
        let len = (insns.len() as u32) - start;
        let term = lower_terminator(
            func,
            bi,
            block.instructions.len(),
            &block.terminator,
            &source,
            strict_jit,
        )?;
        blocks.push(IrBlock {
            insns_start: start,
            insns_len: len,
            terminator: term,
        });
    }

    let mut exceptions = Vec::with_capacity(func.exception_table().len());
    for (ei, entry) in func.exception_table().iter().enumerate() {
        let Some(range) = crate::metadata::protected_range(func, entry) else { continue };
        let catch_block = match resolve_label(func, &entry.catch_label) {
            Ok(b) => b,
            Err(e) if strict_jit => return Err(e),
            Err(_) => u32::MAX,
        };
        let (catch_type, catch_key_ptr) = match entry.catch_type.as_deref() {
            None | Some("*") => (AbiStr::EMPTY, ptr::null()),
            Some(t) => (
                AbiStr::from_str(t),
                ptr::from_ref(func.catch_key(ei)).cast::<c_void>(),
            ),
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

    let (barrier_mode_ptr, barrier_promo_ptr) = match callees.and_then(|c| c.barrier_bytes()) {
        Some((mode, promo)) => (mode.cast::<c_void>(), promo.cast::<c_void>()),
        None => (ptr::null(), ptr::null()),
    };

    let owner_type = crate::exec::forward::owner_type(&func.name)
        .map(AbiStr::from_str)
        .unwrap_or(AbiStr::EMPTY);
    let forward_token = match (ctx, module) {
        (Some(c), Some(m)) => crate::exec::forward::forward_of(c, m, func).unwrap_or(UNRESOLVED),
        _ => UNRESOLVED,
    };
    let has_direct_field_reader = u8::from(crate::exec::forward::direct_reader_site(func).is_some());
    let call_init_ready_ptr = (&func.call_init_ready as *const std::sync::atomic::AtomicU32).cast::<c_void>();
    let (barrier_epoch_ptr, symbol_ambiguity_ptr) = match ctx {
        Some(c) => (
            c.core().runtime().cctors.barrier_epoch_ptr().cast::<c_void>(),
            c.funcs().symbol_ambiguity_ptr().cast::<c_void>(),
        ),
        None => (ptr::null(), ptr::null()),
    };

    Ok(LoweredFunction {
        name: AbiStr::from_str(&func.name),
        owner_type,
        max_reg: max_reg as u32,
        param_count: func.param_count as u32,
        method_flags: u32::from(func.method_flags),
        forward_token,
        has_direct_field_reader,
        reg_types,
        blocks,
        insns,
        exceptions,
        call_init_ready_ptr,
        barrier_epoch_ptr,
        symbol_ambiguity_ptr,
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
    strict_jit: bool,
) -> Result<IrTerm> {
    let resolve = |label: &str| -> Result<u32> {
        match resolve_label(func, label) {
            Ok(b) => Ok(b),
            Err(e) if strict_jit => Err(e),
            Err(_) => Ok(u32::MAX),
        }
    };
    Ok(match term {
        Terminator::Ret { reg: None } => IrTerm::RetVoid,
        Terminator::Ret { reg: Some(reg) } => IrTerm::RetVal { reg: source(*reg)? },
        Terminator::Br { label } => {
            let target = match func.branch_targets.get(bi) {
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
            let (true_target, false_target) = match func.branch_targets.get(bi) {
                Some(BranchTargets::BrCond(t, f)) => (*t as u32, *f as u32),
                _ => (resolve(true_label)?, resolve(false_label)?),
            };
            IrTerm::BrCond {
                cond: source(*cond)?,
                true_target,
                false_target,
            }
        }
        Terminator::Throw { reg } => IrTerm::Throw {
            reg: source(*reg)?,
            linear_offset: func.linear_offset(bi as u32, block_instr_count as u32),
        },
    })
}

fn lower_insn(
    func: &Function,
    callees: Option<&dyn ForwardLookup>,
    bi: usize,
    ii: usize,
    instr: &Instruction,
    source: &impl Fn(u32) -> Result<u32>,
    strict_jit: bool,
) -> Result<IrInsn> {
    let sources = |regs: &[u32]| -> Result<AbiU32Span> {
        for &reg in regs {
            source(reg)?;
        }
        Ok(AbiU32Span::from_slice(regs))
    };
    Ok(match instr {
        Instruction::ConstStr { dst, idx } => IrInsn::ConstStr { dst: *dst, idx: *idx },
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
        Instruction::Copy { dst, src } => IrInsn::Copy { dst: *dst, src: source(*src)? },
        Instruction::StrConcat { dst, a, b } => IrInsn::StrConcat { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::ToStr { dst, src } => IrInsn::ToStr { dst: *dst, src: source(*src)? },

        Instruction::Add { dst, a, b } => IrInsn::Add { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Sub { dst, a, b } => IrInsn::Sub { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Mul { dst, a, b } => IrInsn::Mul { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Div { dst, a, b } => IrInsn::Div { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Rem { dst, a, b } => IrInsn::Rem { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::And { dst, a, b } => IrInsn::And { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Or { dst, a, b } => IrInsn::Or { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Not { dst, src } => IrInsn::Not { dst: *dst, src: source(*src)? },
        Instruction::Neg { dst, src } => IrInsn::Neg { dst: *dst, src: source(*src)? },
        Instruction::BitAnd { dst, a, b } => IrInsn::BitAnd { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::BitOr { dst, a, b } => IrInsn::BitOr { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::BitXor { dst, a, b } => IrInsn::BitXor { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::BitNot { dst, src } => IrInsn::BitNot { dst: *dst, src: source(*src)? },
        Instruction::Shl { dst, a, b } => IrInsn::Shl { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Shr { dst, a, b } => IrInsn::Shr { dst: *dst, a: source(*a)?, b: source(*b)? },

        Instruction::Eq { dst, a, b } => IrInsn::Eq { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Ne { dst, a, b } => IrInsn::Ne { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Lt { dst, a, b } => IrInsn::Lt { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Le { dst, a, b } => IrInsn::Le { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Gt { dst, a, b } => IrInsn::Gt { dst: *dst, a: source(*a)?, b: source(*b)? },
        Instruction::Ge { dst, a, b } => IrInsn::Ge { dst: *dst, a: source(*a)?, b: source(*b)? },

        Instruction::Convert { dst, src, to_tag } => IrInsn::Convert {
            dst: *dst,
            src: source(*src)?,
            to_tag: *to_tag,
        },

        Instruction::Call(insn) => {
            let tok = method_token_at(func, bi, ii);
            let method_id = tok.map_or(UNRESOLVED, |a| a.load(Ordering::Relaxed));
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            let str_intrinsic = callees.map_or(IrStrIntrinsic::None, |c| {
                str_intrinsic_of_call(func, c, method_id, insn)
            });
            let direct_reader = if let Some(c) = callees {
                if cfg!(target_pointer_width = "64")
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
            IrInsn::Call {
                dst: insn.dst,
                func: AbiStr::from_str(&insn.func),
                args: sources(&insn.args)?,
                mta: AbiOpaqueSpan {
                    ptr: insn.method_type_args.as_ptr().cast::<c_void>(),
                    len: insn.method_type_args.len(),
                },
                has_forwarded_mta: has_forwarded_mta_flag(&insn.method_type_args),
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
                .or_else(|| callees.and_then(|c| c.builtins().id_of(&insn.name).map(|b| b.0)))
                .unwrap_or(UNRESOLVED);
            IrInsn::Builtin {
                dst: insn.dst,
                name: AbiStr::from_str(&insn.name),
                args: sources(&insn.args)?,
                builtin_id,
            }
        }
        Instruction::CallNative(insn) if !strict_jit || insn.type_name.is_empty() => {
            IrInsn::CallNative {
                dst: insn.dst,
                module: AbiStr::from_str(&insn.module),
                type_name: AbiStr::from_str(&insn.type_name),
                symbol: AbiStr::from_str(&insn.symbol),
                args: sources(&insn.args)?,
            }
        }
        Instruction::LoadFn(insn) => {
            let tok = fn_ref_token_at(func, bi, ii);
            let baked_id = tok.map_or(UNRESOLVED, |a| a.load(Ordering::Relaxed));
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            IrInsn::LoadFn {
                dst: insn.dst,
                func: AbiStr::from_str(&insn.func),
                baked_id,
                token_ptr,
            }
        }
        Instruction::MkClos(insn) => {
            let tok = fn_ref_token_at(func, bi, ii);
            let baked_id = tok.map_or(UNRESOLVED, |a| a.load(Ordering::Relaxed));
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            IrInsn::MkClos {
                dst: insn.dst,
                fn_name: AbiStr::from_str(&insn.fn_name),
                captures: sources(&insn.captures)?,
                baked_id,
                token_ptr,
            }
        }
        Instruction::CallIndirect { dst, callee, args } => IrInsn::CallIndirect {
            dst: *dst,
            callee: source(*callee)?,
            args: sources(args)?,
            linear_offset: func.linear_offset(bi as u32, ii as u32),
        },

        Instruction::ArrayNew(insn) => IrInsn::ArrayNew {
            dst: insn.dst,
            size: source(insn.size)?,
            elem_tag: insn.elem_tag,
            stack_alloc: u8::from(insn.stack_alloc),
            array_type_raw: func.array_type(bi, ii).as_raw().cast::<c_void>(),
            type_param_index: insn.type_param_index,
            type_param_kind: insn.type_param_kind,
        },
        Instruction::ArrayNewLit(insn) => IrInsn::ArrayNewLit {
            dst: insn.dst,
            elems: sources(&insn.elems)?,
            stack_alloc: u8::from(insn.stack_alloc),
            array_type_raw: func.array_type(bi, ii).as_raw().cast::<c_void>(),
        },
        Instruction::ArrayGet { dst, arr, idx } => IrInsn::ArrayGet {
            dst: *dst,
            arr: source(*arr)?,
            idx: source(*idx)?,
            erased: u8::from(func.array_get_erased(*dst)),
        },
        Instruction::ArraySet { arr, idx, val } => IrInsn::ArraySet {
            arr: source(*arr)?,
            idx: source(*idx)?,
            val: source(*val)?,
        },
        Instruction::ArrayLen { dst, arr } => IrInsn::ArrayLen { dst: *dst, arr: source(*arr)? },

        Instruction::ObjNew(insn) => IrInsn::ObjNew {
            dst: insn.dst,
            class_name: AbiStr::from_str(&insn.class_name),
            ctor_name: AbiStr::from_str(&insn.ctor_name),
            args: sources(&insn.args)?,
            object_args_raw: func.object_args(bi, ii).as_raw().cast::<c_void>(),
            site_ptr: obj_new_site_ptr_at(func, bi, ii),
            ctor_known: u8::from(insn.ctor_known),
            stack_alloc: u8::from(insn.stack_alloc),
        },
        Instruction::Typeof(insn) => IrInsn::Typeof {
            dst: insn.dst,
            type_name: AbiStr::from_str(&insn.type_name),
            type_args: AbiOpaqueSpan {
                ptr: insn.type_args.as_ptr().cast::<c_void>(),
                len: insn.type_args.len(),
            },
        },
        Instruction::FieldGet(insn) => IrInsn::FieldGet {
            dst: insn.dst,
            obj: source(insn.obj)?,
            field_name: AbiStr::from_str(&insn.field_name),
            ic_ptr: field_ic_ptr_at(func, bi, ii),
        },
        Instruction::FieldSet(insn) => IrInsn::FieldSet {
            obj: source(insn.obj)?,
            val: source(insn.val)?,
            field_name: AbiStr::from_str(&insn.field_name),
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
            IrInsn::VCall {
                dst: insn.dst,
                obj: source(insn.obj)?,
                method: AbiStr::from_str(&insn.method),
                args: sources(&insn.args)?,
                mta: AbiOpaqueSpan {
                    ptr: insn.method_type_args.as_ptr().cast::<c_void>(),
                    len: insn.method_type_args.len(),
                },
                has_forwarded_mta: has_forwarded_mta_flag(&insn.method_type_args),
                ic_ptr,
                field_reader_entry_ptr,
                linear_offset: func.linear_offset(bi as u32, ii as u32),
                str_intrinsic: callees.map_or(IrStrIntrinsic::None, |c| {
                    str_intrinsic_of_vcall(func, c, insn)
                }),
            }
        }
        Instruction::IsInstance(insn) => IrInsn::IsInstance {
            dst: insn.dst,
            obj: source(insn.obj)?,
            class_name: AbiStr::from_str(&insn.class_name),
            type_key_ptr: ptr::from_ref(func.type_key(bi, ii)).cast::<c_void>(),
        },
        Instruction::AsCast(insn) => IrInsn::AsCast {
            dst: insn.dst,
            obj: source(insn.obj)?,
            class_name: AbiStr::from_str(&insn.class_name),
            type_key_ptr: ptr::from_ref(func.type_key(bi, ii)).cast::<c_void>(),
        },
        Instruction::StaticGet(insn) => {
            let tok = static_field_token_at(func, bi, ii);
            let field_id = tok
                .map(|a| a.load(Ordering::Relaxed))
                .filter(|&id| id != UNRESOLVED)
                .unwrap_or(UNRESOLVED);
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            let (cell_ptr, epoch_ptr) = if let Some(c) = callees {
                if cfg!(target_pointer_width = "64") && field_id != UNRESOLVED {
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
            IrInsn::StaticGet {
                dst: insn.dst,
                field: AbiStr::from_str(&insn.field),
                field_id,
                token_ptr,
                cell_ptr,
                epoch_ptr,
            }
        }
        Instruction::StaticSet(insn) => {
            let tok = static_field_token_at(func, bi, ii);
            let field_id = tok
                .map(|a| a.load(Ordering::Relaxed))
                .filter(|&id| id != UNRESOLVED)
                .unwrap_or(UNRESOLVED);
            let token_ptr = tok.map_or(ptr::null(), |a| ptr::from_ref(a).cast::<c_void>());
            let (cell_ptr, epoch_ptr) = if let Some(c) = callees {
                if cfg!(target_pointer_width = "64") && field_id != UNRESOLVED {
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
            IrInsn::StaticSet {
                val: source(insn.val)?,
                field: AbiStr::from_str(&insn.field),
                field_id,
                token_ptr,
                cell_ptr,
                epoch_ptr,
            }
        }

        Instruction::StructAlloc(insn) => IrInsn::StructAlloc {
            dst: insn.dst,
            type_name: AbiStr::from_str(&insn.type_name),
            size: insn.size,
            site_ptr: ptr::from_ref(func.struct_type_site(bi, ii)).cast::<c_void>(),
        },
        Instruction::StructCopy { dst, src, size } => IrInsn::StructCopy {
            dst: *dst,
            src: source(*src)?,
            size: *size,
        },
        Instruction::StructCopyDynamic { dst, src } => IrInsn::StructCopyDynamic {
            // The target is an existing struct handle, not a register definition.
            dst: source(*dst)?,
            src: source(*src)?,
        },
        Instruction::StructFieldGetPrim(i) => IrInsn::StructFieldGetPrim {
            dst: i.dst,
            base: source(i.base)?,
            root_type: AbiStr::from_str(&i.root_type),
            path: AbiU16Span::from_slice(&i.path),
            kind: i.kind,
        },
        Instruction::StructFieldSetPrim(i) => IrInsn::StructFieldSetPrim {
            base: source(i.base)?,
            val: source(i.val)?,
            root_type: AbiStr::from_str(&i.root_type),
            path: AbiU16Span::from_slice(&i.path),
            kind: i.kind,
        },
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

        // ── Baseline-only opcodes ───────────────────────────────────────────
        Instruction::LoadLocalAddr { dst, slot } if !strict_jit => IrInsn::LoadLocalAddr {
            dst: *dst,
            slot: *slot,
        },
        Instruction::LoadElemAddr { dst, arr, idx } if !strict_jit => IrInsn::LoadElemAddr {
            dst: *dst,
            arr: *arr,
            idx: *idx,
        },
        Instruction::LoadFieldAddr(insn) if !strict_jit => IrInsn::LoadFieldAddr {
            dst: insn.dst,
            obj: insn.obj,
            field: AbiStr::from_str(&insn.field_name),
        },
        Instruction::CallNativeVtable {
            dst,
            recv,
            vtable_slot,
            args,
        } if !strict_jit => IrInsn::CallNativeVtable {
            dst: *dst,
            obj: *recv,
            slot: u32::from(*vtable_slot),
            args: AbiU32Span::from_slice(args),
        },
        Instruction::PinPtr { dst, src } if !strict_jit => IrInsn::PinPtr {
            dst: *dst,
            src: *src,
        },
        Instruction::UnpinPtr { pinned } if !strict_jit => IrInsn::UnpinPtr { view: *pinned },

        other => {
            let reason = self::unsupported::unsupported_reason(other).unwrap_or("unsupported opcode");
            bail!("JIT cannot lower untranslatable opcode: {reason}");
        }
    })
}

#[cfg(test)]
#[path = "ir_lower_tests.rs"]
mod tests;
