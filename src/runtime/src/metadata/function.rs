//! A VM's function linkage, sharing an immutable definition with its image.
use super::sites::CodeSites;
use super::suspend_liveness::SuspendLiveness;
use crate::metadata::resolve::ResolvedTokens;
use crate::object::tokens::{FnIdCell, ForwardCell, TypeKeyCell};
use crate::{zpkg::ir, object::TypeDesc};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, OnceLock};

/// Prepared definitions have a label index. Hand-built IR can omit it.
pub(crate) fn block_position(func: &ir::Function, label: &str) -> Option<usize> {
    func.block_index.get(label).copied()
        .or_else(|| func.blocks.iter().position(|block| block.label == label))
}

/// An unresolved boundary invalidates only this clause. Keep the original
/// table index for generic type keys when later clauses are considered.
pub(crate) fn protected_range(
    func: &ir::Function,
    entry: &ir::ExceptionEntry,
) -> Option<std::ops::Range<usize>> {
    let start = block_position(func, &entry.try_start)?;
    let end = block_position(func, &entry.try_end)?;
    Some(start..end)
}

/// Mutually exclusive method shapes. The constant stays in the immutable IR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ForwardShape {
    Other,
    FieldReader,
    Add,
    Sub,
    ReverseSub,
    Mul,
    BitAnd,
    BitOr,
    BitXor,
    Const,
    Identity,
    EqI64,
}

const FN_FLAG_NO_SUSPEND: u8 = 1 << 0;
const FN_FLAG_IS_CTOR: u8 = 1 << 1;

fn is_constructor_fn_name(name: &str) -> bool {
    let Some(dot) = crate::zpkg::index::type_names::last_top_dot(name) else {
        return false;
    };
    let owner = &name[..dot];
    let member = &name[dot + 1..];
    let member_base = member.split_once('$').map_or(member, |(base, _)| base);
    let member_base = member_base
        .split_once('<')
        .map_or(member_base, |(base, _)| base);
    !member_base.is_empty() && member_base == crate::zpkg::index::type_names::simple(owner)
}

