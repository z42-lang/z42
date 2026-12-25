//! Per-function prescans: 2B cache participation, 2C promotable-reg residency,
//! dead-bool comparison store elision, and dominating integer constant lookup.

use super::*;
use z42_rs::engine::ir::{
    IrAuxSite, IrBlock, IrCallSite, IrException, IrInsn, IrTerm, IrType, IrVCallSite,
    IR_METHOD_FLAG_SRET,
};

/// Does this instruction participate in the block-local integer-scalar cache?
pub(super) fn instr_uses_int_cache(rt: &[IrType], instr: &IrInsn) -> bool {
    match *instr {
        IrInsn::ConstI32 { dst, .. } | IrInsn::ConstI64 { dst, .. } => {
            rt.get(dst as usize).copied().is_some_and(IrType::is_integer)
        }

        IrInsn::Add { dst, a, b }
        | IrInsn::Sub { dst, a, b }
        | IrInsn::Mul { dst, a, b }
        | IrInsn::Div { dst, a, b }
        | IrInsn::Rem { dst, a, b }
        | IrInsn::BitAnd { dst, a, b }
        | IrInsn::BitOr { dst, a, b }
        | IrInsn::BitXor { dst, a, b }
        | IrInsn::Shl { dst, a, b }
        | IrInsn::Shr { dst, a, b } => is_int_typed(rt, dst, a, b),

        IrInsn::Eq { a, b, .. }
        | IrInsn::Ne { a, b, .. }
        | IrInsn::Lt { a, b, .. }
        | IrInsn::Le { a, b, .. }
        | IrInsn::Gt { a, b, .. }
        | IrInsn::Ge { a, b, .. } => is_int_cmp(rt, a, b),

        IrInsn::Neg { dst, src } | IrInsn::BitNot { dst, src } => {
            is_int_typed_unary(rt, dst, src)
        }

        IrInsn::Convert { src, to_tag, .. } => {
            let src_ty = rt.get(src as usize).copied().unwrap_or(IrType::Unknown);
            (src_ty.is_integer() || src_ty == IrType::F64) && (0x02..=0x09).contains(&to_tag)
        }

        IrInsn::Copy { dst, src } => {
            let dt = rt.get(dst as usize).copied().unwrap_or(IrType::Unknown);
            let st = rt.get(src as usize).copied().unwrap_or(IrType::Unknown);
            dt.is_integer() && st.is_integer()
        }

        _ => false,
    }
}

/// True when a type-check target string carries `$mta:` / `$cta:` markers that depend on the
/// active generic activation and therefore cannot be cached in a site-level `JitTypeCheckIc`.
#[inline]
pub(super) fn has_type_param_markers(s: &str) -> bool {
    s.contains('$') && (s.contains("$mta:") || s.contains("$cta:"))
}

/// If `instr` produces a `Bool` directly in a Cranelift SSA `i8` value eligible for
/// `pending_br_cond` forwarding (static int/float comparison or 64-bit concrete `IsInstance` IC),
/// return `Some(dst)`.
#[inline]
pub(super) fn is_forwardable_cmp(
    rt: &[IrType],
    instr: &IrInsn,
    vcall_sites: &[IrVCallSite],
    aux_sites: &[IrAuxSite],
    allow_vcall_br_forward: bool,
) -> Option<u32> {
    if cfg!(target_pointer_width = "64") {
        if let IrInsn::IsInstance { dst, site, .. } = *instr {
            if is_typed(rt, dst, IrType::Bool) {
                if let Some(IrAuxSite::TypeCheck { class_name, .. }) =
                    aux_sites.get(site as usize)
                {
                    let cls = unsafe { class_name.as_str() };
                    if !has_type_param_markers(cls) {
                        return Some(dst);
                    }
                }
            }
            return None;
        }
        if allow_vcall_br_forward {
            if let IrInsn::VCall { dst, site, .. } = *instr {
                if is_typed(rt, dst, IrType::Bool) {
                    if let Some(vs) = vcall_sites.get(site as usize) {
                        if vs.mta.len == 0
                            && vs.str_intrinsic == z42_rs::engine::ir::IrStrIntrinsic::None
                            && !vs.ic_ptr.is_null()
                            && vs.args.len == 1
                            && !vs.args.ptr.is_null()
                        {
                            let arg0 = unsafe { *vs.args.ptr };
                            let arg_ty = rt.get(arg0 as usize).copied();
                            if arg_ty.is_some_and(|t| t.is_integer() || t == IrType::Unknown) {
                                return Some(dst);
                            }
                        }
                    }
                }
                return None;
            }
        }
    }
    let (dst, a, b) = match *instr {
        IrInsn::Eq { dst, a, b }
        | IrInsn::Ne { dst, a, b }
        | IrInsn::Lt { dst, a, b }
        | IrInsn::Le { dst, a, b }
        | IrInsn::Gt { dst, a, b }
        | IrInsn::Ge { dst, a, b } => (dst, a, b),
        _ => return None,
    };
    if is_typed(rt, dst, IrType::Bool) && (is_int_cmp(rt, a, b) || is_f64_cmp(rt, a, b)) {
        Some(dst)
    } else {
        None
    }
}

