use super::*;

pub(super) struct IrAnalysis {
    // Fusion only needs zero, one or many. Both counters saturate to preserve that distinction.
    pub(super) defs: Vec<u8>,
    pub(super) uses: Vec<u8>,
    pub(super) pinned: Vec<bool>,
}

impl IrAnalysis {
    pub(super) fn build(ir: &IrFunction, blocks: &[IrBlock], insns: &[IrInsn]) -> Option<Self> {
        if blocks.is_empty()
            || blocks.len() > usize::from(u16::MAX)
            || ir.max_reg > u32::from(u16::MAX)
        {
            return None;
        }
        let max_reg = ir.max_reg as usize;
        let mut defs = vec![0u8; max_reg];
        let mut uses = vec![0u8; max_reg];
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
                    FieldSet {
                        obj, val, name_idx, ..
                    } => {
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
