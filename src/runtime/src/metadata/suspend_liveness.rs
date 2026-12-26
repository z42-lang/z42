//! Lazy backward register-liveness bitmaps for async suspend points.
//!
//! Only functions that actually hit a slow-path suspension compute this table
//! (cached once per [`super::Function`] via `OnceLock`). Fast-path synchronous
//! completions pay zero memory and zero analysis time.

use crate::zpkg::ir::{BranchTargets, Function as IrFunction, Instruction, Reg, Terminator};
use std::sync::{Arc, OnceLock};

/// Cached static metadata for one suspend site `(block, instr)` in a function.
#[derive(Debug)]
pub struct SuspendSiteInfo {
    pub key: u32,
    pub live_regs: Arc<[u16]>,
    pub call_line: u32,
    pub call_col: u32,
    pub await_line: u32,
    pub await_col: u32,
}

fn empty_arc_str() -> Arc<str> {
    static EMPTY: OnceLock<Arc<str>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from("")))
}

/// Compact per-suspend-site live register indices and cached location metadata for one function.
#[derive(Debug)]
pub struct SuspendLiveness {
    func_name: Arc<str>,
    display_name: Arc<str>,
    file: Arc<str>,
    /// Sorted by packed `(block << 16) | instr` site key.
    sites: Box<[SuspendSiteInfo]>,
}

impl Default for SuspendLiveness {
    fn default() -> Self {
        let empty = empty_arc_str();
        Self {
            func_name: Arc::clone(&empty),
            display_name: Arc::clone(&empty),
            file: empty,
            sites: Box::new([]),
        }
    }
}

impl SuspendLiveness {
    #[cfg(test)]
    pub fn compute(func: &IrFunction) -> Self {
        let (display_name, file) = func.frame_name_file();
        Self::compute_with(func, func.line_table(), display_name, file)
    }

    pub(crate) fn compute_for(func: &super::Function) -> Self {
        if func.lazy_debug().is_some() {
            // Defer .zsym I/O and parsing until an async stack trace is actually captured.
            return Self::compute_with(func.body(), &[], func.display_name(), empty_arc_str());
        }
        let (display_name, file) = func.frame_name_file();
        Self::compute_with(func.body(), func.line_table(), display_name, file)
    }

    fn compute_with(
        func: &IrFunction,
        line_table: &[crate::zpkg::debug::LineEntry],
        display_name: Arc<str>,
        file: Arc<str>,
    ) -> Self {
        let func_name: Arc<str> = Arc::from(func.name.as_str());
        let num_blocks = func.blocks.len();
        let num_regs = func.reg_file_len() as usize;
        if num_blocks == 0 || num_regs == 0 || !has_suspend_site(func) {
            return Self { func_name, display_name, file, sites: Box::new([]) };
        }

        let words = num_regs.div_ceil(64);
        let succs = build_cfg_successors(func);
        let exc_edges = build_exception_edges(func);

        let mut live_in = vec![0u64; num_blocks * words];
        let mut exc_live = vec![0u64; num_blocks * words];
        let mut cur = vec![0u64; words];

        let mut changed = true;
        while changed {
            changed = false;
            for b in (0..num_blocks).rev() {
                compute_exc_live(b, words, &exc_edges, &live_in, &mut exc_live[b * words..(b + 1) * words]);
                init_block_out(
                    &func.blocks[b].terminator,
                    &succs[b],
                    &live_in,
                    &exc_live[b * words..(b + 1) * words],
                    words,
                    num_regs,
                    &mut cur,
                );
                for ins in func.blocks[b].instructions.iter().rev() {
                    step_backward(ins, &exc_live[b * words..(b + 1) * words], num_regs, &mut cur);
                }
                let slot = &mut live_in[b * words..(b + 1) * words];
                if slot != cur.as_slice() {
                    slot.copy_from_slice(&cur);
                    changed = true;
                }
            }
        }

        let pin_this = !func.is_static && func.param_count > 0;
        let pin_sret = (func.method_flags & crate::zpkg::ir::METHOD_FLAG_SRET != 0)
            .then_some(func.param_count);
        let mut sites = Vec::new();
        for b in 0..num_blocks {
            let block = &func.blocks[b];
            if !block.instructions.iter().any(|i| suspend_dst(i).is_some()) {
                continue;
            }
            compute_exc_live(b, words, &exc_edges, &live_in, &mut exc_live[b * words..(b + 1) * words]);
            init_block_out(
                &block.terminator,
                &succs[b],
                &live_in,
                &exc_live[b * words..(b + 1) * words],
                words,
                num_regs,
                &mut cur,
            );
            for (i, ins) in block.instructions.iter().enumerate().rev() {
                if let Some(dst) = suspend_dst(ins) {
                    let regs: Arc<[u16]> = Arc::from(collect_live_after(
                        &cur,
                        &exc_live[b * words..(b + 1) * words],
                        dst,
                        pin_this,
                        pin_sret,
                        num_regs,
                    ));
                    let key = ((b as u32) << 16) | ((i as u32) & 0xffff);
                    let (call_line, call_col) = crate::zpkg::debug::resolve_line(
                        line_table,
                        b as u32,
                        i.saturating_sub(1) as u32,
                    );
                    let (await_line, await_col) =
                        crate::zpkg::debug::resolve_line(line_table, b as u32, i as u32);
                    sites.push(SuspendSiteInfo {
                        key,
                        live_regs: regs,
                        call_line,
                        call_col,
                        await_line,
                        await_col,
                    });
                }
                step_backward(ins, &exc_live[b * words..(b + 1) * words], num_regs, &mut cur);
            }
        }
        sites.sort_unstable_by_key(|s| s.key);
        Self { func_name, display_name, file, sites: sites.into_boxed_slice() }
    }

