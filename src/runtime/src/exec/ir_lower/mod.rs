//! Lower a Core [`Function`] + compile-time [`ForwardLookup`] into a pure C ABI
//! [`z42_rs::engine::ir::IrFunction`] shared by optimizing and baseline engines.

pub(crate) mod lookup;
pub(crate) mod unsupported;

use core::ffi::c_void;
use core::ptr;
use std::sync::atomic::Ordering;

use anyhow::{bail, Result};
use z42_rs::engine::ir::{
    AbiStr, AbiU16Span, AbiU32Span, IrAuxSite, IrBlock, IrCallSite,
    IrDirectFieldReader, IrException, IrInsn, IrStrIntrinsic, IrTerm, IrType as AbiIrType,
    IrVCallSite,
};

pub(crate) use crate::metadata::lowered_ir::{CachedIrFunction, LoweredFunction};
use crate::metadata::Function;
use crate::object::tokens::UNRESOLVED;
use crate::zpkg::{BranchTargets, Instruction, IrType, Terminator};

use self::lookup::{CompileLookup, ForwardLookup, StrIntrinsic};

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
        StrIntrinsic::ByteLength => IrStrIntrinsic::ByteLength,
        StrIntrinsic::IndexOf => IrStrIntrinsic::IndexOf,
        StrIntrinsic::ByteAt => IrStrIntrinsic::ByteAt,
        StrIntrinsic::FromUtf8 => IrStrIntrinsic::FromUtf8,
    }
}

fn resolve_label(func: &crate::zpkg::ir::Function, label: &str) -> Result<u32> {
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
    let site = r.site_at(bi, ii)?;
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
    let site = r.site_at(bi, ii)?;
    r.fn_ref_tokens.get(site as usize)
}

fn vcall_ic_at(
    func: &Function,
    bi: usize,
    ii: usize,
) -> Option<&crate::metadata::dispatch::VCallIc> {
    let r = func.resolved.get()?;
    let site = r.site_at(bi, ii)?;
    r.vcall_ic.get(site as usize)
}

fn field_ic_ptr_at(func: &Function, bi: usize, ii: usize) -> *const c_void {
    func.resolved
        .get()
        .and_then(|r| {
            let site = r.site_at(bi, ii)?;
            r.field_ic.get(site as usize)
        })
        .map_or(ptr::null(), |ic| ptr::from_ref(ic).cast::<c_void>())
}

fn struct_field_ic_ptr_at(func: &Function, bi: usize, ii: usize) -> *const c_void {
    func.resolved
        .get()
        .and_then(|r| {
            let site = r.site_at(bi, ii)?;
            r.struct_field_ic.get(site as usize)
        })
        .map_or(ptr::null(), |ic| ptr::from_ref(ic).cast::<c_void>())
}