/// Visit every register read by `instr`. Exhaustive over [`IrInsn`] so adding
/// any new opcode forces updating this analysis.
pub(super) fn for_each_insn_read(
    instr: &IrInsn,
    call_sites: &[IrCallSite],
    vcall_sites: &[IrVCallSite],
    aux_sites: &[IrAuxSite],
    mut f: impl FnMut(u32),
) {
    use IrInsn as I;
    match *instr {
        I::ConstStr { .. }
        | I::ConstI32 { .. }
        | I::ConstI64 { .. }
        | I::ConstF64 { .. }
        | I::ConstBool { .. }
        | I::ConstChar { .. }
        | I::ConstNull { .. }
        | I::LoadFn { .. }
        | I::Typeof { .. }
        | I::StaticGet { .. }
        | I::StructAlloc { .. }
        | I::DefaultOf { .. }
        | I::MethodTypeArg { .. }
        | I::LoadMethodWitness { .. }
        | I::MethodStructAlloc { .. }
        | I::MethodDefault { .. } => {}

        I::Copy { src, .. }
        | I::ToStr { src, .. }
        | I::Not { src, .. }
        | I::Neg { src, .. }
        | I::BitNot { src, .. }
        | I::Convert { src, .. }
        | I::PinPtr { src, .. } => f(src),

        I::StructCopy { dst, src, .. } | I::StructCopyDynamic { dst, src } => {
            f(dst);
            f(src);
        }

        I::LoadLocalAddr { slot, .. } => f(slot),
        I::UnpinPtr { view } => f(view),
        I::ArrayNew { size, .. } => f(size),
        I::ArrayLen { arr, .. } => f(arr),
        I::StaticSet { val, .. } => f(val),

        I::FieldGet { obj, .. }
        | I::IsInstance { obj, .. }
        | I::AsCast { obj, .. }
        | I::LoadFieldAddr { obj, .. } => f(obj),

        I::StructFieldGetPrim { base, .. } => f(base),

        I::FieldSet { obj, val, .. } => {
            f(obj);
            f(val);
        }
        I::StructFieldSetPrim { base, val, .. } => {
            f(base);
            f(val);
        }

        I::StrConcat { a, b, .. }
        | I::Add { a, b, .. }
        | I::Sub { a, b, .. }
        | I::Mul { a, b, .. }
        | I::Div { a, b, .. }
        | I::Rem { a, b, .. }
        | I::And { a, b, .. }
        | I::Or { a, b, .. }
        | I::BitAnd { a, b, .. }
        | I::BitOr { a, b, .. }
        | I::BitXor { a, b, .. }
        | I::Shl { a, b, .. }
        | I::Shr { a, b, .. }
        | I::Eq { a, b, .. }
        | I::Ne { a, b, .. }
        | I::Lt { a, b, .. }
        | I::Le { a, b, .. }
        | I::Gt { a, b, .. }
        | I::Ge { a, b, .. } => {
            f(a);
            f(b);
        }

        I::ArrayGet { arr, idx, .. } | I::LoadElemAddr { arr, idx, .. } => {
            f(arr);
            f(idx);
        }
        I::ArraySet { arr, idx, val } => {
            f(arr);
            f(idx);
            f(val);
        }

        I::Call { site, .. } => {
            if let Some(cs) = call_sites.get(site as usize) {
                for &r in unsafe { cs.args.as_slice() } {
                    f(r);
                }
            }
        }
        I::VCall { obj, site, .. } => {
            f(obj);
            if let Some(vs) = vcall_sites.get(site as usize) {
                for &r in unsafe { vs.args.as_slice() } {
                    f(r);
                }
            }
        }
        I::CallIndirect { callee, site, .. } => {
            f(callee);
            if let Some(IrAuxSite::CallIndirect { args, .. }) = aux_sites.get(site as usize) {
                for &r in unsafe { args.as_slice() } {
                    f(r);
                }
            }
        }
        I::Builtin { site, .. } => {
            if let Some(IrAuxSite::Builtin { args, .. }) = aux_sites.get(site as usize) {
                for &r in unsafe { args.as_slice() } {
                    f(r);
                }
            }
        }
        I::CallNative { site, .. } => {
            if let Some(IrAuxSite::CallNative { args, .. }) = aux_sites.get(site as usize) {
                for &r in unsafe { args.as_slice() } {
                    f(r);
                }
            }
        }
        I::MkClos { site, .. } => {
            if let Some(IrAuxSite::MkClos { captures, .. }) = aux_sites.get(site as usize) {
                for &r in unsafe { captures.as_slice() } {
                    f(r);
                }
            }
        }
        I::ArrayNewLit { site, .. } => {
            if let Some(IrAuxSite::ArrayNewLit { elems, .. }) = aux_sites.get(site as usize) {
                for &r in unsafe { elems.as_slice() } {
                    f(r);
                }
            }
        }
        I::ObjNew { site, .. } => {
            if let Some(IrAuxSite::ObjNew { args, .. }) = aux_sites.get(site as usize) {
                for &r in unsafe { args.as_slice() } {
                    f(r);
                }
            }
        }
        I::CallNativeVtable { obj, site, .. } => {
            f(obj);
            if let Some(IrAuxSite::CallNativeVtable { args, .. }) = aux_sites.get(site as usize) {
                for &r in unsafe { args.as_slice() } {
                    f(r);
                }
            }
        }
    }
}

/// Compute per-register flag indicating whether a boolean register must be
/// materialized into `frame.regs` memory. A `Bool` register whose ONLY reads in
/// the function are `BrCond` terminators immediately preceded in the same block
/// by a forwardable static `Cmp` needs no `frame.regs` store.
pub(super) fn compute_bool_mem_needed(
    rt: &[IrType],
    max_reg: usize,
    blocks: &[IrBlock],
    insns: &[IrInsn],
    exceptions: &[IrException],
    call_sites: &[IrCallSite],
    vcall_sites: &[IrVCallSite],
    aux_sites: &[IrAuxSite],
    allow_vcall_br_forward: bool,
) -> Vec<bool> {
    let n = rt.len().max(max_reg + 1);
    let mut need_mem = vec![false; n];
    let mut mark = |r: u32| {
        if let Some(slot) = need_mem.get_mut(r as usize) {
            *slot = true;
        }
    };

    for ex in exceptions {
        mark(ex.catch_reg);
    }

    for block in blocks {
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        let slice = &insns[start..end];
        for instr in slice {
            for_each_insn_read(instr, call_sites, vcall_sites, aux_sites, &mut mark);
        }
        match block.terminator {
            IrTerm::RetVoid | IrTerm::Br { .. } => {}
            IrTerm::RetVal { reg } | IrTerm::Throw { reg, .. } => mark(reg),
            IrTerm::BrCond { cond, .. } => {
                let forwarded_by_tail = slice
                    .last()
                    .and_then(|ins| {
                        is_forwardable_cmp(rt, ins, vcall_sites, aux_sites, allow_vcall_br_forward)
                    })
                    == Some(cond);
                if !forwarded_by_tail {
                    mark(cond);
                }
            }
        }
    }
    need_mem
}

