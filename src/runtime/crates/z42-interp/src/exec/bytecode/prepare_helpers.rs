use super::*;

use super::analysis::IrAnalysis;

fn obj_new_target(site: &IrAuxSite) -> Option<(*const c_void, z42_rs::engine::ir::AbiU32Span)> {
    match *site {
        IrAuxSite::ObjNew {
            args,
            object_args_raw,
            site_ptr,
            ctor_known,
            stack_alloc,
            ..
        } if object_args_raw.is_null()
            && !site_ptr.is_null()
            && stack_alloc == 0
            && (ctor_known & 2) == 0 => Some((site_ptr, args)),
        _ => None,
    }
}

pub(super) fn prepare_obj_new_fasts(sites: &[IrAuxSite]) -> Box<[ObjNewFastSlot]> {
    let Some(last) = sites.iter().rposition(|site| obj_new_target(site).is_some()) else {
        return Box::new([]);
    };
    // Bytecode uses the original auxiliary index, so only the suffix can be dropped.
    sites[..=last]
        .iter()
        .map(|site| match obj_new_target(site) {
            Some((ptr, args)) => ObjNewFastSlot::new(ptr, args),
            None => ObjNewFastSlot::empty(),
        })
        .collect()
}

fn vcall_arg(site: &z42_rs::engine::ir::IrVCallSite, max_reg: u32) -> u16 {
    if site.has_forwarded_mta != 0
        || site.mta.len != 0
        || site.str_intrinsic != IrStrIntrinsic::None
        || site.ic_ptr.is_null()
    {
        return VCALL_ARG_INELIGIBLE;
    }
    match site.args.len {
        0 => VCALL_ARG_NONE,
        1 if !site.args.ptr.is_null() => {
            let reg = unsafe { *site.args.ptr };
            if reg < max_reg && reg < u32::from(VCALL_ARG_INELIGIBLE) {
                reg as u16
            } else {
                VCALL_ARG_INELIGIBLE
            }
        }
        _ => VCALL_ARG_INELIGIBLE,
    }
}

pub(super) fn prepare_vcall_pics(
    sites: &[z42_rs::engine::ir::IrVCallSite],
    max_reg: u32,
) -> Box<[VCallLeafPic]> {
    let mut pics = Vec::new();
    for (index, site) in sites.iter().enumerate() {
        let arg = vcall_arg(site, max_reg);
        if pics.is_empty() {
            if arg == VCALL_ARG_INELIGIBLE {
                continue;
            }
            // Mixed programs retain the IR site indices, including the skipped prefix.
            pics.reserve_exact(sites.len());
            pics.resize_with(index, || VCallLeafPic::new(VCALL_ARG_INELIGIBLE));
        }
        pics.push(VCallLeafPic::new(arg));
    }
    pics.into_boxed_slice()
}

// Array fusion replaces the second register with an array/index pair. Only
// the receiver must fit in the packed slot before that choice is made.
pub(super) fn call_operands(
    site: &z42_rs::engine::ir::IrCallSite,
    max_reg: u32,
) -> Option<(u32, u32)> {
    if site.has_forwarded_mta != 0
        || site.mta.len != 0
        || site.str_intrinsic != IrStrIntrinsic::None
        || !site.direct_reader.entry.is_null()
        || site.args.len != 2
        || site.args.ptr.is_null()
    {
        return None;
    }
    let args = unsafe { site.args.as_slice() };
    let (recv, arg1) = (args[0], args[1]);
    (recv < max_reg && recv < u32::from(CALL_FAST_INELIGIBLE) && arg1 < max_reg)
        .then_some((recv, arg1))
}

pub(super) fn packed_call_operands(
    site: &z42_rs::engine::ir::IrCallSite,
    max_reg: u32,
) -> Option<(u16, u16)> {
    let (recv, arg1) = call_operands(site, max_reg)?;
    (arg1 < u32::from(CALL_FAST_INELIGIBLE)).then_some((recv as u16, arg1 as u16))
}

pub(super) fn prepare_call_fasts(
    call_sites: &[z42_rs::engine::ir::IrCallSite],
    max_reg: u32,
    fused_call_tails: Vec<(usize, u8, u16)>,
    fused_array_arg_calls: Vec<(usize, u16, u16)>,
) -> Box<[CallFastSlot]> {
    let mut call_fasts: Box<[CallFastSlot]> = call_sites
        .iter()
        .map(|cs| {
            let (recv, arg1) = packed_call_operands(cs, max_reg)
                .unwrap_or((CALL_FAST_INELIGIBLE, CALL_FAST_INELIGIBLE));
            CallFastSlot {
                mono: AtomicU64::new(MONO_EMPTY),
                ready_ptr: AtomicPtr::new(core::ptr::null_mut()),
                epoch_ptr: AtomicPtr::new(core::ptr::null_mut()),
                amb_ptr: AtomicPtr::new(core::ptr::null_mut()),
                kind: AtomicU8::new(CALL_FAST_NONE),
                tail_flags: 0,
                recv,
                arg1,
                tail_dst: 0,
            }
        })
        .collect();
    for (site_idx, tail_flags, tail_dst) in fused_call_tails {
        if let Some(cf) = call_fasts.get_mut(site_idx) {
            cf.tail_flags = tail_flags;
            cf.tail_dst = tail_dst;
        }
    }
    for (site_idx, arr_u16, idx_u16) in fused_array_arg_calls {
        if let Some(cf) = call_fasts.get_mut(site_idx) {
            cf.tail_flags = CALL_FAST_HAS_ARRAY_ARG;
            cf.arg1 = arr_u16;
            cf.tail_dst = idx_u16;
        }
    }
    call_fasts
}