fn obj_new_site_ptr_at(func: &Function, bi: usize, ii: usize) -> *const c_void {
    func.resolved
        .get()
        .and_then(|r| {
            let site = r.site_at(bi, ii)?;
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
    let site = r.site_at(bi, ii)?;
    r.static_field_tokens.get(site as usize)
}

const INLINE_LAYOUT_SUPPORTED: bool =
    cfg!(any(target_pointer_width = "64", all(target_pointer_width = "32", target_endian = "little")));

fn str_intrinsic_of_call(
    func: &Function,
    callees: &dyn ForwardLookup,
    mid: u32,
    insn: &crate::zpkg::CallInsn,
) -> IrStrIntrinsic {
    if !INLINE_LAYOUT_SUPPORTED || !insn.method_type_args.is_empty() {
        return IrStrIntrinsic::None;
    }
    let fwd = if mid != UNRESOLVED {
        callees.forward_of_id(mid)
    } else {
        callees.forward_of_name(&insn.func)
    };
    let Some(fwd) = fwd else {
        return IrStrIntrinsic::None;
    };
    let Some(k) = StrIntrinsic::of_builtin(fwd, callees.builtins()) else {
        return IrStrIntrinsic::None;
    };
    let operands_ok = insn.args.len() == k.argc()
        && (k != StrIntrinsic::CharAt || idx_int_ok(func, insn.args[1]))
        && (k != StrIntrinsic::FromUtf8
            || (idx_int_ok(func, insn.args[1]) && idx_int_ok(func, insn.args[2])));
    if operands_ok { to_jit_str_intrinsic(k) } else { IrStrIntrinsic::None }
}

fn str_intrinsic_of_vcall(
    func: &Function,
    callees: &dyn ForwardLookup,
    insn: &crate::zpkg::VCallInsn,
) -> IrStrIntrinsic {
    if !INLINE_LAYOUT_SUPPORTED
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
    let ok = k != StrIntrinsic::FromUtf8
        && insn.args.len() + 1 == k.argc()
        && (k != StrIntrinsic::CharAt || insn.args.first().is_none_or(|&i| idx_int_ok(func, i)));
    if ok { to_jit_str_intrinsic(k) } else { IrStrIntrinsic::None }
}

#[inline]
fn lowered_mta_span(mta: &[std::sync::Arc<str>]) -> (z42_abi::types::AbiOpaqueSpan, u8) {
    let ta = crate::object::TypeArgs::intern_strs(mta);
    (crate::exec::services::opaque_mta_span(ta.as_arc_slice()), u8::from(ta.has_markers()))
}

struct LowerTables {
    call_sites: Vec<IrCallSite>,
    vcall_sites: Vec<IrVCallSite>,
    aux_sites: Vec<IrAuxSite>,
    strs: Vec<AbiStr>,
    jit_valid: bool,
    has_unresolved_jit_sites: bool,
}

impl LowerTables {
    fn new() -> Self {
        Self {
            call_sites: Vec::new(),
            vcall_sites: Vec::new(),
            aux_sites: Vec::new(),
            strs: Vec::new(),
            jit_valid: true,
            has_unresolved_jit_sites: false,
        }
    }

    #[inline]
    fn push_call(&mut self, site: IrCallSite) -> u32 {
        let idx = self.call_sites.len() as u32;
        self.call_sites.push(site);
        idx
    }

    #[inline]
    fn push_vcall(&mut self, site: IrVCallSite) -> u32 {
        let idx = self.vcall_sites.len() as u32;
        self.vcall_sites.push(site);
        idx
    }

    #[inline]
    fn push_aux(&mut self, site: IrAuxSite) -> u32 {
        let idx = self.aux_sites.len() as u32;
        self.aux_sites.push(site);
        idx
    }

    #[inline]
    fn push_str(&mut self, s: AbiStr) -> u32 {
        let idx = self.strs.len() as u32;
        self.strs.push(s);
        idx
    }
}

/// Lower `func` and all compile-time lookup facts into [`LoweredFunction`] for JIT compilation.
pub(crate) fn lower_function(
    func: &Function,
    max_reg: usize,
    callees: &dyn ForwardLookup,
) -> Result<LoweredFunction> {
    lower_function_inner(func, max_reg, max_reg, Some(callees), None, None, true)
}

/// Lower `func` into a long-lived [`CachedIrFunction`] covering the entire bytecode opcode set
/// for the baseline execution engine (`z42-interp`) and reusable by `z42-jit` when valid.
/// Never rejects baseline-only opcodes or hand-built test functions with out-of-range registers
/// or unresolved labels.
pub(crate) fn lower_function_for_interp(
    ctx: &crate::vm::VmContext,
    module: &crate::metadata::Module,
    func: &Function,
) -> Box<CachedIrFunction> {
    if func.resolved.get().is_none() {
        crate::metadata::resolve::resolve_function_tokens(func, module, &ctx.resolve_services());
    }
    let lookup = CompileLookup { vm: ctx, module };
    let ir = func.body();
    let jit_max_r = (ir.reg_file_len() as usize).saturating_sub(1);
    let lowered = lower_function_inner(
        func,
        ir.max_reg as usize,
        jit_max_r,
        Some(&lookup),
        Some(ctx),
        Some(module),
        false,
    )
    .unwrap_or_else(|_| unreachable!("interp IR lowering is infallible"));
    CachedIrFunction::new(
        ctx.core().id(),
        ctx.core().runtime().alloc_ir_id(),
        lowered,
    )
}

fn lower_function_inner(
    func: &Function,
    max_reg: usize,
    jit_max_reg: usize,
    callees: Option<&dyn ForwardLookup>,
    ctx: Option<&crate::vm::VmContext>,
    module: Option<&crate::metadata::Module>,
    strict_jit: bool,
) -> Result<LoweredFunction> {
    let ir = func.body();
    let reg_types: Vec<AbiIrType> = ir.reg_types.iter().copied().map(to_abi_ir_type).collect();
    let total_insns: usize = ir.blocks.iter().map(|b| b.instructions.len()).sum();
    let mut blocks = Vec::with_capacity(ir.blocks.len());
    let mut insns = Vec::with_capacity(total_insns);
    let mut tables = LowerTables::new();

    for (bi, block) in ir.blocks.iter().enumerate() {
        let start = insns.len() as u32;
        for (ii, instr) in block.instructions.iter().enumerate() {
            insns.push(lower_insn(
                func,
                callees,
                (bi, ii),
                instr,
                jit_max_reg,
                strict_jit,
                &mut tables,
            )?);
        }
        let len = (insns.len() as u32) - start;
        let term = lower_terminator(
            func,
            bi,
            block.instructions.len(),
            &block.terminator,
            jit_max_reg,
            strict_jit,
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
        let Some(range) = crate::metadata::protected_range(ir, entry) else { continue };
        let catch_block = match resolve_label(ir, &entry.catch_label) {
            Ok(b) => b,
            Err(e) if strict_jit => return Err(e),
            Err(_) => {
                tables.jit_valid = false;
                u32::MAX
            }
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

    let mut method_flags = u32::from(func.method_flags);
    if crate::exec::forward::integer_leaf(func).is_some() {
        method_flags |= z42_rs::engine::ir::IR_METHOD_FLAG_VCALL_FORWARD;
    }
    if !ir.is_static
        && ir.params_from == 0xff
        && ir.blocks.len() == 1
        && (1..=2).contains(&ir.param_count)
        && ir.method_flags
            & (crate::zpkg::ir::METHOD_FLAG_NO_INLINING
                | crate::zpkg::ir::METHOD_FLAG_NO_OPTIMIZATION
                | crate::zpkg::ir::METHOD_FLAG_SRET)
            == 0
        && ir.type_params().is_empty()
        && ir.exception_table().is_empty()
    {
        method_flags |= z42_rs::engine::ir::IR_METHOD_FLAG_FIELD_EXPR_ELIGIBLE;
    }
    Ok(LoweredFunction {
        name: AbiStr::from_str(&func.name),
        owner_type,
        max_reg: max_reg as u32,
        param_count: func.param_count as u32,
        method_flags,
        forward_token,
        has_direct_field_reader,
        jit_valid: tables.jit_valid,
        has_unresolved_jit_sites: tables.has_unresolved_jit_sites,
        reg_types: reg_types.into_boxed_slice(),
        blocks: blocks.into_boxed_slice(),
        insns: insns.into_boxed_slice(),
        exceptions: exceptions.into_boxed_slice(),
        call_sites: tables.call_sites.into_boxed_slice(),
        vcall_sites: tables.vcall_sites.into_boxed_slice(),
        aux_sites: tables.aux_sites.into_boxed_slice(),
        strs: tables.strs.into_boxed_slice(),
        call_init_ready_ptr,
        barrier_epoch_ptr,
        symbol_ambiguity_ptr,
        barrier_mode_ptr,
        barrier_promo_ptr,
    })
}

#[inline]
fn check_source(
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

fn check_sources(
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

fn lower_terminator(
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

fn lower_insn(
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
        Instruction::StrConcat { dst, a, b } => IrInsn::StrConcat { dst: *dst, a: src!(*a), b: src!(*b) },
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
                _pad: [0; 6],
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

        // ── Baseline-only opcodes ───────────────────────────────────────────
        Instruction::LoadLocalAddr { dst, slot } if !strict_jit => {
            tables.jit_valid = false;
            IrInsn::LoadLocalAddr {
                dst: *dst,
                slot: *slot,
            }
        }
        Instruction::LoadElemAddr { dst, arr, idx } if !strict_jit => {
            tables.jit_valid = false;
            IrInsn::LoadElemAddr {
                dst: *dst,
                arr: *arr,
                idx: *idx,
            }
        }
        Instruction::LoadFieldAddr(insn) if !strict_jit => {
            tables.jit_valid = false;
            let name_idx = tables.push_str(AbiStr::from_str(&insn.field_name));
            IrInsn::LoadFieldAddr {
                dst: insn.dst,
                obj: insn.obj,
                name_idx,
            }
        }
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
        Instruction::PinPtr { dst, src } if !strict_jit => {
            tables.jit_valid = false;
            IrInsn::PinPtr {
                dst: *dst,
                src: *src,
            }
        }
        Instruction::UnpinPtr { pinned } if !strict_jit => {
            tables.jit_valid = false;
            IrInsn::UnpinPtr { view: *pinned }
        }

        other => {
            let reason = self::unsupported::unsupported_reason(other).unwrap_or("unsupported opcode");
            bail!("JIT cannot lower untranslatable opcode: {reason}");
        }
    })
}

#[cfg(test)]
#[path = "ir_lower_tests.rs"]
mod tests;