pub type OwnerInitCell = Arc<OnceLock<Option<Arc<TypeDesc>>>>;
#[derive(Debug)]
pub struct Function {
    definition: Arc<ir::Function>,
    pub resolved: OnceLock<Box<ResolvedTokens>>,
    pub owner_init: OwnerInitCell,
    pub id: FnIdCell,
    pub forward: ForwardCell,
    pub(crate) forward_shape: OnceLock<ForwardShape>,
    /// The first scalar layout seen by a native direct reader, shared by its callers.
    pub direct_reader: OnceLock<super::dispatch::ic::FieldIcEntry>,
    /// Epoch at which the normal module-init and owner-cctor barriers were settled.
    pub call_init_ready: AtomicU32,
    pub(crate) lowered_ir: OnceLock<Box<super::lowered_ir::CachedIrFunction>>,
    /// Base offset into the VM's `StrTable` added to every `ConstStr` operand in this function.
    str_base: u32,
    /// Precomputed async-suspension boundary flags (`FN_FLAG_NO_SUSPEND | FN_FLAG_IS_CTOR`).
    suspend_flags: u8,
    sites: OnceLock<Box<CodeSites>>,
    suspend_liveness: OnceLock<Box<SuspendLiveness>>,
    /// 128-bit GC root mask `[lo, hi]` published by the optimizing JIT for `Normal` activations
    /// with `<= 128` registers. `[u64::MAX; 2]` means scan all slots `0..len`.
    jit_gc_root_mask: [std::sync::atomic::AtomicU64; 2],
    /// Optional lazy ZBC body source `(member_bodies, slot)` for packed `.zpkg` functions.
    lazy_body: Option<(Arc<crate::zpkg::reader::LazyMemberBodies>, u32)>,
    /// Materialized `ir::Function` once a lazy body has been decoded on first access.
    decoded_def: OnceLock<Arc<ir::Function>>,
    /// Optional shared lazy `.zsym` sidecar handle + this function's slot index.
    lazy_debug: Option<(Arc<crate::zpkg::reader::LazySidecar>, u32)>,
}
impl Function {
    pub fn new(definition: ir::Function) -> Self {
        Self::from_definition(Arc::new(definition))
    }
    pub(crate) fn from_definition(definition: Arc<ir::Function>) -> Self {
        let mut suspend_flags = 0u8;
        if definition.custom_attributes().iter().any(|a| a.type_name == "$NoSuspend") {
            suspend_flags |= FN_FLAG_NO_SUSPEND;
        }
        if is_constructor_fn_name(&definition.name) {
            suspend_flags |= FN_FLAG_IS_CTOR;
        }
        Self {
            definition,
            resolved: OnceLock::new(),
            owner_init: Default::default(),
            id: Default::default(),
            forward: Default::default(),
            forward_shape: OnceLock::new(),
            direct_reader: OnceLock::new(),
            call_init_ready: AtomicU32::new(0),
            lowered_ir: OnceLock::new(),
            str_base: 0,
            suspend_flags,
            sites: OnceLock::new(),
            suspend_liveness: OnceLock::new(),
            jit_gc_root_mask: [
                std::sync::atomic::AtomicU64::new(u64::MAX),
                std::sync::atomic::AtomicU64::new(u64::MAX),
            ],
            lazy_body: None,
            decoded_def: OnceLock::new(),
            lazy_debug: None,
        }
    }
    #[inline]
    pub fn is_no_suspend(&self) -> bool {
        (self.suspend_flags & FN_FLAG_NO_SUSPEND) != 0
    }
    #[inline]
    pub fn blocks_async_suspend(&self) -> bool {
        self.suspend_flags != 0
    }
    #[inline]
    pub(crate) fn set_lazy_body(
        &mut self,
        bodies: Arc<crate::zpkg::reader::LazyMemberBodies>,
        slot: u32,
    ) {
        self.lazy_body = Some((bodies, slot));
    }
    /// True if this function's bytecode body has not yet been decoded.
    #[inline]
    pub fn is_body_lazy(&self) -> bool {
        self.lazy_body.is_some() && self.decoded_def.get().is_none()
    }
    /// Optional lazy body source for packed `.zpkg` functions.
    #[inline]
    pub(crate) fn lazy_bodies(&self) -> Option<&Arc<crate::zpkg::reader::LazyMemberBodies>> {
        self.lazy_body.as_ref().map(|(bodies, _)| bodies)
    }
    /// Return the materialized `ir::Function` (decoding its ZBC body on first access
    /// if this function was loaded lazily from a packed `.zpkg`).
    #[inline]
    pub fn body(&self) -> &ir::Function {
        if let Some((bodies, slot)) = self.lazy_body.as_ref() {
            return self.decoded_def.get_or_init(|| {
                match bodies.decode_function(*slot as usize, &self.definition) {
                    Ok(decoded) => Arc::new(decoded),
                    Err(e) => {
                        crate::tracing::error!(
                            "lazy zbc body decode failed for `{}`: {e}",
                            self.definition.name
                        );
                        self.definition.clone()
                    }
                }
            });
        }
        &self.definition
    }
    #[inline]
    pub fn reg_file_len(&self) -> u32 {
        self.body().reg_file_len()
    }
    #[inline]
    pub fn exception_table(&self) -> &[ir::ExceptionEntry] {
        self.body().exception_table()
    }
    #[inline]
    pub fn jit_gc_root_mask(&self) -> [u64; 2] {
        let lo = self.jit_gc_root_mask[0].load(std::sync::atomic::Ordering::Acquire);
        let hi = self.jit_gc_root_mask[1].load(std::sync::atomic::Ordering::Relaxed);
        [lo, hi]
    }
    #[inline]
    pub fn set_jit_gc_root_mask(&self, mask_lo: u64, mask_hi: u64) {
        self.jit_gc_root_mask[1].store(mask_hi, std::sync::atomic::Ordering::Relaxed);
        self.jit_gc_root_mask[0].store(mask_lo, std::sync::atomic::Ordering::Release);
    }
    #[inline]
    pub fn str_base(&self) -> u32 {
        self.str_base
    }
    #[inline]
    pub fn resolve_str_id(&self, idx: u32) -> u32 {
        self.str_base.saturating_add(idx)
    }
    pub fn definition(&self) -> &ir::Function {
        self.body()
    }
    pub(crate) fn shared_definition(&self) -> Arc<ir::Function> {
        if let Some((bodies, slot)) = self.lazy_body.as_ref() {
            return Arc::clone(self.decoded_def.get_or_init(|| {
                match bodies.decode_function(*slot as usize, &self.definition) {
                    Ok(decoded) => Arc::new(decoded),
                    Err(e) => {
                        crate::tracing::error!(
                            "lazy zbc body decode failed for `{}`: {e}",
                            self.definition.name
                        );
                        self.definition.clone()
                    }
                }
            }));
        }
        if self.is_prepared() {
            return self.definition.clone();
        }
        let mut definition = (*self.definition).clone();
        definition.prepare();
        Arc::new(definition)
    }
    pub fn type_key(&self, block: usize, instr: usize) -> &TypeKeyCell {
        let sites = self.sites();
        &sites.type_keys[sites.index_at(block, instr) as usize]
    }
    pub fn array_type(&self, block: usize, instr: usize) -> crate::object::ElemType {
        let sites = self.sites();
        sites.array_types[sites.index_at(block, instr) as usize]
    }
    pub fn object_args(&self, block: usize, instr: usize) -> crate::object::TypeArgs {
        let sites = self.sites();
        sites.object_args[sites.index_at(block, instr) as usize]
    }
    pub fn struct_type_site(&self, block: usize, instr: usize) -> &crate::object::StructTypeCell {
        let sites = self.sites();
        &sites.struct_types[sites.index_at(block, instr) as usize]
    }
    pub fn catch_key(&self, entry: usize) -> &TypeKeyCell {
        &self.sites().catch_keys[entry]
    }
    pub fn array_get_erased(&self, dst: u32) -> bool {
        match self.reg_types.get(dst as usize) {
            Some(ty) => *ty == ir::reg_type::IrType::Unknown,
            None => !self.sites().legacy_struct_views.contains(&dst),
        }
    }
    fn sites(&self) -> &CodeSites {
        self.sites
            .get_or_init(|| Box::new(CodeSites::new(self.body())))
    }
    #[inline]
    pub(crate) fn set_lazy_debug(&mut self, sidecar: Arc<crate::zpkg::reader::LazySidecar>, slot: u32) {
        self.lazy_debug = Some((sidecar, slot));
    }
    #[inline]
    pub(crate) fn lazy_debug(&self) -> Option<&(Arc<crate::zpkg::reader::LazySidecar>, u32)> {
        self.lazy_debug.as_ref()
    }
    #[inline]
    pub fn line_table(&self) -> &[crate::zpkg::debug::LineEntry] {
        let eager = self.definition.line_table();
        if !eager.is_empty() {
            return eager;
        }
        match self.lazy_debug.as_ref() {
            Some((sidecar, slot)) => sidecar.line_table(*slot as usize),
            None => &[],
        }
    }
    #[inline]
    pub fn local_vars(&self) -> &[crate::zpkg::debug::LocalVar] {
        let eager = self.definition.local_vars();
        if !eager.is_empty() {
            return eager;
        }
        match self.lazy_debug.as_ref() {
            Some((sidecar, slot)) => sidecar.local_vars(*slot as usize),
            None => &[],
        }
    }
    /// Formatted frame display name without triggering lazy `.zsym` sidecar loading.
    pub fn display_name(&self) -> Arc<str> {
        if let Some((name, _)) = self.definition.frame_meta.get() {
            return Arc::clone(name);
        }
        Arc::from(crate::zpkg::debug::format_frame_name(&self.definition))
    }
    pub fn frame_name_file(&self) -> (Arc<str>, Arc<str>) {
        let (name, file) = self.definition.frame_meta.get_or_init(|| {
            let file = self.line_table().first().and_then(|e| e.file.as_deref()).unwrap_or("");
            (Arc::from(crate::zpkg::debug::format_frame_name(&self.definition)), Arc::from(file))
        });
        (name.clone(), file.clone())
    }
    fn suspend_liveness(&self) -> &SuspendLiveness {
        self.suspend_liveness
            .get_or_init(|| Box::new(SuspendLiveness::compute_for(self)))
    }

