use super::*;

struct IrAnalysis {
    defs: Vec<u32>,
    uses: Vec<u32>,
    pinned: Vec<bool>,
}

impl IrAnalysis {
    fn build(
        ir: &IrFunction,
        blocks: &[IrBlock],
        insns: &[IrInsn],
    ) -> Option<Self> {
        if blocks.is_empty()
            || blocks.len() > usize::from(u16::MAX)
            || ir.max_reg > u32::from(u16::MAX)
        {
            return None;
        }
        let max_reg = ir.max_reg as usize;
        let mut defs = vec![0u32; max_reg];
        let mut uses = vec![0u32; max_reg];
        let mut pinned = vec![false; max_reg];

        if max_reg > 0 {
            pinned[0] = true;
        }
        let sret_extra = u32::from((ir.method_flags & IR_METHOD_FLAG_SRET) != 0);
        let pinned_params = ir.param_count.saturating_add(sret_extra) as usize;
        if pinned_params > max_reg && (ir.param_count > 0 || sret_extra > 0) {
            return None;
        }
        for slot in pinned.iter_mut().take(pinned_params.min(max_reg)) {
            *slot = true;
        }

        let exceptions = unsafe { ir.exceptions() };
        for row in exceptions {
            if row.catch_block != u32::MAX && (row.catch_block as usize) >= blocks.len() {
                return None;
            }
            let r = row.catch_reg as usize;
            if r >= max_reg {
                return None;
            }
            pinned[r] = true;
        }

        let call_sites = unsafe { ir.call_sites() };
        let vcall_sites = unsafe { ir.vcall_sites() };
        let aux_sites = unsafe { ir.aux_sites() };
        let strs = unsafe { ir.strs() };

        let mut mark_use = |r: u32| -> Option<()> {
            let idx = r as usize;
            if idx >= max_reg {
                return None;
            }
            uses[idx] = uses[idx].saturating_add(1);
            Some(())
        };

        for blk in blocks {
            if blk.insns_len > u32::from(u16::MAX) {
                return None;
            }
            let start = blk.insns_start as usize;
            let len = blk.insns_len as usize;
            let end = start.checked_add(len)?;
            let slice = insns.get(start..end)?;

            for insn in slice {
                if let Some(dst) = insn.written_reg() {
                    let d = dst as usize;
                    if d >= max_reg {
                        return None;
                    }
                    defs[d] = defs[d].saturating_add(1);
                }
                use IrInsn::*;
                match *insn {
                    ConstStr { .. }
                    | ConstI32 { .. }
                    | ConstI64 { .. }
                    | ConstF64 { .. }
                    | ConstBool { .. }
                    | ConstChar { .. }
                    | ConstNull { .. }
                    | DefaultOf { .. }
                    | MethodTypeArg { .. }
                    | LoadMethodWitness { .. }
                    | MethodStructAlloc { .. }
                    | MethodDefault { .. } => {}
                    LoadFn { site, .. }
                    | Typeof { site, .. }
                    | StaticGet { site, .. }
                    | StructAlloc { site, .. } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                    }
                    Copy { src, .. }
                    | ToStr { src, .. }
                    | Not { src, .. }
                    | Neg { src, .. }
                    | BitNot { src, .. }
                    | Convert { src, .. }
                    | PinPtr { src, .. } => mark_use(src)?,
                    UnpinPtr { view } => mark_use(view)?,
                    ArrayNew { size, site, .. } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                        mark_use(size)?;
                    }
                    ArrayLen { arr, .. } => mark_use(arr)?,
                    FieldGet { obj, name_idx, .. } | LoadFieldAddr { obj, name_idx, .. } => {
                        if (name_idx as usize) >= strs.len() {
                            return None;
                        }
                        mark_use(obj)?;
                    }
                    IsInstance { obj, site, .. } | AsCast { obj, site, .. } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                        mark_use(obj)?;
                    }
                    StaticSet { val, site, .. } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                        mark_use(val)?;
                    }
                    StructFieldGetPrim { base, site, .. } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                        mark_use(base)?;
                    }
                    LoadLocalAddr { slot, .. } => {
                        mark_use(slot)?;
                        pinned[slot as usize] = true;
                    }
                    StrConcat { a, b, .. }
                    | Add { a, b, .. }
                    | Sub { a, b, .. }
                    | Mul { a, b, .. }
                    | Div { a, b, .. }
                    | Rem { a, b, .. }
                    | And { a, b, .. }
                    | Or { a, b, .. }
                    | BitAnd { a, b, .. }
                    | BitOr { a, b, .. }
                    | BitXor { a, b, .. }
                    | Shl { a, b, .. }
                    | Shr { a, b, .. }
                    | Eq { a, b, .. }
                    | Ne { a, b, .. }
                    | Lt { a, b, .. }
                    | Le { a, b, .. }
                    | Gt { a, b, .. }
                    | Ge { a, b, .. } => {
                        mark_use(a)?;
                        mark_use(b)?;
                    }
                    ArrayGet { arr, idx, .. } | LoadElemAddr { arr, idx, .. } => {
                        mark_use(arr)?;
                        mark_use(idx)?;
                    }
                    FieldSet { obj, val, name_idx, .. } => {
                        if (name_idx as usize) >= strs.len() {
                            return None;
                        }
                        mark_use(obj)?;
                        mark_use(val)?;
                    }
                    StructCopy { dst, src, .. } | StructCopyDynamic { dst, src } => {
                        mark_use(dst)?;
                        mark_use(src)?;
                        pinned[dst as usize] = true;
                    }
                    StructFieldSetPrim { base, val, site } => {
                        if (site as usize) >= aux_sites.len() {
                            return None;
                        }
                        mark_use(base)?;
                        mark_use(val)?;
                    }
                    ArraySet { arr, idx, val } => {
                        mark_use(arr)?;
                        mark_use(idx)?;
                        mark_use(val)?;
                    }
                    Call { site, .. } => {
                        let cs = call_sites.get(site as usize)?;
                        for &r in unsafe { cs.args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    VCall { obj, site, .. } => {
                        mark_use(obj)?;
                        let vs = vcall_sites.get(site as usize)?;
                        for &r in unsafe { vs.args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    Builtin { site, .. } => {
                        let IrAuxSite::Builtin { args, .. } = *aux_sites.get(site as usize)? else {
                            return None;
                        };
                        for &r in unsafe { args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    CallNative { site, .. } => {
                        let IrAuxSite::CallNative { args, .. } = *aux_sites.get(site as usize)?
                        else {
                            return None;
                        };
                        for &r in unsafe { args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    MkClos { site, .. } => {
                        let IrAuxSite::MkClos { captures, .. } = *aux_sites.get(site as usize)?
                        else {
                            return None;
                        };
                        for &r in unsafe { captures.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    CallIndirect { callee, site, .. } => {
                        mark_use(callee)?;
                        let IrAuxSite::CallIndirect { args, .. } = *aux_sites.get(site as usize)?
                        else {
                            return None;
                        };
                        for &r in unsafe { args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    ArrayNewLit { site, .. } => {
                        let IrAuxSite::ArrayNewLit { elems, .. } = *aux_sites.get(site as usize)?
                        else {
                            return None;
                        };
                        for &r in unsafe { elems.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    ObjNew { site, .. } => {
                        let IrAuxSite::ObjNew { args, .. } = *aux_sites.get(site as usize)? else {
                            return None;
                        };
                        for &r in unsafe { args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                    CallNativeVtable { obj, site, .. } => {
                        mark_use(obj)?;
                        let IrAuxSite::CallNativeVtable { args, .. } =
                            *aux_sites.get(site as usize)?
                        else {
                            return None;
                        };
                        for &r in unsafe { args.as_slice() } {
                            mark_use(r)?;
                        }
                    }
                }
            }

            match blk.terminator {
                IrTerm::RetVoid => {}
                IrTerm::RetVal { reg } | IrTerm::Throw { reg, .. } => mark_use(reg)?,
                IrTerm::Br { target } => {
                    if target == u32::MAX || (target as usize) >= blocks.len() {
                        return None;
                    }
                }
                IrTerm::BrCond {
                    cond,
                    true_target,
                    false_target,
                } => {
                    mark_use(cond)?;
                    if true_target == u32::MAX
                        || false_target == u32::MAX
                        || (true_target as usize) >= blocks.len()
                        || (false_target as usize) >= blocks.len()
                    {
                        return None;
                    }
                }
            }
        }

        Some(Self { defs, uses, pinned })
    }
}

#[inline]
fn as_int_const(insn: &IrInsn) -> Option<(u32, i64)> {
    match *insn {
        IrInsn::ConstI32 { dst, val } => Some((dst, i64::from(val))),
        IrInsn::ConstI64 { dst, val } => Some((dst, val)),
        _ => None,
    }
}

#[inline]
fn may_suspend_or_call(insn: &IrInsn) -> bool {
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
fn pow2_shift(val: i64) -> Option<u8> {
    if val >= 2 && (val & (val - 1)) == 0 {
        let shift = val.trailing_zeros() as u8;
        (shift >= 1 && shift < 63).then_some(shift)
    } else {
        None
    }
}

#[inline(always)]
fn is_int_reg(types: &[IrType], r: u32) -> bool {
    types.get(r as usize).copied().is_some_and(IrType::is_integer)
}

#[inline(always)]
fn encode_add_flags(types: &[IrType], a: u32, b: u32, imm_is_lhs: bool) -> u8 {
    u8::from(reg_is_u64(types, a))
        | (u8::from(reg_is_u64(types, b)) << 1)
        | if imm_is_lhs { ADD_FLAG_IMM_LHS } else { 0 }
}

const UNREACHABLE_DOM: usize = usize::MAX;

/// Cooper-Harvey-Kennedy immediate dominators for exception-free CFGs (`blocks[0]` entry).
fn compute_idom(blocks: &[IrBlock]) -> Vec<usize> {
    let nb = blocks.len();
    if nb == 0 {
        return Vec::new();
    }
    let mut succs: Vec<[usize; 2]> = vec![[UNREACHABLE_DOM; 2]; nb];
    let mut succ_lens: Vec<u8> = vec![0; nb];
    for (bi, block) in blocks.iter().enumerate() {
        match block.terminator {
            IrTerm::Br { target } => {
                let t = target as usize;
                if t < nb {
                    succs[bi][0] = t;
                    succ_lens[bi] = 1;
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
                }
                if f < nb && f != t {
                    succs[bi][len] = f;
                    len += 1;
                }
                succ_lens[bi] = len as u8;
            }
            IrTerm::RetVoid | IrTerm::RetVal { .. } | IrTerm::Throw { .. } => {}
        }
    }

    let mut visited = vec![false; nb];
    let mut postorder = Vec::with_capacity(nb);
    let mut stack: Vec<(usize, u8)> = vec![(0, 0)];
    visited[0] = true;
    while let Some((u, idx)) = stack.last_mut() {
        let u_val = *u;
        if *idx < succ_lens[u_val] {
            let v = succs[u_val][*idx as usize];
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
    for u in 0..nb {
        if rpo_num[u] == UNREACHABLE_DOM {
            continue;
        }
        for i in 0..(succ_lens[u] as usize) {
            preds[succs[u][i]].push(u);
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

#[inline]
fn strictly_dominates(idom: &[usize], dom: usize, mut node: usize) -> bool {
    if dom == node {
        return false;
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

enum TriangleAction {
    SetImm { dst: u32, imm: i32 },
    SetReg { dst: u32, src: u32 },
    AddReg { dst: u32, rhs: u32 },
}

fn match_triangle_arm(
    arm_body: &[IrInsn],
    types: &[IrType],
    analysis: &IrAnalysis,
    head_consts: &[Option<i64>],
) -> Option<TriangleAction> {
    let signed_int = |r: u32| is_int_reg(types, r) && !reg_is_u64(types, r);
    match *arm_body {
        [ref ins] => {
            if let Some((dst, val)) = as_int_const(ins) {
                if signed_int(dst) {
                    if let Ok(imm) = i32::try_from(val) {
                        return Some(TriangleAction::SetImm { dst, imm });
                    }
                }
            }
            match *ins {
                IrInsn::Copy { dst, src } if signed_int(dst) && signed_int(src) => {
                    if let Some(imm) = head_consts
                        .get(src as usize)
                        .copied()
                        .flatten()
                        .and_then(|v| i32::try_from(v).ok())
                    {
                        Some(TriangleAction::SetImm { dst, imm })
                    } else {
                        Some(TriangleAction::SetReg { dst, src })
                    }
                }
                IrInsn::Add { dst, a, b } if signed_int(dst) && signed_int(a) && signed_int(b) => {
                    if a == dst {
                        Some(TriangleAction::AddReg { dst, rhs: b })
                    } else if b == dst {
                        Some(TriangleAction::AddReg { dst, rhs: a })
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        [ref first, IrInsn::Copy { dst, src }] if signed_int(dst) => {
            let tmp_dead = !analysis.pinned[src as usize]
                && analysis.defs[src as usize] == 1
                && analysis.uses[src as usize] == 1;
            if !tmp_dead {
                return None;
            }
            if let Some((c_dst, val)) = as_int_const(first) {
                if c_dst == src {
                    if let Ok(imm) = i32::try_from(val) {
                        return Some(TriangleAction::SetImm { dst, imm });
                    }
                }
            }
            if let IrInsn::Add { dst: a_dst, a, b } = *first {
                if a_dst == src && signed_int(a) && signed_int(b) {
                    if a == dst {
                        return Some(TriangleAction::AddReg { dst, rhs: b });
                    } else if b == dst {
                        return Some(TriangleAction::AddReg { dst, rhs: a });
                    }
                }
            }
            None
        }
        _ => None,
    }
}

enum DiamondArm {
    CopyReg {
        dst: u32,
        src: u32,
    },
    /// Compute `scratch = src + imm` via `BcOp::AddImm`, then conditionally select into `dst`.
    /// `scratch` is an arm-local dead temp/const register (or `None` to borrow the dead `Cmp` dst).
    AddImm {
        dst: u32,
        src: u32,
        imm: i32,
        scratch: Option<u32>,
        add_ii: u16,
    },
    /// Materialize `scratch = imm` via `BcOp::ConstI64`, then conditionally select into `dst`.
    SetImm {
        dst: u32,
        imm: i64,
        scratch: Option<u32>,
    },
}

impl DiamondArm {
    fn dst(&self) -> u32 {
        match *self {
            Self::CopyReg { dst, .. } | Self::AddImm { dst, .. } | Self::SetImm { dst, .. } => dst,
        }
    }

    fn src_reg(&self) -> Option<u32> {
        match *self {
            Self::CopyReg { src, .. } | Self::AddImm { src, .. } => Some(src),
            Self::SetImm { .. } => None,
        }
    }
}

/// True when `ins` unconditionally produces an `I64` runtime value (or traps
/// before reaching any subsequent instruction) for a signed integer register.
fn is_guaranteed_i64_def(ins: &IrInsn, types: &[IrType]) -> bool {
    match *ins {
        IrInsn::ConstI32 { dst, .. }
        | IrInsn::ConstI64 { dst, .. }
        | IrInsn::Add { dst, .. }
        | IrInsn::Sub { dst, .. }
        | IrInsn::Mul { dst, .. }
        | IrInsn::Div { dst, .. }
        | IrInsn::Rem { dst, .. }
        | IrInsn::BitAnd { dst, .. }
        | IrInsn::BitOr { dst, .. }
        | IrInsn::BitXor { dst, .. }
        | IrInsn::Shl { dst, .. }
        | IrInsn::Shr { dst, .. }
        | IrInsn::Neg { dst, .. }
        | IrInsn::BitNot { dst, .. }
        | IrInsn::ArrayLen { dst, .. } => is_int_reg(types, dst) && !reg_is_u64(types, dst),
        _ => false,
    }
}

/// True when `reg` is guaranteed to hold an initialized `value_tag::I64` at the
/// tail of `b_idx` so speculative `BcOp::AddImm` cannot introduce a spurious
/// type/null error on an untaken diamond arm.
fn is_definitely_i64_at(
    reg: u32,
    b_idx: usize,
    body_prefix: &[IrInsn],
    ir: &IrFunction,
    blocks: &[IrBlock],
    insns: &[IrInsn],
    types: &[IrType],
    idom: &[usize],
) -> bool {
    if !is_int_reg(types, reg) || reg_is_u64(types, reg) {
        return false;
    }
    // Fast case: last write to `reg` in the branch block itself produces I64.
    for ins in body_prefix.iter().rev() {
        if ins.written_reg() == Some(reg) {
            return is_guaranteed_i64_def(ins, types);
        }
    }
    // Otherwise require `reg` not to be a caller-supplied param, have at least
    // one definition strictly dominating `b_idx`, and every definition produce I64.
    if reg < ir.param_count || idom.is_empty() {
        return false;
    }
    let mut has_dom_def = false;
    for (bi, blk) in blocks.iter().enumerate() {
        let s = blk.insns_start as usize;
        let e = s + blk.insns_len as usize;
        for ins in &insns[s..e] {
            if ins.written_reg() == Some(reg) {
                if !is_guaranteed_i64_def(ins, types) {
                    return false;
                }
                if strictly_dominates(idom, bi, b_idx) {
                    has_dom_def = true;
                }
            }
        }
    }
    has_dom_def
}

/// Match a pure single-predecessor diamond arm writing one signed integer register
/// (`Copy`, `ConstI32/I64`, or `src +/- imm32` with optional arm-local const/temp).
fn match_diamond_arm(
    arm_body: &[IrInsn],
    types: &[IrType],
    analysis: &IrAnalysis,
    head_consts: &[Option<i64>],
) -> Option<DiamondArm> {
    let signed_int = |r: u32| is_int_reg(types, r) && !reg_is_u64(types, r);
    let is_local_dead = |r: u32| {
        !analysis.pinned[r as usize]
            && analysis.defs[r as usize] == 1
            && analysis.uses[r as usize] == 1
    };
    let match_add_sub = |ins: &IrInsn,
                         ii: u16,
                         local_const: Option<(u32, i64)>,
                         explicit_scratch: Option<u32>,
                         final_dst: Option<u32>|
     -> Option<DiamondArm> {
        let lookup_const = |r: u32| -> Option<i64> {
            if let Some((cr, cv)) = local_const {
                if cr == r {
                    return Some(cv);
                }
            }
            head_consts.get(r as usize).copied().flatten()
        };
        match *ins {
            IrInsn::Add { dst, a, b } if signed_int(dst) && signed_int(a) && signed_int(b) => {
                let target_dst = final_dst.unwrap_or(dst);
                if let Some(imm) = lookup_const(b).and_then(|v| i32::try_from(v).ok()) {
                    let scratch = explicit_scratch.or(local_const.filter(|&(cr, _)| cr == b).map(|(cr, _)| cr));
                    return Some(DiamondArm::AddImm {
                        dst: target_dst,
                        src: a,
                        imm,
                        scratch,
                        add_ii: ii,
                    });
                }
                if let Some(imm) = lookup_const(a).and_then(|v| i32::try_from(v).ok()) {
                    let scratch = explicit_scratch.or(local_const.filter(|&(cr, _)| cr == a).map(|(cr, _)| cr));
                    return Some(DiamondArm::AddImm {
                        dst: target_dst,
                        src: b,
                        imm,
                        scratch,
                        add_ii: ii,
                    });
                }
                None
            }
            IrInsn::Sub { dst, a, b } if signed_int(dst) && signed_int(a) && signed_int(b) => {
                let target_dst = final_dst.unwrap_or(dst);
                let imm = lookup_const(b)
                    .and_then(|v| v.checked_neg())
                    .and_then(|v| i32::try_from(v).ok())?;
                let scratch = explicit_scratch.or(local_const.filter(|&(cr, _)| cr == b).map(|(cr, _)| cr));
                Some(DiamondArm::AddImm {
                    dst: target_dst,
                    src: a,
                    imm,
                    scratch,
                    add_ii: ii,
                })
            }
            _ => None,
        }
    };

    match *arm_body {
        [ref ins] => {
            if let Some((dst, val)) = as_int_const(ins) {
                if signed_int(dst) {
                    return Some(DiamondArm::SetImm {
                        dst,
                        imm: val,
                        scratch: None,
                    });
                }
            }
            if let IrInsn::Copy { dst, src } = *ins {
                if signed_int(dst) && signed_int(src) {
                    return Some(DiamondArm::CopyReg { dst, src });
                }
            }
            match_add_sub(ins, 0, None, None, None)
        }
        [ref first, IrInsn::Copy { dst, src }] if signed_int(dst) => {
            if !is_local_dead(src) {
                return None;
            }
            if let Some((c_dst, val)) = as_int_const(first) {
                if c_dst == src {
                    return Some(DiamondArm::SetImm {
                        dst,
                        imm: val,
                        scratch: Some(src),
                    });
                }
            }
            if let Some(op_dst) = first.written_reg() {
                if op_dst == src {
                    return match_add_sub(first, 0, None, Some(src), Some(dst));
                }
            }
            None
        }
        [ref c_ins, ref op_ins] => {
            let (c_reg, c_val) = as_int_const(c_ins)?;
            if !is_local_dead(c_reg) {
                return None;
            }
            match_add_sub(op_ins, 1, Some((c_reg, c_val)), None, None)
        }
        [ref c_ins, ref op_ins, IrInsn::Copy { dst, src }] if signed_int(dst) => {
            let (c_reg, c_val) = as_int_const(c_ins)?;
            if !is_local_dead(c_reg) || !is_local_dead(src) || c_reg == src {
                return None;
            }
            if op_ins.written_reg() == Some(src) {
                return match_add_sub(op_ins, 1, Some((c_reg, c_val)), Some(src), Some(dst));
            }
            None
        }
        _ => None,
    }
}

impl Program {
    pub(crate) fn prepare(ir: &IrFunction, tails: &[Option<SuperInsn>]) -> Option<Box<Self>> {
        let blocks = unsafe { ir.blocks() };
        let insns = unsafe { ir.insns() };
        let types = unsafe { ir.reg_types() };
        let strs = unsafe { ir.strs() };
        let vcall_sites = unsafe { ir.vcall_sites() };
        let call_sites = unsafe { ir.call_sites() };
        if blocks.len() != tails.len() {
            return None;
        }

        let analysis = IrAnalysis::build(ir, blocks, insns)?;
        let max_reg = ir.max_reg as usize;

        let cap = insns.len() + blocks.len();
        let mut starts = Vec::with_capacity(blocks.len());
        let mut code = Vec::with_capacity(cap);
        let mut locs = Vec::with_capacity(cap);
        let mut dead_code = Vec::with_capacity(cap);

        // Single-def unpinned integer constants whose defining block strictly dominates
        // a target block (only enabled when `exceptions_len == 0` so no in-function catch
        // block can be entered from a partially executed defining block).
        let idom: Vec<usize> = if ir.exceptions_len == 0 && blocks.len() > 1 {
            compute_idom(blocks)
        } else {
            Vec::new()
        };
        let mut pred_count: Vec<u32> = vec![0; blocks.len()];
        if ir.exceptions_len == 0 && blocks.len() > 2 {
            for blk in blocks {
                match blk.terminator {
                    IrTerm::Br { target } => {
                        if let Some(c) = pred_count.get_mut(target as usize) {
                            *c += 1;
                        }
                    }
                    IrTerm::BrCond {
                        true_target,
                        false_target,
                        ..
                    } => {
                        if let Some(c) = pred_count.get_mut(true_target as usize) {
                            *c += 1;
                        }
                        if let Some(c) = pred_count.get_mut(false_target as usize) {
                            *c += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut skipped_blocks: Vec<bool> = vec![false; blocks.len()];
        let mut dom_consts: Vec<(usize, usize, i64)> = Vec::new();
        if !idom.is_empty() {
            for (bi, blk) in blocks.iter().enumerate() {
                if idom[bi] == UNREACHABLE_DOM {
                    continue;
                }
                let start = blk.insns_start as usize;
                let end = start + blk.insns_len as usize;
                for insn in &insns[start..end] {
                    if let Some((c_reg, c_val)) = as_int_const(insn) {
                        let r = c_reg as usize;
                        if !analysis.pinned[r] && analysis.defs[r] == 1 {
                            dom_consts.push((bi, r, c_val));
                        }
                    }
                }
            }
        }
        let mut block_consts: Vec<Option<i64>> = vec![None; max_reg];
        // Intra-block slot index of an unpinned single-def single-use `ConstI64` emitted in
        // the current block without an intervening call/suspend point. Marked dead ONLY at the
        // exact moment a consumer instruction actually embeds that register as an immediate.
        let mut elidable_slot: Vec<Option<usize>> = vec![None; max_reg];

        let mut u16_pc_targets: Vec<(usize, usize)> = Vec::new();
        let mut fused_call_tails: Vec<(usize, u8, u16)> = Vec::new();
        let mut fused_array_arg_calls: Vec<(usize, u16, u16)> = Vec::new();
        let mut any_dead = false;

        macro_rules! push_op {
            ($op:expr, $loc:expr) => {{
                code.push($op);
                locs.push($loc);
                dead_code.push(false);
            }};
        }

        macro_rules! mark_absorbed {
            ($reg:expr) => {{
                if let Some(slot_idx) = elidable_slot[$reg as usize].take() {
                    dead_code[slot_idx] = true;
                    any_dead = true;
                }
            }};
        }

        for (b_idx, (blk, tail)) in blocks.iter().zip(tails).enumerate() {
            let block_code_start = code.len();
            starts.push(u32::try_from(block_code_start).ok()?);
            if skipped_blocks[b_idx] {
                continue;
            }

            block_consts.fill(None);
            if !dom_consts.is_empty() && idom[b_idx] != UNREACHABLE_DOM {
                for &(def_blk, r, val) in &dom_consts {
                    if strictly_dominates(&idom, def_blk, b_idx) {
                        block_consts[r] = Some(val);
                    }
                }
            }
            elidable_slot.fill(None);

            let b_start = blk.insns_start as usize;
            let b_len = blk.insns_len as usize;
            let body = &insns[b_start..b_start + b_len];
            let b_u16 = b_idx as u16;

            let has_cmp_tail = b_len > 0
                && match *tail {
                    Some(SuperInsn::CmpBr { dst, typed, .. }) => {
                        typed || (!analysis.pinned[dst as usize] && analysis.uses[dst as usize] == 1)
                    }
                    _ => false,
                };
            let add_cmp_candidate = if has_cmp_tail && b_len >= 2 {
                match *tail {
                    Some(SuperInsn::CmpBr {
                        a,
                        b,
                        dst,
                        typed: true,
                        ..
                    }) if !analysis.pinned[dst as usize]
                        && analysis.uses[dst as usize] == 1
                        && a != b
                        && is_int_reg(types, a)
                        && is_int_reg(types, b)
                        && !reg_is_u64(types, a)
                        && !reg_is_u64(types, b) =>
                    {
                        match body[b_len - 2] {
                            IrInsn::Add {
                                dst: ad,
                                a: aa,
                                b: ab,
                            } if is_int_reg(types, ad)
                                && is_int_reg(types, aa)
                                && is_int_reg(types, ab)
                                && (ad == a || ad == b) =>
                            {
                                let step_reg = if ad == aa && ad != ab {
                                    Some(ab)
                                } else if ad == ab && ad != aa {
                                    Some(aa)
                                } else {
                                    None
                                };
                                step_reg
                                    .filter(|&sr| sr != a && sr != b && !reg_is_u64(types, sr))
                                    .map(|sr| (ad, sr, false))
                            }
                            IrInsn::Sub {
                                dst: sd,
                                a: sa,
                                b: sb,
                            } if is_int_reg(types, sd)
                                && is_int_reg(types, sa)
                                && is_int_reg(types, sb)
                                && sd == sa
                                && sd != sb
                                && (sd == a || sd == b)
                                && sb != a
                                && sb != b
                                && !reg_is_u64(types, sb) =>
                            {
                                Some((sd, sb, true))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                }
            } else {
                None
            };
            let array_cmp_candidate = if has_cmp_tail && add_cmp_candidate.is_none() && b_len >= 2 {
                match *tail {
                    Some(SuperInsn::CmpBr {
                        a,
                        b,
                        dst,
                        typed: true,
                        unsigned: false,
                        ..
                    }) if !analysis.pinned[dst as usize]
                        && analysis.uses[dst as usize] == 1
                        && a != b
                        && is_int_reg(types, a)
                        && is_int_reg(types, b)
                        && !reg_is_u64(types, a)
                        && !reg_is_u64(types, b) =>
                    {
                        match body[b_len - 2] {
                            IrInsn::ArrayGet {
                                dst: t,
                                arr,
                                idx,
                                erased: 0,
                            } if types.get(t as usize).copied() == Some(IrType::I32)
                                && !analysis.pinned[t as usize]
                                && analysis.defs[t as usize] == 1
                                && analysis.uses[t as usize] == 1
                                && (t == a || t == b) =>
                            {
                                Some((t, arr, idx))
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                }
            } else {
                None
            };
            let has_backedge_br = matches!(
                blk.terminator,
                IrTerm::Br { target } if (target as usize) <= b_idx
            );
            // Fuse trailing integer `Add` or `Sub` with a back-edge `Br`.
            let has_arith_backedge_tail = has_backedge_br
                && b_len > 0
                && matches!(
                    body[b_len - 1],
                    IrInsn::Add { a, b, .. } | IrInsn::Sub { a, b, .. }
                        if is_int_reg(types, a) && is_int_reg(types, b)
                );

            let body_end = if add_cmp_candidate.is_some() || array_cmp_candidate.is_some() {
                b_len - 2
            } else if has_cmp_tail || has_arith_backedge_tail {
                b_len - 1
            } else {
                b_len
            };

            let mut ii = 0usize;
            while ii < body_end {
                let insn = &body[ii];
                if let Some((c_reg, c_val)) = as_int_const(insn) {
                    let c_idx = c_reg as usize;
                    let slot_idx = code.len();
                    push_op!(
                        BcOp::ConstI64 {
                            dst: c_reg as u16,
                            val: c_val,
                        },
                        (b_u16, ii as u16)
                    );
                    if !analysis.pinned[c_idx] {
                        block_consts[c_idx] = Some(c_val);
                        if analysis.defs[c_idx] == 1 && analysis.uses[c_idx] == 1 {
                            elidable_slot[c_idx] = Some(slot_idx);
                        } else {
                            elidable_slot[c_idx] = None;
                        }
                    } else {
                        block_consts[c_idx] = None;
                        elidable_slot[c_idx] = None;
                    }
                    ii += 1;
                    continue;
                }

                // Fuse adjacent `t = i32_arr[idx]; dst = acc + t` when `t` has a single dead use.
                if ii + 1 < body_end {
                    if let IrInsn::ArrayGet {
                        dst: t,
                        arr,
                        idx,
                        erased: 0,
                    } = *insn
                    {
                        if types.get(t as usize).copied() == Some(IrType::I32)
                            && !analysis.pinned[t as usize]
                            && analysis.defs[t as usize] == 1
                            && analysis.uses[t as usize] == 1
                        {
                            if let IrInsn::Add { dst: d, a, b } = body[ii + 1] {
                                if is_int_reg(types, d)
                                    && is_int_reg(types, a)
                                    && is_int_reg(types, b)
                                    && !reg_is_u64(types, a)
                                    && !reg_is_u64(types, b)
                                {
                                    let acc = if a == t && b != t {
                                        Some(b)
                                    } else if b == t && a != t {
                                        Some(a)
                                    } else {
                                        None
                                    };
                                    if let Some(acc) = acc {
                                        block_consts[t as usize] = None;
                                        elidable_slot[t as usize] = None;
                                        block_consts[d as usize] = None;
                                        elidable_slot[d as usize] = None;
                                        push_op!(
                                            BcOp::ArrayGetI32AddI64 {
                                                dst: d as u16,
                                                acc: acc as u16,
                                                arr: arr as u16,
                                                idx: idx as u16,
                                            },
                                            (b_u16, ii as u16)
                                        );
                                        ii += 2;
                                        continue;
                                    }
                                }
                            }
                        }
                        if t < ir.max_reg
                            && arr < ir.max_reg
                            && idx < ir.max_reg
                            && !analysis.pinned[t as usize]
                            && analysis.defs[t as usize] == 1
                            && analysis.uses[t as usize] == 1
                        {
                            if let IrInsn::Call {
                                dst: call_dst,
                                site,
                            } = body[ii + 1]
                            {
                                if call_dst < ir.max_reg {
                                    if let (
                                        Some(cs),
                                        Ok(site_u16),
                                        Ok(call_dst_u16),
                                        Ok(arr_u16),
                                        Ok(idx_u16),
                                    ) = (
                                        call_sites.get(site as usize),
                                        u16::try_from(site),
                                        u16::try_from(call_dst),
                                        u16::try_from(arr),
                                        u16::try_from(idx),
                                    ) {
                                        if arr_u16 < CALL_FAST_INELIGIBLE
                                            && idx_u16 < CALL_FAST_INELIGIBLE
                                            && cs.has_forwarded_mta == 0
                                            && cs.mta.len == 0
                                            && cs.str_intrinsic == IrStrIntrinsic::None
                                            && cs.direct_reader.entry.is_null()
                                            && cs.args.len == 2
                                            && !cs.args.ptr.is_null()
                                        {
                                            let args = unsafe { cs.args.as_slice() };
                                            let recv = args[0];
                                            let next_consumes_call_dst = ii + 2 < body_end
                                                && match body[ii + 2] {
                                                    IrInsn::Convert { src, .. } => src == call_dst,
                                                    IrInsn::Add { a, b, .. } => {
                                                        a == call_dst || b == call_dst
                                                    }
                                                    _ => false,
                                                };
                                            if args[1] == t
                                                && recv != t
                                                && recv < ir.max_reg
                                                && recv < u32::from(CALL_FAST_INELIGIBLE)
                                                && !next_consumes_call_dst
                                            {
                                                elidable_slot.fill(None);
                                                block_consts[t as usize] = None;
                                                block_consts[call_dst as usize] = None;
                                                fused_array_arg_calls.push((
                                                    site as usize,
                                                    arr_u16,
                                                    idx_u16,
                                                ));
                                                push_op!(
                                                    BcOp::Call {
                                                        dst: call_dst_u16,
                                                        site: site_u16,
                                                        block: b_u16,
                                                        ii: (ii + 1) as u16,
                                                    },
                                                    (b_u16, (ii + 1) as u16)
                                                );
                                                ii += 2;
                                                continue;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // Fuse 2-arg CallFastSlot-eligible `Call` with trailing `Convert` and/or
                    // integer `Add` when intermediate temps are single-def, single-use, unpinned.
                    if let IrInsn::Call { dst: call_dst, site } = *insn {
                        if call_dst < ir.max_reg
                            && !analysis.pinned[call_dst as usize]
                            && analysis.defs[call_dst as usize] == 1
                            && analysis.uses[call_dst as usize] == 1
                        {
                            if let (Ok(call_dst_u16), Ok(site_u16)) =
                                (u16::try_from(call_dst), u16::try_from(site))
                            {
                                let eligible = call_sites.get(site as usize).is_some_and(|cs| {
                                    cs.has_forwarded_mta == 0
                                        && cs.mta.len == 0
                                        && cs.str_intrinsic == IrStrIntrinsic::None
                                        && cs.direct_reader.entry.is_null()
                                        && cs.args.len == 2
                                        && !cs.args.ptr.is_null()
                                        && {
                                            let args = unsafe { cs.args.as_slice() };
                                            args[0] < ir.max_reg
                                                && args[1] < ir.max_reg
                                                && args[0] < u32::from(CALL_FAST_INELIGIBLE)
                                                && args[1] < u32::from(CALL_FAST_INELIGIBLE)
                                        }
                                });
                                if eligible {
                                    // Pattern A: `call_dst = Call; cv_dst = Convert(call_dst, to_tag)`
                                    // optionally followed by `add_dst = Add(acc, cv_dst)`.
                                    if let IrInsn::Convert {
                                        dst: cv_dst,
                                        src,
                                        to_tag,
                                    } = body[ii + 1]
                                    {
                                        if src == call_dst
                                            && cv_dst < ir.max_reg
                                            && matches!(
                                                types.get(call_dst as usize),
                                                Some(IrType::Unknown)
                                            )
                                            && is_fast_convert_prim_tag(to_tag)
                                        {
                                            if let Ok(cv_dst_u16) = u16::try_from(cv_dst) {
                                                let mut add_pair: Option<(u16, u16)> = None;
                                                if ii + 2 < body_end
                                                    && matches!(to_tag, type_tag::I32 | type_tag::I64)
                                                    && !analysis.pinned[cv_dst as usize]
                                                    && analysis.defs[cv_dst as usize] == 1
                                                    && analysis.uses[cv_dst as usize] == 1
                                                {
                                                    if let IrInsn::Add { dst: d, a, b } =
                                                        body[ii + 2]
                                                    {
                                                        if d < ir.max_reg
                                                            && is_int_reg(types, d)
                                                            && is_int_reg(types, a)
                                                            && is_int_reg(types, b)
                                                            && !reg_is_u64(types, a)
                                                            && !reg_is_u64(types, b)
                                                        {
                                                            let acc = if a == cv_dst && b != cv_dst
                                                            {
                                                                Some(b)
                                                            } else if b == cv_dst && a != cv_dst {
                                                                Some(a)
                                                            } else {
                                                                None
                                                            };
                                                            if let Some(acc) = acc {
                                                                if acc != call_dst {
                                                                    if let (Ok(acc_u16), Ok(d_u16)) =
                                                                        (u16::try_from(acc), u16::try_from(d))
                                                                    {
                                                                        add_pair = Some((acc_u16, d_u16));
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                elidable_slot.fill(None);
                                                block_consts[call_dst as usize] = None;
                                                block_consts[cv_dst as usize] = None;
                                                let (op_dst, tail_flags, tail_dst, advance) =
                                                    if let Some((acc_u16, d_u16)) = add_pair {
                                                        block_consts[usize::from(d_u16)] = None;
                                                        (
                                                            acc_u16,
                                                            CALL_FAST_HAS_ADD | to_tag,
                                                            d_u16,
                                                            3,
                                                        )
                                                    } else {
                                                        (call_dst_u16, to_tag, cv_dst_u16, 2)
                                                    };
                                                fused_call_tails.push((
                                                    site as usize,
                                                    tail_flags,
                                                    tail_dst,
                                                ));
                                                push_op!(
                                                    BcOp::Call {
                                                        dst: op_dst,
                                                        site: site_u16,
                                                        block: b_u16,
                                                        ii: ii as u16,
                                                    },
                                                    (b_u16, ii as u16)
                                                );
                                                ii += advance;
                                                continue;
                                            }
                                        }
                                    }
                                    // Pattern B: `call_dst = Call; add_dst = Add(acc, call_dst)`.
                                    if let IrInsn::Add { dst: d, a, b } = body[ii + 1] {
                                        let acc = if a == call_dst && b != call_dst {
                                            Some(b)
                                        } else if b == call_dst && a != call_dst {
                                            Some(a)
                                        } else {
                                            None
                                        };
                                        if let Some(acc) = acc {
                                            let call_dst_ok = is_int_reg(types, call_dst)
                                                || matches!(
                                                    types.get(call_dst as usize),
                                                    Some(IrType::Unknown)
                                                );
                                            if d < ir.max_reg
                                                && call_dst_ok
                                                && is_int_reg(types, d)
                                                && is_int_reg(types, acc)
                                                && !reg_is_u64(types, a)
                                                && !reg_is_u64(types, b)
                                            {
                                                if let (Ok(acc_u16), Ok(d_u16)) =
                                                    (u16::try_from(acc), u16::try_from(d))
                                                {
                                                    elidable_slot.fill(None);
                                                    block_consts[call_dst as usize] = None;
                                                    block_consts[d as usize] = None;
                                                    fused_call_tails.push((
                                                        site as usize,
                                                        CALL_FAST_HAS_ADD,
                                                        d_u16,
                                                    ));
                                                    push_op!(
                                                        BcOp::Call {
                                                            dst: acc_u16,
                                                            site: site_u16,
                                                            block: b_u16,
                                                            ii: ii as u16,
                                                        },
                                                        (b_u16, ii as u16)
                                                    );
                                                    ii += 2;
                                                    continue;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                let (op, absorbed) = lower_body_insn(
                    insn,
                    types,
                    strs,
                    &block_consts,
                    b_u16,
                    ii as u16,
                    (b_start + ii) as u32,
                );
                if let Some(abs_reg) = absorbed {
                    mark_absorbed!(abs_reg);
                }
                if may_suspend_or_call(insn) {
                    elidable_slot.fill(None);
                }
                if let Some(w) = insn.written_reg() {
                    block_consts[w as usize] = None;
                    elidable_slot[w as usize] = None;
                }
                push_op!(op, (b_u16, ii as u16));
                ii += 1;
            }

            // Emit fused tail or terminator (temporarily encoding block indices in `*_pc`).
            if has_cmp_tail {
                let Some(SuperInsn::CmpBr {
                    op,
                    a,
                    b,
                    dst,
                    t_blk,
                    f_blk,
                    typed,
                    unsigned,
                }) = *tail
                else {
                    unreachable!()
                };
                let last_ii = (b_len - 1) as u16;
                let dst_dead = !analysis.pinned[dst as usize] && analysis.uses[dst as usize] == 1;
                let base_flags = (if unsigned { CMP_UNSIGNED } else { 0 })
                    | (if t_blk <= b_idx { CMP_YES_BACKEDGE } else { 0 })
                    | (if f_blk <= b_idx { CMP_NO_BACKEDGE } else { 0 });

                let mut fused_tail = false;
                if let Some((idx_reg, step_reg, is_sub)) = add_cmp_candidate {
                    let step_imm = block_consts[step_reg as usize].and_then(|v| {
                        let signed = if is_sub { v.checked_neg()? } else { v };
                        i16::try_from(signed).ok()
                    });
                    if let Some(step) = step_imm {
                        mark_absorbed!(step_reg);
                        let (eff_op, bound) = if idx_reg == a {
                            (op, b)
                        } else {
                            (flip_cmp_op(op), a)
                        };
                        block_consts[idx_reg as usize] = None;
                        elidable_slot[idx_reg as usize] = None;
                        push_op!(
                            BcOp::AddImmCmpJumpI64 {
                                op_flags: encode_cmp_op(eff_op) | base_flags,
                                idx: idx_reg as u16,
                                step,
                                bound: bound as u16,
                                yes_pc: t_blk as u16,
                                no_pc: f_blk as u16,
                            },
                            (b_u16, (b_len - 2) as u16)
                        );
                        u16_pc_targets.push((t_blk, f_blk));
                        fused_tail = true;
                    } else {
                        let ii = b_len - 2;
                        let insn = &body[ii];
                        let (body_op, absorbed) = lower_body_insn(
                            insn,
                            types,
                            strs,
                            &block_consts,
                            b_u16,
                            ii as u16,
                            (b_start + ii) as u32,
                        );
                        if let Some(abs_reg) = absorbed {
                            mark_absorbed!(abs_reg);
                        }
                        if let Some(w) = insn.written_reg() {
                            block_consts[w as usize] = None;
                            elidable_slot[w as usize] = None;
                        }
                        push_op!(body_op, (b_u16, ii as u16));
                    }
                } else if typed
                    && dst_dead
                    && ir.exceptions_len == 0
                    && (base_flags & (CMP_YES_BACKEDGE | CMP_NO_BACKEDGE)) == 0
                    && ((t_blk == b_idx + 1 && f_blk == b_idx + 2)
                        || (f_blk == b_idx + 1 && t_blk == b_idx + 2))
                    && pred_count[t_blk] == 1
                    && pred_count[f_blk] == 1
                {
                    let diamond_join = match (blocks[t_blk].terminator, blocks[f_blk].terminator) {
                        (IrTerm::Br { target: jt }, IrTerm::Br { target: jf })
                            if jt == jf
                                && (jt as usize) < blocks.len()
                                && (jt as usize) != t_blk
                                && (jt as usize) != f_blk =>
                        {
                            Some(jt as usize)
                        }
                        _ => None,
                    };
                    let mut emitted_diamond = false;
                    if let Some(join) = diamond_join {
                        let t_start = blocks[t_blk].insns_start as usize;
                        let t_end = t_start + blocks[t_blk].insns_len as usize;
                        let f_start = blocks[f_blk].insns_start as usize;
                        let f_end = f_start + blocks[f_blk].insns_len as usize;
                        if let (Some(t_arm), Some(f_arm)) = (
                            match_diamond_arm(
                                &insns[t_start..t_end],
                                types,
                                &analysis,
                                &block_consts,
                            ),
                            match_diamond_arm(
                                &insns[f_start..f_end],
                                types,
                                &analysis,
                                &block_consts,
                            ),
                        ) {
                            let t_dst = t_arm.dst();
                            let f_dst = f_arm.dst();
                            let mut used_cmp_dst = false;
                            let mut alloc_scratch = |explicit: Option<u32>| -> Option<u32> {
                                if let Some(s) = explicit {
                                    Some(s)
                                } else if !used_cmp_dst {
                                    used_cmp_dst = true;
                                    Some(dst)
                                } else {
                                    None
                                }
                            };
                            let add_src_ok = |src: u32| {
                                is_definitely_i64_at(
                                    src,
                                    b_idx,
                                    &body[..b_len - 1],
                                    ir,
                                    blocks,
                                    insns,
                                    types,
                                    &idom,
                                )
                            };
                            let t_val = match t_arm {
                                DiamondArm::CopyReg { src, .. } => Some((src, None)),
                                DiamondArm::AddImm {
                                    src,
                                    imm,
                                    scratch,
                                    add_ii,
                                    ..
                                } if add_src_ok(src) => alloc_scratch(scratch)
                                    .map(|s| (s, Some((true, src, i64::from(imm), add_ii)))),
                                DiamondArm::AddImm { .. } => None,
                                DiamondArm::SetImm { imm, scratch, .. } => {
                                    alloc_scratch(scratch).map(|s| (s, Some((false, 0, imm, 0))))
                                }
                            };
                            let f_val = match f_arm {
                                DiamondArm::CopyReg { src, .. } => Some((src, None)),
                                DiamondArm::AddImm {
                                    src,
                                    imm,
                                    scratch,
                                    add_ii,
                                    ..
                                } if add_src_ok(src) => alloc_scratch(scratch)
                                    .map(|s| (s, Some((true, src, i64::from(imm), add_ii)))),
                                DiamondArm::AddImm { .. } => None,
                                DiamondArm::SetImm { imm, scratch, .. } => {
                                    alloc_scratch(scratch).map(|s| (s, Some((false, 0, imm, 0))))
                                }
                            };
                            if let (Some((t_vreg, t_pre)), Some((f_vreg, f_pre))) = (t_val, f_val) {
                                let t_scratch = t_pre.map(|_| t_vreg);
                                let f_scratch = f_pre.map(|_| f_vreg);
                                let scratch_ok = |s: u32| {
                                    s != a
                                        && s != b
                                        && s != t_dst
                                        && s != f_dst
                                        && Some(s) != t_arm.src_reg()
                                        && Some(s) != f_arm.src_reg()
                                };
                                let disjoint = t_dst != a
                                    && t_dst != b
                                    && f_dst != a
                                    && f_dst != b
                                    && t_dst != f_vreg
                                    && t_scratch.is_none_or(scratch_ok)
                                    && f_scratch.is_none_or(scratch_ok)
                                    && match (t_scratch, f_scratch) {
                                        (Some(st), Some(sf)) => st != sf,
                                        _ => true,
                                    };
                                if disjoint {
                                    if let Some((t_reg, arr, idx)) = array_cmp_candidate {
                                        block_consts[t_reg as usize] = None;
                                        elidable_slot[t_reg as usize] = None;
                                        push_op!(
                                            BcOp::ArrayGetI32 {
                                                dst: t_reg as u16,
                                                arr: arr as u16,
                                                idx: idx as u16,
                                            },
                                            (b_u16, (b_len - 2) as u16)
                                        );
                                    }
                                    for (arm_blk, vreg, pre) in
                                        [(t_blk, t_vreg, t_pre), (f_blk, f_vreg, f_pre)]
                                    {
                                        if let Some((is_add, src, imm, add_ii)) = pre {
                                            if is_add {
                                                push_op!(
                                                    BcOp::AddImm {
                                                        add_flags: 0,
                                                        dst: vreg as u16,
                                                        src: src as u16,
                                                        imm: imm as i32,
                                                    },
                                                    (arm_blk as u16, add_ii)
                                                );
                                            } else {
                                                push_op!(
                                                    BcOp::ConstI64 {
                                                        dst: vreg as u16,
                                                        val: imm,
                                                    },
                                                    (arm_blk as u16, 0)
                                                );
                                            }
                                        }
                                    }
                                    let cmp_unsigned = base_flags & CMP_UNSIGNED;
                                    push_op!(
                                        BcOp::SelectOpI64 {
                                            op_flags: encode_cmp_op(op)
                                                | cmp_unsigned
                                                | SELECT_MODE_REG,
                                            dst: t_dst as u16,
                                            a: a as u16,
                                            b: b as u16,
                                            cmp_imm: 0,
                                            val_imm: t_vreg as i32,
                                        },
                                        (b_u16, last_ii)
                                    );
                                    push_op!(
                                        BcOp::SelectOpI64 {
                                            op_flags: encode_cmp_op(invert_cmp_op(op))
                                                | cmp_unsigned
                                                | SELECT_MODE_REG,
                                            dst: f_dst as u16,
                                            a: a as u16,
                                            b: b as u16,
                                            cmp_imm: 0,
                                            val_imm: f_vreg as i32,
                                        },
                                        (b_u16, last_ii)
                                    );
                                    skipped_blocks[t_blk] = true;
                                    skipped_blocks[f_blk] = true;
                                    if join <= b_idx {
                                        push_op!(
                                            BcOp::Backedge {
                                                target_pc: join as u32,
                                            },
                                            (t_blk as u16, 0)
                                        );
                                    } else if join != b_idx + 3 {
                                        push_op!(
                                            BcOp::Jump {
                                                target_pc: join as u32,
                                            },
                                            (t_blk as u16, 0)
                                        );
                                    }
                                    emitted_diamond = true;
                                    fused_tail = true;
                                }
                            }
                        }
                    }
                    if !emitted_diamond {
                        if let Some((t_reg, arr, idx)) = array_cmp_candidate {
                            let (eff_op, other) = if t_reg == a {
                                (op, b)
                            } else {
                                (flip_cmp_op(op), a)
                            };
                            let other_imm = block_consts[other as usize]
                                .and_then(|v| i16::try_from(v).ok());
                            block_consts[t_reg as usize] = None;
                            elidable_slot[t_reg as usize] = None;
                            if let Some(imm) = other_imm {
                                mark_absorbed!(other);
                                push_op!(
                                    BcOp::ArrayGetI32CmpImmJump {
                                        op_flags: encode_cmp_op(eff_op) | base_flags,
                                        arr: arr as u16,
                                        idx: idx as u16,
                                        imm,
                                        yes_pc: t_blk as u16,
                                        no_pc: f_blk as u16,
                                    },
                                    (b_u16, (b_len - 2) as u16)
                                );
                            } else {
                                push_op!(
                                    BcOp::ArrayGetI32CmpJump {
                                        op_flags: encode_cmp_op(eff_op) | base_flags,
                                        arr: arr as u16,
                                        idx: idx as u16,
                                        other: other as u16,
                                        yes_pc: t_blk as u16,
                                        no_pc: f_blk as u16,
                                    },
                                    (b_u16, (b_len - 2) as u16)
                                );
                            }
                            u16_pc_targets.push((t_blk, f_blk));
                            fused_tail = true;
                        }
                    }
                } else if let Some((t_reg, arr, idx)) = array_cmp_candidate {
                    let (eff_op, other) = if t_reg == a {
                        (op, b)
                    } else {
                        (flip_cmp_op(op), a)
                    };
                    let other_imm = block_consts[other as usize]
                        .and_then(|v| i16::try_from(v).ok());
                    block_consts[t_reg as usize] = None;
                    elidable_slot[t_reg as usize] = None;
                    if let Some(imm) = other_imm {
                        mark_absorbed!(other);
                        push_op!(
                            BcOp::ArrayGetI32CmpImmJump {
                                op_flags: encode_cmp_op(eff_op) | base_flags,
                                arr: arr as u16,
                                idx: idx as u16,
                                imm,
                                yes_pc: t_blk as u16,
                                no_pc: f_blk as u16,
                            },
                            (b_u16, (b_len - 2) as u16)
                        );
                    } else {
                        push_op!(
                            BcOp::ArrayGetI32CmpJump {
                                op_flags: encode_cmp_op(eff_op) | base_flags,
                                arr: arr as u16,
                                idx: idx as u16,
                                other: other as u16,
                                yes_pc: t_blk as u16,
                                no_pc: f_blk as u16,
                            },
                            (b_u16, (b_len - 2) as u16)
                        );
                    }
                    u16_pc_targets.push((t_blk, f_blk));
                    fused_tail = true;
                }

                if fused_tail {
                    // Already emitted fused tail op.
                } else if !typed {
                    debug_assert!(dst_dead);
                    push_op!(
                        BcOp::CmpJumpAny {
                            op_flags: encode_cmp_op(op) | base_flags,
                            a: a as u16,
                            b: b as u16,
                            yes_pc: t_blk as u32,
                            no_pc: f_blk as u32,
                        },
                        (b_u16, last_ii)
                    );
                } else if dst_dead {
                    let mut emitted_triangle = false;
                    if ir.exceptions_len == 0
                        && (base_flags & (CMP_YES_BACKEDGE | CMP_NO_BACKEDGE)) == 0
                        && t_blk > b_idx
                        && f_blk > b_idx
                    {
                        let tri = if t_blk == b_idx + 1
                            && f_blk == b_idx + 2
                            && pred_count[t_blk] == 1
                        {
                            Some((t_blk, f_blk, op))
                        } else if f_blk == b_idx + 1 && t_blk == b_idx + 2 && pred_count[f_blk] == 1
                        {
                            Some((f_blk, t_blk, invert_cmp_op(op)))
                        } else {
                            None
                        };
                        if let Some((arm, join, eff_op)) = tri {
                            if matches!(blocks[arm].terminator, IrTerm::Br { target } if target as usize == join)
                            {
                                let a_start = blocks[arm].insns_start as usize;
                                let a_end = a_start + blocks[arm].insns_len as usize;
                                let arm_body = &insns[a_start..a_end];
                                let signed_cmp_pair = a != b
                                    && is_int_reg(types, a)
                                    && is_int_reg(types, b)
                                    && !reg_is_u64(types, a)
                                    && !reg_is_u64(types, b);
                                let b_imm32 = signed_cmp_pair
                                    .then(|| block_consts[b as usize])
                                    .flatten()
                                    .and_then(|v| i32::try_from(v).ok());
                                let a_imm32 = signed_cmp_pair
                                    .then(|| block_consts[a as usize])
                                    .flatten()
                                    .and_then(|v| i32::try_from(v).ok());
                                let cmp_unsigned = base_flags & CMP_UNSIGNED;
                                if let Some(action) =
                                    match_triangle_arm(arm_body, types, &analysis, &block_consts)
                                {
                                    match action {
                                        TriangleAction::SetImm {
                                            dst: td,
                                            imm: v_imm,
                                        } => {
                                            if let Some(c_imm) = b_imm32 {
                                                mark_absorbed!(b);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(eff_op)
                                                            | SELECT_MODE_IMM,
                                                        dst: td as u16,
                                                        a: a as u16,
                                                        b: td as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: v_imm,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            } else if let Some(c_imm) = a_imm32 {
                                                mark_absorbed!(a);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(flip_cmp_op(
                                                            eff_op
                                                        )) | CMP_IMM_SWAPPED
                                                            | SELECT_MODE_IMM,
                                                        dst: td as u16,
                                                        a: b as u16,
                                                        b: td as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: v_imm,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            }
                                        }
                                        TriangleAction::SetReg { dst: td, src: val } => {
                                            push_op!(
                                                BcOp::SelectOpI64 {
                                                    op_flags: encode_cmp_op(eff_op)
                                                        | cmp_unsigned
                                                        | SELECT_MODE_REG,
                                                    dst: td as u16,
                                                    a: a as u16,
                                                    b: b as u16,
                                                    cmp_imm: 0,
                                                    val_imm: val as i32,
                                                },
                                                (b_u16, last_ii)
                                            );
                                            skipped_blocks[arm] = true;
                                            emitted_triangle = true;
                                        }
                                        TriangleAction::AddReg { dst: td, rhs } => {
                                            if let Some(c_imm) = b_imm32 {
                                                mark_absorbed!(b);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(eff_op)
                                                            | SELECT_MODE_ADD,
                                                        dst: td as u16,
                                                        a: a as u16,
                                                        b: rhs as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: 0,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            } else if let Some(c_imm) = a_imm32 {
                                                mark_absorbed!(a);
                                                push_op!(
                                                    BcOp::SelectOpI64 {
                                                        op_flags: encode_cmp_op(flip_cmp_op(
                                                            eff_op
                                                        )) | CMP_IMM_SWAPPED
                                                            | SELECT_MODE_ADD,
                                                        dst: td as u16,
                                                        a: b as u16,
                                                        b: rhs as u16,
                                                        cmp_imm: c_imm,
                                                        val_imm: 0,
                                                    },
                                                    (b_u16, last_ii)
                                                );
                                                skipped_blocks[arm] = true;
                                                emitted_triangle = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if !emitted_triangle {
                        let b_imm = (a != b && is_int_reg(types, a) && is_int_reg(types, b))
                            .then(|| block_consts[b as usize])
                            .flatten()
                            .and_then(|v| i16::try_from(v).ok());
                        let a_imm = (a != b && is_int_reg(types, a) && is_int_reg(types, b))
                            .then(|| block_consts[a as usize])
                            .flatten()
                            .and_then(|v| i16::try_from(v).ok());

                        if let Some(imm) = b_imm {
                            mark_absorbed!(b);
                            push_op!(
                                BcOp::CmpImmJumpI64 {
                                    op_flags: encode_cmp_op(op) | base_flags,
                                    src: a as u16,
                                    imm,
                                    yes_pc: t_blk as u32,
                                    no_pc: f_blk as u32,
                                },
                                (b_u16, last_ii)
                            );
                        } else if let Some(imm) = a_imm {
                            mark_absorbed!(a);
                            push_op!(
                                BcOp::CmpImmJumpI64 {
                                    op_flags: encode_cmp_op(flip_cmp_op(op))
                                        | base_flags
                                        | CMP_IMM_SWAPPED,
                                    src: b as u16,
                                    imm,
                                    yes_pc: t_blk as u32,
                                    no_pc: f_blk as u32,
                                },
                                (b_u16, last_ii)
                            );
                        } else {
                            push_op!(
                                BcOp::CmpJumpI64 {
                                    op_flags: encode_cmp_op(op) | base_flags,
                                    a: a as u16,
                                    b: b as u16,
                                    yes_pc: t_blk as u32,
                                    no_pc: f_blk as u32,
                                },
                                (b_u16, last_ii)
                            );
                        }
                    }
                } else {
                    block_consts[dst as usize] = None;
                    elidable_slot[dst as usize] = None;
                    push_op!(
                        BcOp::CmpSetJumpI64 {
                            op_flags: encode_cmp_op(op) | base_flags,
                            dst: dst as u16,
                            a: a as u16,
                            b: b as u16,
                            yes_pc: t_blk as u16,
                            no_pc: f_blk as u16,
                        },
                        (b_u16, last_ii)
                    );
                    u16_pc_targets.push((t_blk, f_blk));
                }
            } else if has_arith_backedge_tail {
                let IrTerm::Br { target } = blk.terminator else {
                    unreachable!()
                };
                let last_ii = (b_len - 1) as u16;
                match body[b_len - 1] {
                    IrInsn::Add { dst, a, b } => {
                        let b_imm = (a != b)
                            .then(|| block_consts[b as usize])
                            .flatten()
                            .and_then(|v| i32::try_from(v).ok());
                        let a_imm = (a != b)
                            .then(|| block_consts[a as usize])
                            .flatten()
                            .and_then(|v| i32::try_from(v).ok());
                        let op = if let Some(imm) = b_imm {
                            mark_absorbed!(b);
                            BcOp::AddImmBackedge {
                                add_flags: encode_add_flags(types, a, b, false),
                                dst: dst as u16,
                                src: a as u16,
                                imm,
                                target_pc: target,
                            }
                        } else if let Some(imm) = a_imm {
                            mark_absorbed!(a);
                            BcOp::AddImmBackedge {
                                add_flags: encode_add_flags(types, a, b, true),
                                dst: dst as u16,
                                src: b as u16,
                                imm,
                                target_pc: target,
                            }
                        } else {
                            BcOp::AddBackedge {
                                dst: dst as u16,
                                a: a as u16,
                                b: b as u16,
                                target_pc: target,
                            }
                        };
                        block_consts[dst as usize] = None;
                        elidable_slot[dst as usize] = None;
                        push_op!(op, (b_u16, last_ii));
                    }
                    IrInsn::Sub { dst, a, b } => {
                        let b_imm = (a != b)
                            .then(|| block_consts[b as usize])
                            .flatten()
                            .and_then(|v| i32::try_from(v).ok());
                        block_consts[dst as usize] = None;
                        elidable_slot[dst as usize] = None;
                        if let Some(imm) = b_imm {
                            mark_absorbed!(b);
                            push_op!(
                                BcOp::SubImmBackedge {
                                    any_u64: u8::from(pair_u64(types, a, b)),
                                    dst: dst as u16,
                                    src: a as u16,
                                    imm,
                                    target_pc: target,
                                },
                                (b_u16, last_ii)
                            );
                        } else {
                            push_op!(
                                BcOp::SubI64 {
                                    dst: dst as u16,
                                    a: a as u16,
                                    b: b as u16,
                                },
                                (b_u16, last_ii)
                            );
                            push_op!(BcOp::Backedge { target_pc: target }, (b_u16, b_len as u16));
                        }
                    }
                    _ => unreachable!(),
                }
            } else {
                match blk.terminator {
                    IrTerm::RetVoid => {
                        push_op!(BcOp::RetVoid, (b_u16, b_len as u16));
                    }
                    IrTerm::RetVal { reg } => {
                        push_op!(BcOp::RetVal { reg: reg as u16 }, (b_u16, b_len as u16));
                    }
                    IrTerm::Br { target } => {
                        let tgt = target as usize;
                        if tgt <= b_idx {
                            push_op!(BcOp::Backedge { target_pc: target }, (b_u16, b_len as u16));
                        } else if tgt == b_idx + 1 && code.len() > block_code_start {
                            // Non-empty block jumping forward to the immediately following block:
                            // sequential `pc.add(1)` falls straight through with zero jump op!
                        } else {
                            push_op!(BcOp::Jump { target_pc: target }, (b_u16, b_len as u16));
                        }
                    }
                    IrTerm::BrCond {
                        cond,
                        true_target,
                        false_target,
                    } => {
                        let flags = (if (true_target as usize) <= b_idx {
                            BRANCH_YES_BACKEDGE
                        } else {
                            0
                        }) | (if (false_target as usize) <= b_idx {
                            BRANCH_NO_BACKEDGE
                        } else {
                            0
                        });
                        push_op!(
                            BcOp::Branch {
                                flags,
                                cond: cond as u16,
                                yes_pc: true_target,
                                no_pc: false_target,
                            },
                            (b_u16, b_len as u16)
                        );
                    }
                    IrTerm::Throw { reg, linear_offset } => {
                        push_op!(
                            BcOp::Throw {
                                reg: reg as u16,
                                block: b_u16,
                                linear_offset,
                            },
                            (b_u16, b_len as u16)
                        );
                    }
                }
            }

            debug_assert!(code.len() > block_code_start);
        }

        // Compact out `ConstI64` slots that were absorbed into immediate operands.
        if any_dead {
            let mut remap = Vec::with_capacity(code.len() + 1);
            let mut live_count: u32 = 0;
            for &is_dead in &dead_code {
                remap.push(live_count);
                if !is_dead {
                    live_count = live_count.checked_add(1)?;
                }
            }
            remap.push(live_count);
            for s in &mut starts {
                *s = remap[*s as usize];
            }
            let mut write = 0usize;
            for read in 0..code.len() {
                if !dead_code[read] {
                    if write != read {
                        code[write] = code[read];
                        locs[write] = locs[read];
                    }
                    write += 1;
                }
            }
            code.truncate(write);
            locs.truncate(write);
            debug_assert!(starts.windows(2).all(|w| w[0] <= w[1]));
        }

        // If any u16-PC fused op target exceeds `u16::MAX`, fall back to generic loop.
        for &(t_blk, f_blk) in &u16_pc_targets {
            if u16::try_from(starts[t_blk]).is_err() || u16::try_from(starts[f_blk]).is_err() {
                return None;
            }
        }

        // Pass 2: patch block indices in branch ops to resolved target PCs.
        for op in &mut code {
            match op {
                BcOp::Jump { target_pc }
                | BcOp::Backedge { target_pc }
                | BcOp::AddImmBackedge { target_pc, .. }
                | BcOp::SubImmBackedge { target_pc, .. }
                | BcOp::AddBackedge { target_pc, .. } => {
                    *target_pc = starts[*target_pc as usize];
                }
                BcOp::Branch { yes_pc, no_pc, .. }
                | BcOp::CmpJumpI64 { yes_pc, no_pc, .. }
                | BcOp::CmpImmJumpI64 { yes_pc, no_pc, .. }
                | BcOp::CmpJumpAny { yes_pc, no_pc, .. } => {
                    *yes_pc = starts[*yes_pc as usize];
                    *no_pc = starts[*no_pc as usize];
                }
                BcOp::CmpSetJumpI64 { yes_pc, no_pc, .. }
                | BcOp::AddImmCmpJumpI64 { yes_pc, no_pc, .. }
                | BcOp::ArrayGetI32CmpJump { yes_pc, no_pc, .. }
                | BcOp::ArrayGetI32CmpImmJump { yes_pc, no_pc, .. } => {
                    *yes_pc = starts[*yes_pc as usize] as u16;
                    *no_pc = starts[*no_pc as usize] as u16;
                }
                _ => {}
            }
        }

        let call_sites = unsafe { ir.call_sites() };
        let call_plans: Box<[AtomicPtr<PreparedPlan>]> = (0..call_sites.len())
            .map(|_| AtomicPtr::new(core::ptr::null_mut()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let vcall_leaf_pics: Box<[VCallLeafPic]> = vcall_sites
            .iter()
            .map(|vs| {
                let arg = if vs.has_forwarded_mta != 0
                    || vs.mta.len != 0
                    || vs.str_intrinsic != IrStrIntrinsic::None
                    || vs.ic_ptr.is_null()
                {
                    VCALL_ARG_INELIGIBLE
                } else {
                    match vs.args.len {
                        0 => VCALL_ARG_NONE,
                        1 if !vs.args.ptr.is_null() => {
                            let r = unsafe { *vs.args.ptr };
                            if r < ir.max_reg && r < u32::from(VCALL_ARG_INELIGIBLE) {
                                r as u16
                            } else {
                                VCALL_ARG_INELIGIBLE
                            }
                        }
                        _ => VCALL_ARG_INELIGIBLE,
                    }
                };
                VCallLeafPic::new(arg)
            })
            .collect();
        let call_fasts: Box<[CallFastSlot]> = call_sites
            .iter()
            .map(|cs| {
                let (recv, arg1) = if cs.has_forwarded_mta == 0
                    && cs.mta.len == 0
                    && cs.str_intrinsic == IrStrIntrinsic::None
                    && cs.direct_reader.entry.is_null()
                    && cs.args.len == 2
                    && !cs.args.ptr.is_null()
                {
                    let args = unsafe { cs.args.as_slice() };
                    let r0 = args[0];
                    let r1 = args[1];
                    if r0 < ir.max_reg
                        && r1 < ir.max_reg
                        && r0 < u32::from(CALL_FAST_INELIGIBLE)
                        && r1 < u32::from(CALL_FAST_INELIGIBLE)
                    {
                        (r0 as u16, r1 as u16)
                    } else {
                        (CALL_FAST_INELIGIBLE, CALL_FAST_INELIGIBLE)
                    }
                } else {
                    (CALL_FAST_INELIGIBLE, CALL_FAST_INELIGIBLE)
                };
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
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let mut call_fasts = call_fasts;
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

        Some(Box::new(Self {
            starts: starts.into_boxed_slice(),
            code: code.into_boxed_slice(),
            locs: locs.into_boxed_slice(),
            call_plans,
            vcall_leaf_pics,
            call_fasts,
            min_regs: ir.max_reg as u16,
        }))
    }
}

/// Lower one body instruction, returning `(BcOp, absorbed_const_reg)`.
/// `absorbed_const_reg` is `Some(r)` iff `r` was embedded directly as an immediate
/// and is never read from `regs[r]` on either fast or cold paths.
fn lower_body_insn(
    insn: &IrInsn,
    types: &[IrType],
    strs: &[z42_abi::types::AbiStr],
    known_consts: &[Option<i64>],
    block: u16,
    ii: u16,
    abs_insn: u32,
) -> (BcOp, Option<u32>) {
    use IrInsn::*;
    let is_f64_pair = |a: u32, b: u32| {
        matches!(types.get(a as usize), Some(IrType::F64 | IrType::F32))
            && matches!(types.get(b as usize), Some(IrType::F64 | IrType::F32))
    };
    let is_int_pair = |a: u32, b: u32| is_int_reg(types, a) && is_int_reg(types, b);

    let op = match *insn {
        ConstI32 { dst, val } => BcOp::ConstI64 {
            dst: dst as u16,
            val: i64::from(val),
        },
        ConstI64 { dst, val } => BcOp::ConstI64 {
            dst: dst as u16,
            val,
        },
        ConstF64 { dst, val } => BcOp::ConstF64 {
            dst: dst as u16,
            bits: val.to_bits(),
        },
        ConstBool { dst, val } => BcOp::ConstTag {
            tag: value_tag::BOOL,
            dst: dst as u16,
            payload: u64::from(val != 0),
        },
        ConstChar { dst, val } => {
            let ch = char::from_u32(val).unwrap_or('\0');
            BcOp::ConstTag {
                tag: value_tag::CHAR,
                dst: dst as u16,
                payload: ch as u32 as u64,
            }
        }
        ConstNull { dst } => BcOp::ConstTag {
            tag: value_tag::NULL,
            dst: dst as u16,
            payload: 0,
        },
        Copy { dst, src } => BcOp::Copy {
            dst: dst as u16,
            src: src as u16,
        },

        Add { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Add,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            if matches!(types.get(dst as usize), Some(IrType::Str))
                || matches!(types.get(a as usize), Some(IrType::Str))
                || matches!(types.get(b as usize), Some(IrType::Str))
            {
                return (
                    BcOp::ExecIr {
                        block,
                        ii,
                        abs_insn,
                    },
                    None,
                );
            }
            if a != b && is_int_pair(a, b) {
                if let Some(imm) = known_consts[b as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::AddImm {
                            add_flags: encode_add_flags(types, a, b, false),
                            dst: dst as u16,
                            src: a as u16,
                            imm,
                        },
                        Some(b),
                    );
                }
                if let Some(imm) = known_consts[a as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::AddImm {
                            add_flags: encode_add_flags(types, a, b, true),
                            dst: dst as u16,
                            src: b as u16,
                            imm,
                        },
                        Some(a),
                    );
                }
            }
            BcOp::AddI64 {
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Sub { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Sub,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            if a != b && is_int_pair(a, b) {
                if let Some(imm) = known_consts[b as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::SubImm {
                            any_u64: u8::from(pair_u64(types, a, b)),
                            dst: dst as u16,
                            src: a as u16,
                            imm,
                        },
                        Some(b),
                    );
                }
            }
            BcOp::SubI64 {
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Mul { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Mul,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            BcOp::MulI64 {
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Div { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Div,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            let unsigned = pair_u64(types, a, b);
            if !unsigned && a != b && is_int_pair(a, b) {
                if let Some(shift) = known_consts[b as usize].and_then(pow2_shift) {
                    return (
                        BcOp::DivPow2I64 {
                            shift,
                            dst: dst as u16,
                            src: a as u16,
                        },
                        Some(b),
                    );
                }
            }
            BcOp::BinI64 {
                kind: if unsigned { BinKind::DivU } else { BinKind::Div },
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        Rem { dst, a, b } => {
            if is_f64_pair(a, b) {
                return (
                    BcOp::BinF64 {
                        kind: FloatBinKind::Rem,
                        dst: dst as u16,
                        a: a as u16,
                        b: b as u16,
                    },
                    None,
                );
            }
            BcOp::BinI64 {
                kind: if pair_u64(types, a, b) {
                    BinKind::RemU
                } else {
                    BinKind::Rem
                },
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        BitAnd { dst, a, b } => {
            if a != b && is_int_pair(a, b) {
                if let Some(imm) = known_consts[b as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::BitAndImm {
                            dst: dst as u16,
                            src: a as u16,
                            imm,
                        },
                        Some(b),
                    );
                }
                if let Some(imm) = known_consts[a as usize].and_then(|v| i32::try_from(v).ok()) {
                    return (
                        BcOp::BitAndImm {
                            dst: dst as u16,
                            src: b as u16,
                            imm,
                        },
                        Some(a),
                    );
                }
            }
            BcOp::BinI64 {
                kind: BinKind::BitAnd,
                dst: dst as u16,
                a: a as u16,
                b: b as u16,
            }
        }
        BitOr { dst, a, b } => BcOp::BinI64 {
            kind: BinKind::BitOr,
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        BitXor { dst, a, b } => BcOp::BinI64 {
            kind: BinKind::BitXor,
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        Shl { dst, a, b } => BcOp::BinI64 {
            kind: BinKind::Shl,
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        Shr { dst, a, b } => BcOp::BinI64 {
            kind: if reg_is_u64(types, a) {
                BinKind::ShrU
            } else {
                BinKind::Shr
            },
            dst: dst as u16,
            a: a as u16,
            b: b as u16,
        },
        Neg { dst, src } => BcOp::Unary {
            kind: UnaryKind::Neg,
            dst: dst as u16,
            src: src as u16,
        },
        Not { dst, src } => BcOp::Unary {
            kind: UnaryKind::Not,
            dst: dst as u16,
            src: src as u16,
        },
        BitNot { dst, src } => BcOp::Unary {
            kind: UnaryKind::BitNot,
            dst: dst as u16,
            src: src as u16,
        },

        Eq { dst, a, b }
        | Ne { dst, a, b }
        | Lt { dst, a, b }
        | Le { dst, a, b }
        | Gt { dst, a, b }
        | Ge { dst, a, b } => {
            let op = match *insn {
                Eq { .. } => CmpOp::Eq,
                Ne { .. } => CmpOp::Ne,
                Lt { .. } => CmpOp::Lt,
                Le { .. } => CmpOp::Le,
                Gt { .. } => CmpOp::Gt,
                Ge { .. } => CmpOp::Ge,
                _ => unreachable!(),
            };
            let unsigned = pair_u64(types, a, b);
            if is_int_pair(a, b) {
                BcOp::BinI64 {
                    kind: BinKind::from_cmp(op, unsigned),
                    dst: dst as u16,
                    a: a as u16,
                    b: b as u16,
                }
            } else {
                BcOp::CmpAny {
                    op_flags: encode_cmp_op(op) | if unsigned { CMP_UNSIGNED } else { 0 },
                    dst: dst as u16,
                    a: a as u16,
                    b: b as u16,
                }
            }
        }
        Convert { dst, src, to_tag }
            if matches!(
                to_tag,
                type_tag::I8
                    | type_tag::I16
                    | type_tag::I32
                    | type_tag::I64
                    | type_tag::U8
                    | type_tag::U16
                    | type_tag::U32
                    | type_tag::U64
                    | type_tag::F32
                    | type_tag::F64
            ) =>
        {
            BcOp::ConvertPrim {
                to_tag,
                dst: dst as u16,
                src: src as u16,
            }
        }

        ArrayGet {
            dst,
            arr,
            idx,
            erased,
        } => {
            if erased == 0 {
                match types.get(dst as usize).copied().unwrap_or(IrType::Unknown) {
                    IrType::I32 => BcOp::ArrayGetI32 {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    IrType::I64 | IrType::U64 => BcOp::ArrayGetI64 {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    IrType::F64 => BcOp::ArrayGetF64 {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    IrType::Ref | IrType::Str => BcOp::ArrayGetRef {
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                    _ => BcOp::ArrayGetGeneric {
                        erased: 0,
                        dst: dst as u16,
                        arr: arr as u16,
                        idx: idx as u16,
                    },
                }
            } else {
                BcOp::ArrayGetGeneric {
                    erased,
                    dst: dst as u16,
                    arr: arr as u16,
                    idx: idx as u16,
                }
            }
        }
        ArraySet { arr, idx, val } => {
            if matches!(types.get(val as usize), Some(IrType::I32)) {
                BcOp::ArraySetI32 {
                    arr: arr as u16,
                    idx: idx as u16,
                    val: val as u16,
                }
            } else {
                BcOp::ArraySetGeneric {
                    arr: arr as u16,
                    idx: idx as u16,
                    val: val as u16,
                }
            }
        }
        ArrayLen { dst, arr } => BcOp::ArrayLen {
            dst: dst as u16,
            arr: arr as u16,
        },
        FieldGet {
            dst,
            obj,
            ic_ptr,
            name_idx,
        } => {
            let fname = unsafe { strs[name_idx as usize].as_str() };
            let is_len = u8::from(matches!(fname, "Length" | "Count"));
            BcOp::FieldGet {
                is_len_name: is_len,
                dst: dst as u16,
                obj: obj as u16,
                ic_ptr,
            }
        }
        FieldSet {
            obj, val, ic_ptr, ..
        } => BcOp::FieldSet {
            obj: obj as u16,
            val: val as u16,
            ic_ptr,
        },
        StaticGet { dst, .. } => BcOp::StaticGet {
            dst: dst as u16,
            abs_insn,
        },
        StaticSet { val, .. } => BcOp::StaticSet {
            val: val as u16,
            abs_insn,
        },
        ConstStr { dst, idx } => BcOp::ConstStr {
            dst: dst as u16,
            idx,
        },
        Call { dst, site } => {
            if let Ok(site_u16) = u16::try_from(site) {
                BcOp::Call {
                    dst: dst as u16,
                    site: site_u16,
                    block,
                    ii,
                }
            } else {
                BcOp::ExecIr {
                    block,
                    ii,
                    abs_insn,
                }
            }
        }
        VCall { dst, obj, site } => {
            if let Ok(site_u16) = u16::try_from(site) {
                BcOp::VCall {
                    dst: dst as u16,
                    obj: obj as u16,
                    site: site_u16,
                    block,
                    ii,
                }
            } else {
                BcOp::ExecIr {
                    block,
                    ii,
                    abs_insn,
                }
            }
        }
        _ => BcOp::ExecIr {
            block,
            ii,
            abs_insn,
        },
    };
    (op, None)
}