    pub(super) fn offsets(&self) -> impl Iterator<Item = u32> + '_ {
        self.sites.iter().map(|s| s.key)
    }

    #[inline]
    pub fn names(&self) -> (&Arc<str>, &Arc<str>, &Arc<str>) {
        (&self.func_name, &self.display_name, &self.file)
    }

    #[inline]
    pub fn site_info(&self, block: usize, instr: usize) -> Option<&SuspendSiteInfo> {
        let key = ((block as u32) << 16) | ((instr as u32) & 0xffff);
        self.sites
            .binary_search_by_key(&key, |s| s.key)
            .ok()
            .map(|idx| &self.sites[idx])
    }

    /// Return the sorted register indices live right after suspend site `(block, instr)`
    /// (excluding the suspend instruction's own `dst`, which receives the resumed value).
    #[inline]
    pub fn live_after(&self, block: usize, instr: usize) -> &[u16] {
        match self.site_info(block, instr) {
            Some(site) => &site.live_regs,
            None => &[],
        }
    }
}


#[inline]
fn suspend_dst(ins: &Instruction) -> Option<Reg> {
    match ins {
        Instruction::Call(c) => Some(c.dst),
        Instruction::VCall(v) => Some(v.dst),
        Instruction::CallIndirect { dst, .. } => Some(*dst),
        Instruction::Builtin(b) if &*b.name != "__sync_await" => Some(b.dst),
        _ => None,
    }
}

fn has_suspend_site(func: &IrFunction) -> bool {
    func.blocks
        .iter()
        .any(|b| b.instructions.iter().any(|i| suspend_dst(i).is_some()))
}

fn build_cfg_successors(func: &IrFunction) -> Vec<Vec<usize>> {
    let n = func.blocks.len();
    let mut out = Vec::with_capacity(n);
    for (i, b) in func.blocks.iter().enumerate() {
        let mut s = Vec::new();
        match func.branch_targets.get(i).copied() {
            Some(BranchTargets::Br(t)) => s.push(t),
            Some(BranchTargets::BrCond(t, f)) => {
                s.push(t);
                if f != t {
                    s.push(f);
                }
            }
            Some(BranchTargets::NoBranch) => {}
            None => match &b.terminator {
                Terminator::Br { label } => {
                    if let Some(t) = super::block_position(func, label) {
                        s.push(t);
                    }
                }
                Terminator::BrCond { true_label, false_label, .. } => {
                    if let Some(t) = super::block_position(func, true_label) {
                        s.push(t);
                    }
                    if let Some(f) = super::block_position(func, false_label) {
                        if !s.contains(&f) {
                            s.push(f);
                        }
                    }
                }
                Terminator::Ret { .. } | Terminator::Throw { .. } => {}
            },
        }
        out.push(s);
    }
    out
}