/// Precomputed single-definition integer constants together with block dominators
/// so hoisted loop-invariant constants (e.g. `ConstI32 %two, 2` in a preheader)
/// are recognized at `Div`/`Rem` sites in dominated loop blocks.
pub(super) struct DominatingIntConsts {
    idom: Vec<usize>,
    /// Indexed by register: `Some((def_block, def_local_i, const_val))` iff the
    /// register is a non-parameter, non-catch integer local defined exactly once
    /// in the entire function by `ConstI32` or `ConstI64`.
    defs: Vec<Option<(usize, usize, i64)>>,
}

const UNREACHABLE_DOM: usize = usize::MAX;

impl DominatingIntConsts {
    pub(super) fn compute(
        rt: &[IrType],
        max_reg: usize,
        param_count: u32,
        method_flags: u32,
        blocks: &[IrBlock],
        insns: &[IrInsn],
        exceptions: &[IrException],
    ) -> Self {
        let n = rt.len().max(max_reg + 1);
        let first_local = (param_count as usize)
            .saturating_add(usize::from((method_flags & IR_METHOD_FLAG_SRET) != 0));
        let mut def_counts = vec![0u32; n];
        for r in 0..first_local.min(n) {
            def_counts[r] = 2;
        }
        for ex in exceptions {
            if let Some(c) = def_counts.get_mut(ex.catch_reg as usize) {
                *c = c.saturating_add(2);
            }
        }

        let mut candidate = vec![None; n];
        for (bi, block) in blocks.iter().enumerate() {
            let start = block.insns_start as usize;
            let end = start.saturating_add(block.insns_len as usize).min(insns.len());
            for (li, instr) in insns[start..end].iter().enumerate() {
                if let IrInsn::LoadLocalAddr { slot, .. } = *instr {
                    let sidx = slot as usize;
                    if let Some(cnt) = def_counts.get_mut(sidx) {
                        *cnt = cnt.saturating_add(2);
                        candidate[sidx] = None;
                    }
                }
                let Some(dst) = instr.written_reg() else { continue };
                let idx = dst as usize;
                let Some(cnt) = def_counts.get_mut(idx) else { continue };
                *cnt = cnt.saturating_add(1);
                if *cnt == 1 && rt.get(idx).copied().is_some_and(IrType::is_integer) {
                    candidate[idx] = match *instr {
                        IrInsn::ConstI32 { val, .. } => Some((bi, li, val as i64)),
                        IrInsn::ConstI64 { val, .. } => Some((bi, li, val)),
                        _ => None,
                    };
                } else {
                    candidate[idx] = None;
                }
            }
        }

        let idom = compute_idom(blocks, exceptions);
        for slot in &mut candidate {
            if let Some((def_blk, _, _)) = *slot {
                if idom.get(def_blk).copied().unwrap_or(UNREACHABLE_DOM) == UNREACHABLE_DOM {
                    *slot = None;
                }
            }
        }

        Self {
            idom,
            defs: candidate,
        }
    }

    #[inline]
    pub(super) fn lookup(&self, reg: u32, use_block: usize, use_local_i: usize) -> Option<i64> {
        let (def_blk, def_li, val) = (*self.defs.get(reg as usize)?)?;
        if def_blk == use_block {
            (def_li < use_local_i).then_some(val)
        } else if dominates(&self.idom, def_blk, use_block) {
            Some(val)
        } else {
            None
        }
    }
}

pub(super) fn dominates(idom: &[usize], dom: usize, mut node: usize) -> bool {
    if dom == node {
        return idom.get(node).copied().unwrap_or(UNREACHABLE_DOM) != UNREACHABLE_DOM;
    }
    let limit = idom.len();
    let mut steps = 0usize;
    while steps <= limit {
        let parent = idom.get(node).copied().unwrap_or(UNREACHABLE_DOM);
        if parent == UNREACHABLE_DOM || parent == node {
            return false;
        }
        if parent == dom {
            return true;
        }
        node = parent;
        steps += 1;
    }
    false
}

