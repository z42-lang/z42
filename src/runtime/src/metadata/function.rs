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

pub type OwnerInitCell = Arc<OnceLock<Option<Arc<TypeDesc>>>>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FusionInputs {
    pub(crate) no_fusion: bool,
    pub(crate) no_typed_fusion: bool,
    pub(crate) fusion_debug: bool,
}
#[derive(Debug)]
pub struct Function {
    definition: Arc<ir::Function>,
    pub resolved: OnceLock<ResolvedTokens>,
    pub owner_init: OwnerInitCell,
    pub id: FnIdCell,
    pub forward: ForwardCell,
    pub field_forward: OnceLock<bool>,
    /// The first scalar layout seen by a native direct reader, shared by its callers.
    pub direct_reader: OnceLock<super::dispatch::ic::FieldICEntry>,
    /// Epoch at which the normal module-init and owner-cctor barriers were settled.
    pub call_init_ready: AtomicU32,
    pub(crate) fusion_inputs: Option<FusionInputs>,
    // Only the selected baseline engine knows the plan type. Never serialize it
    // or share it with another VM through the decoded image.
    pub(crate) baseline_plan: OnceLock<Box<dyn std::any::Any + Send + Sync>>,
    sites: OnceLock<Box<CodeSites>>,
    suspend_liveness: OnceLock<Box<SuspendLiveness>>,
}
impl Function {
    pub fn new(definition: ir::Function) -> Self {
        Self::from_definition(Arc::new(definition))
    }
    pub(crate) fn from_definition(definition: Arc<ir::Function>) -> Self {
        Self {
            definition,
            resolved: OnceLock::new(),
            owner_init: Default::default(),
            id: Default::default(),
            forward: Default::default(),
            field_forward: OnceLock::new(),
            direct_reader: OnceLock::new(),
            call_init_ready: AtomicU32::new(0),
            fusion_inputs: None,
            baseline_plan: OnceLock::new(),
            sites: OnceLock::new(),
            suspend_liveness: OnceLock::new(),
        }
    }
    pub fn definition(&self) -> &ir::Function {
        &self.definition
    }
    pub(crate) fn shared_definition(&self) -> Arc<ir::Function> {
        if self.is_prepared() {
            return self.definition.clone();
        }
        let mut definition = (*self.definition).clone();
        definition.prepare();
        Arc::new(definition)
    }
    pub fn type_key(&self, block: usize, instr: usize) -> &TypeKeyCell {
        let sites = self.sites();
        &sites.type_keys[sites.indices[block][instr] as usize]
    }
    pub fn array_type(&self, block: usize, instr: usize) -> crate::object::ElemType {
        let sites = self.sites();
        sites.array_types[sites.indices[block][instr] as usize]
    }
    pub fn object_args(&self, block: usize, instr: usize) -> crate::object::TypeArgs {
        let sites = self.sites();
        sites.object_args[sites.indices[block][instr] as usize]
    }
    pub fn struct_type_site(&self, block: usize, instr: usize) -> &crate::object::StructTypeCell {
        let sites = self.sites();
        &sites.struct_types[sites.indices[block][instr] as usize]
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
            .get_or_init(|| Box::new(CodeSites::new(&self.definition)))
    }
    fn suspend_liveness(&self) -> &SuspendLiveness {
        self.suspend_liveness
            .get_or_init(|| Box::new(SuspendLiveness::compute(&self.definition)))
    }

    #[cfg(feature = "jit")]
    pub(crate) fn suspend_sites(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.suspend_liveness().offsets().map(|offset| {
            let (block, instr) = self.offset_to_site(offset);
            (block as usize, instr as usize)
        })
    }

    pub fn live_regs_after_suspend(&self, block: usize, instr: usize) -> &[u16] {
        self.suspend_liveness().live_after(block, instr)
    }
    pub fn clear_link_state(&mut self) {
        self.resolved.take();
        if self.owner_init.get().is_some() {
            self.owner_init = Default::default();
        }
        self.id = Default::default();
        self.forward = Default::default();
        self.field_forward.take();
        self.direct_reader.take();
        *self.call_init_ready.get_mut() = 0;
        self.sites.take();
        self.suspend_liveness.take();
    }
    /// Rebase string literals while preserving the prepared control-flow and frame metadata.
    /// Only functions with string operands need a private definition.
    pub(crate) fn remap_string_ids(&mut self, offset: u32) {
        if offset == 0 {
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
        self.clear_link_state();
        self.fusion_inputs = None;
        self.baseline_plan.take();
        let definition = Arc::make_mut(&mut self.definition);
        definition.block_index.clear();
        definition.branch_targets.clear();
        definition.frame_meta = None;
        definition.max_reg = 0;
        definition
    }
}