/// Per-block list of `(catch_block_idx, catch_reg)` covering that block.
fn build_exception_edges(func: &IrFunction) -> Vec<Vec<(usize, Reg)>> {
    let n = func.blocks.len();
    let mut out = vec![Vec::new(); n];
    if func.exception_table().is_empty() {
        return out;
    }
    for entry in func.exception_table() {
        let Some(range) = super::protected_range(func, entry) else { continue };
        let Some(catch_blk) = super::block_position(func, &entry.catch_label) else { continue };
        for slot in out.iter_mut().take(range.end).skip(range.start) {
            let pair = (catch_blk, entry.catch_reg);
            if !slot.contains(&pair) {
                slot.push(pair);
            }
        }
    }
    out
}

fn compute_exc_live(
    block: usize,
    words: usize,
    exc_edges: &[Vec<(usize, Reg)>],
    live_in: &[u64],
    dst_exc: &mut [u64],
) {
    dst_exc.fill(0);
    for &(catch_blk, catch_reg) in &exc_edges[block] {
        let src = &live_in[catch_blk * words..(catch_blk + 1) * words];
        let cw = (catch_reg as usize) / 64;
        let cb = (catch_reg as usize) % 64;
        for (w, (&sw, dw)) in src.iter().zip(dst_exc.iter_mut()).enumerate() {
            let masked = if w == cw { sw & !(1u64 << cb) } else { sw };
            *dw |= masked;
        }
    }
}

fn init_block_out(
    term: &Terminator,
    succs: &[usize],
    live_in: &[u64],
    exc_bits: &[u64],
    words: usize,
    num_regs: usize,
    cur: &mut [u64],
) {
    cur.copy_from_slice(exc_bits);
    for &s in succs {
        let src = &live_in[s * words..(s + 1) * words];
        for (dw, &sw) in cur.iter_mut().zip(src.iter()) {
            *dw |= sw;
        }
    }
    match term {
        Terminator::Ret { reg: Some(r) } | Terminator::Throw { reg: r } => set_bit(cur, *r, num_regs),
        Terminator::BrCond { cond, .. } => set_bit(cur, *cond, num_regs),
        Terminator::Ret { reg: None } | Terminator::Br { .. } => {}
    }
}

#[inline]
fn set_bit(bits: &mut [u64], r: Reg, num_regs: usize) {
    let idx = r as usize;
    if idx < num_regs {
        bits[idx / 64] |= 1u64 << (idx % 64);
    }
}

#[inline]
fn clear_bit(bits: &mut [u64], r: Reg, num_regs: usize) {
    let idx = r as usize;
    if idx < num_regs {
        bits[idx / 64] &= !(1u64 << (idx % 64));
    }
}

fn step_backward(ins: &Instruction, exc_bits: &[u64], num_regs: usize, cur: &mut [u64]) {
    if let Some(d) = killed_reg(ins) {
        clear_bit(cur, d, num_regs);
    }
    visit_used_regs(ins, |u| set_bit(cur, u, num_regs));
    for (dw, &ew) in cur.iter_mut().zip(exc_bits.iter()) {
        *dw |= ew;
    }
}

/// Register overwritten by `ins`. In-place blob mutations (`StructCopy`,
/// `StructCopyDynamic`) read their destination `StructRef` handle rather than
/// redefining the register slot.
fn killed_reg(ins: &Instruction) -> Option<Reg> {
    match ins {
        Instruction::StructCopy { .. } | Instruction::StructCopyDynamic { .. } => None,
        other => other.written_reg(),
    }
}