pub(super) fn compute_idom(blocks: &[IrBlock], exceptions: &[IrException]) -> Vec<usize> {
    let nb = blocks.len();
    if nb == 0 {
        return Vec::new();
    }
    let mut succs: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for (bi, block) in blocks.iter().enumerate() {
        match block.terminator {
            IrTerm::Br { target } => {
                let t = target as usize;
                if t < nb {
                    succs[bi].push(t);
                }
            }
            IrTerm::BrCond {
                true_target,
                false_target,
                ..
            } => {
                let t = true_target as usize;
                let f = false_target as usize;
                if t < nb {
                    succs[bi].push(t);
                }
                if f < nb && f != t {
                    succs[bi].push(f);
                }
            }
            IrTerm::RetVoid | IrTerm::RetVal { .. } | IrTerm::Throw { .. } => {}
        }
        for ex in exceptions {
            let start = ex.try_start_block as usize;
            let end = ex.try_end_block as usize;
            let catch_blk = ex.catch_block as usize;
            if bi >= start && bi < end && catch_blk < nb && !succs[bi].contains(&catch_blk) {
                succs[bi].push(catch_blk);
            }
        }
    }

    // Reverse postorder from entry block 0.
    let mut visited = vec![false; nb];
    let mut postorder = Vec::with_capacity(nb);
    let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
    visited[0] = true;
    while let Some((u, idx)) = stack.last_mut() {
        let u_val = *u;
        if *idx < succs[u_val].len() {
            let v = succs[u_val][*idx];
            *idx += 1;
            if !visited[v] {
                visited[v] = true;
                stack.push((v, 0));
            }
        } else {
            postorder.push(u_val);
            stack.pop();
        }
    }
    postorder.reverse();

    let mut rpo_num = vec![UNREACHABLE_DOM; nb];
    for (pos, &b) in postorder.iter().enumerate() {
        rpo_num[b] = pos;
    }

    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for (u, list) in succs.iter().enumerate() {
        if rpo_num[u] == UNREACHABLE_DOM {
            continue;
        }
        for &v in list {
            preds[v].push(u);
        }
    }

    let mut idom = vec![UNREACHABLE_DOM; nb];
    idom[0] = 0;

    let intersect = |mut b1: usize, mut b2: usize, idom: &[usize], rpo: &[usize]| -> usize {
        while b1 != b2 {
            while rpo[b1] > rpo[b2] {
                b1 = idom[b1];
            }
            while rpo[b2] > rpo[b1] {
                b2 = idom[b2];
            }
        }
        b1
    };

    let mut changed = true;
    while changed {
        changed = false;
        for &b in postorder.iter().skip(1) {
            let mut new_idom = UNREACHABLE_DOM;
            for &p in &preds[b] {
                if idom[p] != UNREACHABLE_DOM {
                    new_idom = if new_idom == UNREACHABLE_DOM {
                        p
                    } else {
                        intersect(p, new_idom, &idom, &rpo_num)
                    };
                }
            }
            if new_idom != UNREACHABLE_DOM && idom[b] != new_idom {
                idom[b] = new_idom;
                changed = true;
            }
        }
    }
    idom
}