#[inline]
pub(super) fn as_int_const(insn: &IrInsn) -> Option<(u32, i64)> {
    match *insn {
        IrInsn::ConstI32 { dst, val } => Some((dst, i64::from(val))),
        IrInsn::ConstI64 { dst, val } => Some((dst, val)),
        _ => None,
    }
}

#[inline]
pub(super) fn may_suspend_or_call(insn: &IrInsn) -> bool {
    matches!(
        insn,
        IrInsn::Call { .. }
            | IrInsn::VCall { .. }
            | IrInsn::CallIndirect { .. }
            | IrInsn::Builtin { .. }
            | IrInsn::ObjNew { .. }
            | IrInsn::CallNative { .. }
            | IrInsn::CallNativeVtable { .. }
    )
}

#[inline]
pub(super) fn pow2_shift(val: i64) -> Option<u8> {
    if val >= 2 && (val & (val - 1)) == 0 {
        let shift = val.trailing_zeros() as u8;
        (shift >= 1 && shift < 63).then_some(shift)
    } else {
        None
    }
}

#[inline(always)]
pub(super) fn is_int_reg(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied().is_some_and(IrType::is_integer)
}

#[inline(always)]
pub(super) fn reg_is_i32(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied() == Some(IrType::I32)
}

#[inline(always)]
pub(super) fn encode_add_flags(types: &[IrType], dst: u32, a: u32, b: u32, imm_is_lhs: bool) -> u8 {
    u8::from(reg_is_u64(types, a))
        | (u8::from(reg_is_u64(types, b)) << 1)
        | if imm_is_lhs { ADD_FLAG_IMM_LHS } else { 0 }
        | if reg_is_i32(types, dst) { ADD_FLAG_WRAP_I32 } else { 0 }
}

#[inline(always)]
pub(super) fn encode_sub_flags(types: &[IrType], dst: u32, a: u32, b: u32) -> u8 {
    (if pair_u64(types, a, b) { SUB_FLAG_ANY_U64 } else { 0 })
        | if reg_is_i32(types, dst) { SUB_FLAG_WRAP_I32 } else { 0 }
}

pub(super) fn load_add(
    load: &IrInsn,
    add: &IrInsn,
    types: &[IrType],
    analysis: &IrAnalysis,
) -> Option<(BcOp, usize, usize)> {
    let IrInsn::Add { dst, a, b } = *add else {
        return None;
    };
    let t = match *load {
        IrInsn::ArrayGet { dst, erased: 0, .. } | IrInsn::FieldGet { dst, .. } => dst,
        _ => return None,
    };
    if a == b
        || (a != t && b != t)
        || analysis.pinned[t as usize]
        || analysis.defs[t as usize] != 1
        || analysis.uses[t as usize] != 1
        || !is_int_reg(types, dst)
        || !is_int_reg(types, a)
        || !is_int_reg(types, b)
        || reg_is_u64(types, a)
        || reg_is_u64(types, b)
    {
        return None;
    }
    let acc = if a == t { b as u16 } else { a as u16 };
    let wrap_i32 = reg_is_i32(types, dst);
    let dst = dst as u16;
    let op = match (*load, types.get(t as usize)?) {
        (IrInsn::ArrayGet { arr, idx, .. }, IrType::I32) => BcOp::ArrayGetI32AddI64 {
            wrap_i32,
            dst,
            acc,
            arr: arr as u16,
            idx: idx as u16,
        },
        (IrInsn::ArrayGet { arr, idx, .. }, IrType::I64) => BcOp::ArrayGetI64Add {
            wrap_i32,
            dst,
            acc,
            arr: arr as u16,
            idx: idx as u16,
        },
        (IrInsn::FieldGet { obj, ic_ptr, .. }, IrType::I32 | IrType::I64) if !ic_ptr.is_null() => {
            BcOp::FieldGetAdd {
                wrap_i32,
                dst,
                acc,
                obj: obj as u16,
                ic_ptr,
            }
        }
        _ => return None,
    };
    Some((op, t as usize, usize::from(dst)))
}