fn visit_used_regs(ins: &Instruction, mut f: impl FnMut(Reg)) {
    match ins {
        Instruction::ConstStr { .. }
        | Instruction::ConstI32 { .. }
        | Instruction::ConstI64 { .. }
        | Instruction::ConstF64 { .. }
        | Instruction::ConstBool { .. }
        | Instruction::ConstChar { .. }
        | Instruction::ConstNull { .. }
        | Instruction::MethodTypeArg { .. }
        | Instruction::LoadMethodWitness { .. }
        | Instruction::MethodStructAlloc { .. }
        | Instruction::MethodDefault { .. }
        | Instruction::LoadFn(_)
        | Instruction::Typeof(_)
        | Instruction::StaticGet(_)
        | Instruction::StructAlloc(_) => {}

        Instruction::DefaultOf { .. } => f(0),

        Instruction::Copy { src, .. }
        | Instruction::Not { src, .. }
        | Instruction::Neg { src, .. }
        | Instruction::BitNot { src, .. }
        | Instruction::ToStr { src, .. }
        | Instruction::Convert { src, .. }
        | Instruction::PinPtr { src, .. } => f(*src),

        Instruction::UnpinPtr { pinned } => f(*pinned),
        Instruction::LoadLocalAddr { slot, .. } => f(*slot),

        Instruction::Add { a, b, .. }
        | Instruction::Sub { a, b, .. }
        | Instruction::Mul { a, b, .. }
        | Instruction::Div { a, b, .. }
        | Instruction::Rem { a, b, .. }
        | Instruction::Eq { a, b, .. }
        | Instruction::Ne { a, b, .. }
        | Instruction::Lt { a, b, .. }
        | Instruction::Le { a, b, .. }
        | Instruction::Gt { a, b, .. }
        | Instruction::Ge { a, b, .. }
        | Instruction::And { a, b, .. }
        | Instruction::Or { a, b, .. }
        | Instruction::BitAnd { a, b, .. }
        | Instruction::BitOr { a, b, .. }
        | Instruction::BitXor { a, b, .. }
        | Instruction::Shl { a, b, .. }
        | Instruction::Shr { a, b, .. }
        | Instruction::StrConcat { a, b, .. } => {
            f(*a);
            f(*b);
        }

        Instruction::LoadElemAddr { arr, idx, .. }
        | Instruction::ArrayGet { arr, idx, .. } => {
            f(*arr);
            f(*idx);
        }
        Instruction::ArraySet { arr, idx, val } => {
            f(*arr);
            f(*idx);
            f(*val);
        }
        Instruction::ArrayLen { arr, .. } => f(*arr),
        Instruction::ArrayNew(insn) => f(insn.size),
        Instruction::ArrayNewLit(insn) => {
            for &r in &insn.elems {
                f(r);
            }
        }

        Instruction::LoadFieldAddr(insn) => f(insn.obj),
        Instruction::FieldGet(insn) => f(insn.obj),
        Instruction::FieldSet(insn) => {
            f(insn.obj);
            f(insn.val);
        }
        Instruction::IsInstance(insn) => f(insn.obj),
        Instruction::AsCast(insn) => f(insn.obj),
        Instruction::StaticSet(insn) => f(insn.val),

        Instruction::Call(insn) => {
            for &r in &insn.args {
                f(r);
            }
        }
        Instruction::Builtin(insn) => {
            for &r in &insn.args {
                f(r);
            }
        }
        Instruction::CallIndirect { callee, args, .. } => {
            f(*callee);
            for &r in args {
                f(r);
            }
        }
        Instruction::MkClos(insn) => {
            for &r in &insn.captures {
                f(r);
            }
        }
        Instruction::ObjNew(insn) => {
            for &r in &insn.args {
                f(r);
            }
        }
        Instruction::VCall(insn) => {
            f(insn.obj);
            for &r in &insn.args {
                f(r);
            }
        }
        Instruction::CallNative(insn) => {
            for &r in &insn.args {
                f(r);
            }
        }
        Instruction::CallNativeVtable { recv, args, .. } => {
            f(*recv);
            for &r in args {
                f(r);
            }
        }

        Instruction::StructCopy { dst, src, .. }
        | Instruction::StructCopyDynamic { dst, src } => {
            f(*dst);
            f(*src);
        }
        Instruction::StructFieldGetPrim(insn) => f(insn.base),
        Instruction::StructFieldSetPrim(insn) => {
            f(insn.base);
            f(insn.val);
        }
    }
}

fn collect_live_after(
    bits: &[u64],
    exc_bits: &[u64],
    dst: Reg,
    pin_this: bool,
    pin_sret: Option<usize>,
    num_regs: usize,
) -> Box<[u16]> {
    let mut out = Vec::new();
    for r in 0..num_regs.min(u16::MAX as usize) {
        let is_exc_live = (exc_bits[r / 64] & (1u64 << (r % 64))) != 0;
        if r as u32 == dst && !is_exc_live {
            continue;
        }
        let is_set = (bits[r / 64] & (1u64 << (r % 64))) != 0;
        if is_set || is_exc_live || (pin_this && r == 0) || pin_sret == Some(r) {
            out.push(r as u16);
        }
    }
    out.into_boxed_slice()
}

#[cfg(test)]
#[path = "suspend_liveness_tests.rs"]
mod suspend_liveness_tests;