/// Compute which integer / F64 registers can be promoted to Cranelift `Variable`s.
///
/// Promotion is **non-infectious**: passing a promoted register as a source operand to a
/// helper-backed instruction (`Call`, `VCall`, `FieldSet`, `StaticSet`, `ToStr`, `ObjNew`,
/// `ArrayNew`, etc.) or receiving a typed scalar result from one does not disqualify the
/// register for the whole function; emitters either consume/produce the `Variable` directly
/// on inline fast paths or spill/reload only the touched register around the cold helper.
/// Only address-taken slots (`LoadLocalAddr`), catch targets, and writes whose runtime type
/// is not statically guaranteed to be `Value::I64`/`Value::F64` are disqualified.
pub(super) fn compute_promotable_regs(
    rt: &[IrType],
    max_reg: usize,
    first_local: usize,
    blocks: &[IrBlock],
    insns: &[IrInsn],
    exceptions: &[IrException],
    enable: bool,
) -> Vec<bool> {
    let n = rt.len().max(max_reg + 1);
    let mut ok = vec![false; n];
    if !enable {
        return ok;
    }
    for r in 0..n {
        let t = rt.get(r).copied().unwrap_or(IrType::Unknown);
        ok[r] = t.is_integer() || t == IrType::F64;
    }
    #[inline]
    fn disq(ok: &mut [bool], r: u32) {
        if let Some(slot) = ok.get_mut(r as usize) {
            *slot = false;
        }
    }
    #[inline]
    fn disq_if_param(ok: &mut [bool], first_local: usize, r: u32) {
        // Dynamic dispatch (e.g. VCall on a boxed primitive like `Int32.Equals(int)` or
        // `CompareTo(int)`) can pass a `Value::BoxedStruct` or `Value::Null` into a parameter
        // slot whose static `IrType` is scalar. Keep such parameter registers memory-backed
        // whenever any tag-inspecting or untyped instruction reads them so their runtime tag
        // is never overwritten with a synthetic `TAG_I64`/`TAG_F64`.
        if (r as usize) < first_local {
            disq(ok, r);
        }
    }
    for ex in exceptions {
        disq(&mut ok, ex.catch_reg);
    }
    use IrInsn as I;
    for block in blocks {
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        for instr in &insns[start..end] {
            match *instr {
                I::ConstI32 { dst, .. } | I::ConstI64 { dst, .. } => {
                    if !rt
                        .get(dst as usize)
                        .copied()
                        .is_some_and(IrType::is_integer)
                    {
                        disq(&mut ok, dst);
                    }
                }
                I::ConstF64 { dst, .. } => {
                    if rt.get(dst as usize).copied() != Some(IrType::F64) {
                        disq(&mut ok, dst);
                    }
                }
                I::Add { dst, a, b }
                | I::Sub { dst, a, b }
                | I::Mul { dst, a, b }
                | I::Div { dst, a, b } => {
                    if !(is_int_typed(rt, dst, a, b) || is_f64_typed(rt, dst, a, b)) {
                        disq(&mut ok, dst);
                        disq_if_param(&mut ok, first_local, a);
                        disq_if_param(&mut ok, first_local, b);
                    }
                }
                I::Rem { dst, a, b }
                | I::BitAnd { dst, a, b }
                | I::BitOr { dst, a, b }
                | I::BitXor { dst, a, b }
                | I::Shl { dst, a, b }
                | I::Shr { dst, a, b } => {
                    if !is_int_typed(rt, dst, a, b) {
                        disq(&mut ok, dst);
                        disq_if_param(&mut ok, first_local, a);
                        disq_if_param(&mut ok, first_local, b);
                    }
                }
                I::Neg { dst, src } => {
                    if !(is_int_typed_unary(rt, dst, src) || is_f64_typed_unary(rt, dst, src)) {
                        disq(&mut ok, dst);
                        disq_if_param(&mut ok, first_local, src);
                    }
                }
                I::BitNot { dst, src } => {
                    if !is_int_typed_unary(rt, dst, src) {
                        disq(&mut ok, dst);
                        disq_if_param(&mut ok, first_local, src);
                    }
                }
                I::Eq { dst, a, b }
                | I::Ne { dst, a, b }
                | I::Lt { dst, a, b }
                | I::Le { dst, a, b }
                | I::Gt { dst, a, b }
                | I::Ge { dst, a, b } => {
                    disq(&mut ok, dst);
                    if !(is_int_cmp(rt, a, b) || is_f64_cmp(rt, a, b)) {
                        disq_if_param(&mut ok, first_local, a);
                        disq_if_param(&mut ok, first_local, b);
                    }
                }
                I::Convert { dst, src, to_tag } => {
                    let dst_ty = rt.get(dst as usize).copied().unwrap_or(IrType::Unknown);
                    let to_int = (0x02..=0x09).contains(&to_tag);
                    let to_float = matches!(to_tag, 0x0A | 0x0B);
                    let dst_ok =
                        (to_int && dst_ty.is_integer()) || (to_float && dst_ty == IrType::F64);
                    if !dst_ok {
                        disq(&mut ok, dst);
                    }
                    if !(to_int || to_float) {
                        disq_if_param(&mut ok, first_local, src);
                    }
                }
                I::Copy { dst, src } => {
                    let dt = rt.get(dst as usize).copied().unwrap_or(IrType::Unknown);
                    let st = rt.get(src as usize).copied().unwrap_or(IrType::Unknown);
                    let same_promotable_kind = (dt.is_integer() && st.is_integer())
                        || (dt == IrType::F64 && st == IrType::F64);
                    if !same_promotable_kind {
                        disq(&mut ok, dst);
                        disq_if_param(&mut ok, first_local, src);
                    }
                }

                // Address-taken local: cannot stay in an SSA Variable.
                I::LoadLocalAddr { dst, slot } => {
                    disq(&mut ok, dst);
                    disq(&mut ok, slot);
                }

                // Non-scalar producers that also inspect a source register's runtime tag.
                I::Not { dst, src }
                | I::ToStr { dst, src }
                | I::StructCopy { dst, src, .. }
                | I::StructCopyDynamic { dst, src }
                | I::IsInstance { dst, obj: src, .. }
                | I::AsCast { dst, obj: src, .. }
                | I::PinPtr { dst, src } => {
                    disq(&mut ok, dst);
                    disq_if_param(&mut ok, first_local, src);
                }
                I::And { dst, a, b } | I::Or { dst, a, b } | I::StrConcat { dst, a, b } => {
                    disq(&mut ok, dst);
                    disq_if_param(&mut ok, first_local, a);
                    disq_if_param(&mut ok, first_local, b);
                }

                // Non-scalar producers (dst can never hold a promoted integer/F64).
                I::ConstStr { dst, .. }
                | I::ConstBool { dst, .. }
                | I::ConstChar { dst, .. }
                | I::ConstNull { dst }
                | I::DefaultOf { dst, .. }
                | I::MethodTypeArg { dst, .. }
                | I::MethodDefault { dst, .. }
                | I::LoadMethodWitness { dst, .. }
                | I::MethodStructAlloc { dst, .. }
                | I::Typeof { dst, .. }
                | I::LoadFn { dst, .. }
                | I::StructAlloc { dst, .. }
                | I::ArrayNew { dst, .. }
                | I::ArrayNewLit { dst, .. }
                | I::ObjNew { dst, .. }
                | I::MkClos { dst, .. }
                | I::LoadElemAddr { dst, .. }
                | I::LoadFieldAddr { dst, .. } => disq(&mut ok, dst),

                // Typed scalar producers/consumers with inline fast paths or spill/reload:
                // - receivers / bases / callees stay memory-backed so inline object/array
                //   tag guards never read a stale `frame.regs` slot.
                // - dynamic call / static-get destinations stay memory-backed so runtime tag
                //   mismatches (e.g. generic erasure or mode-mismatch fallbacks) preserve their
                //   exact `Value` tag, while their *source* operands remain non-infectious.
                I::ArrayGet { arr, .. } | I::ArraySet { arr, .. } => disq(&mut ok, arr),
                I::ArrayLen { dst, arr } => {
                    disq(&mut ok, arr);
                    if !rt
                        .get(dst as usize)
                        .copied()
                        .is_some_and(IrType::is_integer)
                    {
                        disq(&mut ok, dst);
                    }
                }
                I::FieldGet { dst, obj, .. } => {
                    disq(&mut ok, obj);
                    // A field kind mismatch falls back to the actual field value.
                    // A native I32 variable would truncate an I64 payload on reload.
                    if rt.get(dst as usize) == Some(&IrType::I32) {
                        disq(&mut ok, dst);
                    }
                }
                I::FieldSet { obj, .. } => disq(&mut ok, obj),
                I::VCall { dst, obj, .. } | I::CallNativeVtable { dst, obj, .. } => {
                    disq(&mut ok, dst);
                    disq(&mut ok, obj);
                }
                I::StructFieldGetPrim { base, .. } | I::StructFieldSetPrim { base, .. } => {
                    disq(&mut ok, base);
                }
                I::CallIndirect { dst, callee, .. } => {
                    disq(&mut ok, dst);
                    disq(&mut ok, callee);
                }
                I::Call { dst, .. }
                | I::Builtin { dst, .. }
                | I::CallNative { dst, .. }
                | I::StaticGet { dst, .. } => disq(&mut ok, dst),
                I::StaticSet { .. } | I::UnpinPtr { .. } => {}
            }
        }
        match block.terminator {
            IrTerm::Throw { reg, .. } => disq_if_param(&mut ok, first_local, reg),
            IrTerm::BrCond { cond, .. }
                if rt.get(cond as usize).copied() != Some(IrType::Bool) =>
            {
                disq_if_param(&mut ok, first_local, cond);
            }
            _ => {}
        }
    }
    ok
}

