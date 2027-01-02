//! Lower a Core [`Function`] + compile-time [`ForwardLookup`] into a pure C ABI
//! [`z42_rs::engine::ir::IrFunction`] shared by optimizing and baseline engines.

mod guarded_filter;
mod insn;
pub(crate) mod lookup;
pub(crate) mod offline;
pub(crate) mod unsupported;

use core::ffi::c_void;
use core::ptr;

use anyhow::Result;
use z42_rs::engine::ir::{
    AbiStr, IrAuxSite, IrBlock, IrCallSite, IrException, IrStrIntrinsic, IrType as AbiIrType,
    IrVCallSite,
};

pub(crate) use crate::metadata::lowered_ir::{CachedIrFunction, LoweredFunction};
use crate::metadata::Function;
use crate::object::tokens::UNRESOLVED;
use crate::zpkg::IrType;

use self::insn::{check_source, check_sources, lower_insn, lower_terminator};
use self::lookup::{CompileLookup, ForwardLookup, StrIntrinsic};

#[inline]
pub(super) fn to_abi_ir_type(ty: IrType) -> AbiIrType {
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

pub(super) fn resolve_label(func: &crate::zpkg::ir::Function, label: &str) -> Result<u32> {
    let idx = crate::metadata::block_position(func, label)
        .ok_or_else(|| anyhow::anyhow!("JIT lowering: branch label `{label}` not found"))?;
    Ok(idx as u32)
}

#[inline]
pub(super) fn has_forwarded_mta_flag(mta: &[std::sync::Arc<str>]) -> u8 {
    u8::from(
        mta.iter()
            .any(|s| crate::zpkg::index::type_param_markers::has_markers(s)),
    )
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
    method_token_at(func, bi, ii)
        .map_or(UNRESOLVED, |a| a.load(std::sync::atomic::Ordering::Relaxed))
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

const INLINE_LAYOUT_SUPPORTED: bool = cfg!(any(
    target_pointer_width = "64",
    all(target_pointer_width = "32", target_endian = "little")
));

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
    if ok {
        to_jit_str_intrinsic(k)
    } else {
        IrStrIntrinsic::None
    }
}

#[inline]
fn lowered_mta_span(mta: &[std::sync::Arc<str>]) -> (z42_abi::types::AbiOpaqueSpan, u8) {
    let ta = crate::object::TypeArgs::intern_strs(mta);
    (
        crate::exec::services::opaque_mta_span(ta.as_arc_slice()),
        u8::from(ta.has_markers()),
    )
}

pub(super) struct LowerTables {
    pub(super) call_sites: Vec<IrCallSite>,
    pub(super) vcall_sites: Vec<IrVCallSite>,
    pub(super) aux_sites: Vec<IrAuxSite>,
    pub(super) strs: Vec<AbiStr>,
    pub(super) jit_valid: bool,
    pub(super) has_unresolved_jit_sites: bool,
}

impl LowerTables {
    pub(super) fn new() -> Self {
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
    pub(super) fn push_call(&mut self, site: IrCallSite) -> u32 {
        let idx = self.call_sites.len() as u32;
        self.call_sites.push(site);
        idx
    }

    #[inline]
    pub(super) fn push_vcall(&mut self, site: IrVCallSite) -> u32 {
        let idx = self.vcall_sites.len() as u32;
        self.vcall_sites.push(site);
        idx
    }

    #[inline]
    pub(super) fn push_aux(&mut self, site: IrAuxSite) -> u32 {
        let idx = self.aux_sites.len() as u32;
        self.aux_sites.push(site);
        idx
    }

    #[inline]
    pub(super) fn push_str(&mut self, s: AbiStr) -> u32 {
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
    let call_init_ready_ptr =
        (&func.call_init_ready as *const std::sync::atomic::AtomicU32).cast::<c_void>();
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

#[cfg(test)]
#[path = "ir_lower_tests.rs"]
mod tests;