    pub(crate) fn suspend_sites(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.suspend_liveness().offsets().map(|offset| {
            let (block, instr) = self.offset_to_site(offset);
            (block as usize, instr as usize)
        })
    }

    /// True if the function body directly contains an async suspension builtin.
    /// Does not initialize lazy `suspend_liveness` metadata.
    pub(crate) fn has_async_suspend(&self) -> bool {
        self.body().blocks.iter().any(|b| {
            b.instructions.iter().any(|ins| {
                matches!(
                    ins,
                    crate::zpkg::ir::Instruction::Builtin(bi)
                        if matches!(
                            &*bi.name,
                            "__async_suspend" | "__await_task" | "__task_wait_single_settled"
                        )
                )
            })
        })
    }

    pub fn live_regs_after_suspend(&self, block: usize, instr: usize) -> &[u16] {
        self.suspend_liveness().live_after(block, instr)
    }

    pub fn suspend_site(
        &self,
        block: usize,
        instr: usize,
    ) -> (&Arc<str>, &Arc<str>, &Arc<str>, Option<&super::suspend_liveness::SuspendSiteInfo>) {
        let liveness = self.suspend_liveness();
        let (func_name, display_name, file) = liveness.names();
        (func_name, display_name, file, liveness.site_info(block, instr))
    }
    pub fn clear_link_state(&mut self) {
        self.resolved.take();
        if self.owner_init.get().is_some() {
            self.owner_init = Default::default();
        }
        self.id = Default::default();
        self.forward = Default::default();
        self.forward_shape.take();
        self.direct_reader.take();
        *self.call_init_ready.get_mut() = 0;
        self.lowered_ir.take();
        self.sites.take();
        self.suspend_liveness.take();
    }
    /// Relocate `ConstStr` operands into a VM's `StrTable` without cloning the shared `ir::Function`.
    pub(crate) fn set_str_base(&mut self, offset: u32) {
        if offset == 0 {
            return;
        }
        self.clear_link_state();
        self.str_base = self.str_base.saturating_add(offset);
    }
    /// Rebase string literals in-place when merging freshly decoded modules before caching.
    pub(crate) fn remap_string_ids(&mut self, offset: u32) {
        if offset == 0 {
            return;
        }
        if self.lazy_body.is_some() {
            self.set_str_base(offset);
            return;
        }
        self.clear_link_state();
        if !self.blocks.iter().any(|block| {
            block.instructions.iter().any(|instruction| {
                matches!(instruction, ir::Instruction::ConstStr { .. })
            })
        }) {
            return;
        }
        for block in &mut Arc::make_mut(&mut self.definition).blocks {
            for instr in &mut block.instructions {
                if let ir::Instruction::ConstStr { idx, .. } = instr {
                    *idx += offset;
                }
            }
        }
    }
    pub fn prepare(&mut self) {
        if self.lazy_body.is_some() {
            return;
        }
        if !self.is_prepared() {
            Arc::make_mut(&mut self.definition).prepare();
        }
    }
}
impl Deref for Function {
    type Target = ir::Function;
    fn deref(&self) -> &Self::Target {
        &self.definition
    }
}
impl DerefMut for Function {
    fn deref_mut(&mut self) -> &mut Self::Target {
        if self.lazy_body.is_some() {
            let decoded = self.shared_definition();
            self.definition = decoded;
            self.lazy_body = None;
            self.decoded_def.take();
        }
        self.clear_link_state();
        self.lowered_ir.take();
        let definition = Arc::make_mut(&mut self.definition);
        definition.block_index.clear();
        definition.branch_targets.clear();
        definition.frame_meta = std::sync::OnceLock::new();
        definition.max_reg = 0;
        definition
    }
}