/// Count per-register definitions and reads across the function (instructions, terminators,
/// and exception catch registers).
pub(super) fn compute_reg_counts(
    max_reg: usize,
    blocks: &[IrBlock],
    insns: &[IrInsn],
    exceptions: &[IrException],
    call_sites: &[IrCallSite],
    vcall_sites: &[IrVCallSite],
    aux_sites: &[IrAuxSite],
) -> (Vec<u32>, Vec<u32>) {
    let mut defs = vec![0u32; max_reg + 1];
    let mut uses = vec![0u32; max_reg + 1];
    let mut mark_use = |r: u32| {
        if let Some(slot) = uses.get_mut(r as usize) {
            *slot = slot.saturating_add(1);
        }
    };
    for ex in exceptions {
        if let Some(slot) = defs.get_mut(ex.catch_reg as usize) {
            *slot = slot.saturating_add(1);
        }
    }
    for block in blocks {
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        for instr in &insns[start..end] {
            if let Some(d) = instr.written_reg() {
                if let Some(slot) = defs.get_mut(d as usize) {
                    *slot = slot.saturating_add(1);
                }
            }
            if let IrInsn::LoadLocalAddr { slot, .. } = *instr {
                if let Some(d) = defs.get_mut(slot as usize) {
                    *d = d.saturating_add(2);
                }
            }
            for_each_insn_read(instr, call_sites, vcall_sites, aux_sites, &mut mark_use);
        }
        match block.terminator {
            IrTerm::RetVal { reg } | IrTerm::Throw { reg, .. } | IrTerm::BrCond { cond: reg, .. } => {
                mark_use(reg);
            }
            IrTerm::RetVoid | IrTerm::Br { .. } => {}
        }
    }
    (defs, uses)
}

/// Mark every register that is read by at least one instruction or terminator.
pub(super) fn compute_reg_reads(
    max_reg: usize,
    blocks: &[IrBlock],
    insns: &[IrInsn],
    call_sites: &[IrCallSite],
    vcall_sites: &[IrVCallSite],
    aux_sites: &[IrAuxSite],
) -> Vec<bool> {
    let mut reads = vec![false; max_reg + 1];
    let mut mark = |r: u32| {
        if let Some(slot) = reads.get_mut(r as usize) {
            *slot = true;
        }
    };
    for block in blocks {
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        for instr in &insns[start..end] {
            for_each_insn_read(instr, call_sites, vcall_sites, aux_sites, &mut mark);
        }
        match block.terminator {
            IrTerm::RetVal { reg } | IrTerm::Throw { reg, .. } | IrTerm::BrCond { cond: reg, .. } => {
                mark(reg);
            }
            IrTerm::RetVoid | IrTerm::Br { .. } => {}
        }
    }
    reads
}

#[inline]
fn is_non_gc_primitive_type(ty: IrType) -> bool {
    ty.is_integer() || matches!(ty, IrType::F32 | IrType::F64 | IrType::Bool | IrType::Char)
}

#[inline]
fn insn_always_non_prim_producer(instr: &IrInsn) -> bool {
    use IrInsn as I;
    matches!(
        instr,
        I::ConstStr { .. }
            | I::StrConcat { .. }
            | I::ToStr { .. }
            | I::ObjNew { .. }
            | I::ArrayNew { .. }
            | I::ArrayNewLit { .. }
            | I::MkClos { .. }
            | I::LoadFn { .. }
            | I::Typeof { .. }
            | I::StructAlloc { .. }
            | I::MethodStructAlloc { .. }
            | I::StructCopy { .. }
            | I::StructCopyDynamic { .. }
            | I::AsCast { .. }
            | I::DefaultOf { .. }
            | I::MethodDefault { .. }
            | I::LoadLocalAddr { .. }
            | I::LoadElemAddr { .. }
            | I::LoadFieldAddr { .. }
            | I::MethodTypeArg { .. }
            | I::LoadMethodWitness { .. }
            | I::PinPtr { .. }
    )
}

#[inline]
fn insn_may_gc_while_args_live(instr: &IrInsn, rt: &[IrType]) -> bool {
    use IrInsn as I;
    match *instr {
        I::ConstI32 { .. }
        | I::ConstI64 { .. }
        | I::ConstF64 { .. }
        | I::ConstBool { .. }
        | I::ConstChar { .. }
        | I::ConstNull { .. }
        | I::Copy { .. }
        | I::Sub { .. }
        | I::Mul { .. }
        | I::Div { .. }
        | I::Rem { .. }
        | I::BitAnd { .. }
        | I::BitOr { .. }
        | I::BitXor { .. }
        | I::BitNot { .. }
        | I::Shl { .. }
        | I::Shr { .. }
        | I::Neg { .. }
        | I::Not { .. }
        | I::And { .. }
        | I::Or { .. }
        | I::Eq { .. }
        | I::Ne { .. }
        | I::Lt { .. }
        | I::Le { .. }
        | I::Gt { .. }
        | I::Ge { .. }
        | I::ArrayLen { .. }
        | I::FieldSet { .. }
        | I::ArraySet { .. }
        | I::StructFieldGetPrim { .. }
        | I::StructFieldSetPrim { .. }
        | I::UnpinPtr { .. } => false,
        I::Add { dst, a, b } => !(rt.get(dst as usize).copied().is_some_and(is_non_gc_primitive_type)
            && rt.get(a as usize).copied().is_some_and(is_non_gc_primitive_type)
            && rt.get(b as usize).copied().is_some_and(is_non_gc_primitive_type)),
        I::Convert { dst, .. } | I::FieldGet { dst, .. } | I::ArrayGet { dst, .. } => {
            !rt.get(dst as usize).copied().is_some_and(is_non_gc_primitive_type)
        }
        _ => true,
    }
}

/// Compute tight `(null_mask, gc_local_mask)` over `first_local..frame_len` (`frame_len <= 128`).
///
/// Always maintains `gc_local_mask ⊆ null_mask` so every slot scanned by GC is initialized to
/// `TAG_NULL` before the entry safepoint. Omits locals that are:
/// - promoted to Cranelift SSA variables,
/// - fused comparison `Bool` registers never stored to memory,
/// - never read (and not address-taken / catch-bound),
/// - definitely assigned before every read with a non-GC primitive type, or
/// - single-block temporaries with no GC-capable instruction between def and last use.
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_local_null_and_gc_masks(
    rt: &[IrType],
    first_local: usize,
    frame_len: usize,
    promoted: &[bool],
    bool_mem_needed: &[bool],
    reg_defs: &[u32],
    reg_reads: &[bool],
    blocks: &[IrBlock],
    insns: &[IrInsn],
    exceptions: &[IrException],
    call_sites: &[IrCallSite],
    vcall_sites: &[IrVCallSite],
    aux_sites: &[IrAuxSite],
) -> (u128, u128) {
    debug_assert!(frame_len <= 128);
    let nb = blocks.len();
    if nb == 0 || first_local >= frame_len {
        return (0, 0);
    }

    let param_mask: u128 = if first_local >= 128 {
        u128::MAX
    } else {
        (1u128 << first_local) - 1
    };

    let mut addr_taken: u128 = 0;
    let mut catch_regs: u128 = 0;
    let mut non_prim_def: u128 = 0;
    for ex in exceptions {
        let r = ex.catch_reg as usize;
        if r < frame_len {
            catch_regs |= 1u128 << r;
        }
    }

    let mut gen: Vec<u128> = vec![0; nb];
    let mut succs: Vec<[usize; 2]> = vec![[usize::MAX; 2]; nb];
    let mut succ_lens: Vec<u8> = vec![0; nb];
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); nb];
    let mut ex_preds: Vec<Vec<(usize, u32)>> = vec![Vec::new(); nb];

    for (bi, block) in blocks.iter().enumerate() {
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        let mut blk_gen: u128 = 0;
        for instr in &insns[start..end] {
            if let IrInsn::LoadLocalAddr { slot, .. } = *instr {
                if (slot as usize) < frame_len {
                    addr_taken |= 1u128 << slot;
                }
            }
            if let Some(d) = instr.written_reg() {
                if (d as usize) < frame_len {
                    let bit = 1u128 << d;
                    blk_gen |= bit;
                    if insn_always_non_prim_producer(instr) {
                        non_prim_def |= bit;
                    }
                }
            }
        }
        gen[bi] = blk_gen;
        match block.terminator {
            IrTerm::Br { target } => {
                let t = target as usize;
                if t < nb {
                    succs[bi][0] = t;
                    succ_lens[bi] = 1;
                    preds[t].push(bi);
                }
            }
            IrTerm::BrCond {
                true_target,
                false_target,
                ..
            } => {
                let t = true_target as usize;
                let f = false_target as usize;
                let mut len = 0usize;
                if t < nb {
                    succs[bi][len] = t;
                    len += 1;
                    preds[t].push(bi);
                }
                if f < nb && f != t {
                    succs[bi][len] = f;
                    len += 1;
                    preds[f].push(bi);
                }
                succ_lens[bi] = len as u8;
            }
            IrTerm::RetVoid | IrTerm::RetVal { .. } | IrTerm::Throw { .. } => {}
        }
        for ex in exceptions {
            let s = ex.try_start_block as usize;
            let e = ex.try_end_block as usize;
            let c = ex.catch_block as usize;
            if bi >= s && bi < e && c < nb {
                ex_preds[c].push((bi, ex.catch_reg));
            }
        }
    }

    // Reachability from entry block 0 (normal + exception edges).
    let mut reachable = vec![false; nb];
    let mut ex_succs: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for (c, list) in ex_preds.iter().enumerate() {
        for &(tb, _) in list {
            ex_succs[tb].push(c);
        }
    }
    let mut work = vec![0usize];
    reachable[0] = true;
    while let Some(u) = work.pop() {
        for i in 0..(succ_lens[u] as usize) {
            let v = succs[u][i];
            if !reachable[v] {
                reachable[v] = true;
                work.push(v);
            }
        }
        for &c in &ex_succs[u] {
            if !reachable[c] {
                reachable[c] = true;
                work.push(c);
            }
        }
    }

    // Forward must-def dataflow (meet = intersection).
    let mut in_def: Vec<u128> = vec![u128::MAX; nb];
    let mut out_def: Vec<u128> = vec![u128::MAX; nb];
    in_def[0] = param_mask;
    out_def[0] = param_mask | gen[0];
    let mut changed = true;
    while changed {
        changed = false;
        for bi in 1..nb {
            if !reachable[bi] {
                continue;
            }
            let mut m = u128::MAX;
            for &p in &preds[bi] {
                if reachable[p] {
                    m &= out_def[p];
                }
            }
            for &(tb, creg) in &ex_preds[bi] {
                if reachable[tb] {
                    let cbit = if (creg as usize) < frame_len {
                        1u128 << creg
                    } else {
                        0
                    };
                    m &= in_def[tb] | cbit;
                }
            }
            if m != in_def[bi] {
                in_def[bi] = m;
                out_def[bi] = m | gen[bi];
                changed = true;
            }
        }
    }

    // Record reads that may occur before a definition AND single-block def/use spans.
    const NO_BLK: u32 = u32::MAX;
    const MULTI_BLK: u32 = u32::MAX - 1;
    let mut def_blk = [NO_BLK; 128];
    let mut def_li = [0u32; 128];
    let mut use_blk = [NO_BLK; 128];
    let mut first_use_li = [u32::MAX; 128];
    let mut last_use_li = [0u32; 128];
    let mut used_in_throw: u128 = 0;
    let mut may_read_before_def: u128 = 0;

    for (bi, block) in blocks.iter().enumerate() {
        if !reachable[bi] {
            continue;
        }
        let start = block.insns_start as usize;
        let end = start.saturating_add(block.insns_len as usize).min(insns.len());
        let mut cur = in_def[bi];
        for (li, instr) in insns[start..end].iter().enumerate() {
            let li_u32 = li as u32;
            let bi_u32 = bi as u32;
            for_each_insn_read(instr, call_sites, vcall_sites, aux_sites, |u| {
                let ui = u as usize;
                if ui < frame_len {
                    if (cur & (1u128 << ui)) == 0 {
                        may_read_before_def |= 1u128 << ui;
                    }
                    if use_blk[ui] == NO_BLK {
                        use_blk[ui] = bi_u32;
                        first_use_li[ui] = li_u32;
                        last_use_li[ui] = li_u32;
                    } else if use_blk[ui] == bi_u32 {
                        if li_u32 < first_use_li[ui] {
                            first_use_li[ui] = li_u32;
                        }
                        if li_u32 > last_use_li[ui] {
                            last_use_li[ui] = li_u32;
                        }
                    } else {
                        use_blk[ui] = MULTI_BLK;
                    }
                }
            });
            if let Some(d) = instr.written_reg() {
                let di = d as usize;
                if di < frame_len {
                    cur |= 1u128 << di;
                    if def_blk[di] == NO_BLK {
                        def_blk[di] = bi_u32;
                        def_li[di] = li_u32;
                    } else {
                        def_blk[di] = MULTI_BLK;
                    }
                }
            }
        }
        let term_li = (end - start) as u32;
        let term_read = match block.terminator {
            IrTerm::RetVal { reg } | IrTerm::BrCond { cond: reg, .. } => Some((reg, false)),
            IrTerm::Throw { reg, .. } => Some((reg, true)),
            IrTerm::RetVoid | IrTerm::Br { .. } => None,
        };
        if let Some((u, is_throw)) = term_read {
            let ui = u as usize;
            if ui < frame_len {
                if (cur & (1u128 << ui)) == 0 {
                    may_read_before_def |= 1u128 << ui;
                }
                if is_throw {
                    used_in_throw |= 1u128 << ui;
                }
                let bi_u32 = bi as u32;
                if use_blk[ui] == NO_BLK {
                    use_blk[ui] = bi_u32;
                    first_use_li[ui] = term_li;
                    last_use_li[ui] = term_li;
                } else if use_blk[ui] == bi_u32 {
                    if term_li < first_use_li[ui] {
                        first_use_li[ui] = term_li;
                    }
                    if term_li > last_use_li[ui] {
                        last_use_li[ui] = term_li;
                    }
                } else {
                    use_blk[ui] = MULTI_BLK;
                }
            }
        }
    }

    let mut null_mask: u128 = 0;
    let mut gc_local_mask: u128 = 0;
    for r in first_local..frame_len {
        let bit = 1u128 << r;
        let is_prom = promoted.get(r).copied().unwrap_or(false);
        let is_fused_bool = !bool_mem_needed.get(r).copied().unwrap_or(true)
            && rt.get(r).copied() == Some(IrType::Bool);
        let pinned = ((addr_taken | catch_regs) & bit) != 0;
        let is_dead = !pinned && !reg_reads.get(r).copied().unwrap_or(true);
        if is_prom || is_fused_bool || is_dead {
            continue;
        }
        let is_non_gc_prim = !pinned
            && (non_prim_def & bit) == 0
            && rt.get(r).copied().is_some_and(is_non_gc_primitive_type);
        if is_non_gc_prim {
            if (may_read_before_def & bit) != 0 {
                null_mask |= bit;
            }
            continue;
        }
        // Single-block non-GC-live temporary (any type, including Ref/Str/Unknown).
        if !pinned
            && (used_in_throw & bit) == 0
            && reg_defs.get(r).copied().unwrap_or(0) == 1
            && def_blk[r] < nb as u32
            && use_blk[r] == def_blk[r]
            && first_use_li[r] > def_li[r]
        {
            let b = &blocks[def_blk[r] as usize];
            let start = b.insns_start as usize;
            let len = b.insns_len as usize;
            let from = def_li[r] as usize + 1;
            let to_excl = (last_use_li[r] as usize + 1).min(len);
            let mut safe = true;
            for j in from..to_excl {
                if insn_may_gc_while_args_live(&insns[start + j], rt) {
                    safe = false;
                    break;
                }
            }
            if safe {
                continue;
            }
        }
        null_mask |= bit;
        gc_local_mask |= bit;
    }

    (null_mask, gc_local_mask)
}

#[cfg(test)]
#[path = "analysis_tests.rs"]
mod analysis_tests;
