//! Lazy VM-local operand caches. Definitions contain names and source positions only.
use crate::zpkg::ir::{Function, Instruction};
use crate::object::tokens::{TypeKeyCell, UNRESOLVED};
use crate::object::{ElemType, StructTypeCell, TypeArgs};
use rustc_hash::{FxHashMap, FxHashSet};
#[derive(Debug)]
pub(super) struct CodeSites {
    pub(crate) block_offsets: Box<[u32]>,
    pub(crate) indices: Box<[u32]>,
    pub(crate) type_keys: Vec<TypeKeyCell>,
    pub(crate) object_args: Vec<TypeArgs>,
    pub(crate) array_types: Vec<ElemType>,
    pub(crate) catch_keys: Vec<TypeKeyCell>,
    pub(crate) struct_types: Vec<StructTypeCell>,
    pub(crate) legacy_struct_views: FxHashSet<u32>,
}
impl CodeSites {
    #[inline]
    pub(crate) fn index_at(&self, block: usize, instr: usize) -> u32 {
        self.indices[self.block_offsets[block] as usize + instr]
    }

    pub(crate) fn new(function: &Function) -> Self {
        let total_instrs: usize = function.blocks.iter().map(|b| b.instructions.len()).sum();
        let mut block_offsets = Vec::with_capacity(function.blocks.len());
        let mut indices = Vec::with_capacity(total_instrs);
        let mut legacy_struct_views = FxHashSet::default();
        let mut type_keys = Vec::new();
        let mut array_types = Vec::new();
        let mut object_args = Vec::new();
        let catch_keys: Vec<TypeKeyCell> = (0..function.exception_table().len())
            .map(|_| TypeKeyCell::new())
            .collect();
        let mut struct_types = Vec::new();
        let mut missing_array_reg_type = false;
        for block in &function.blocks {
            block_offsets.push(indices.len() as u32);
            for instr in &block.instructions {
                let index = match instr {
                    Instruction::IsInstance(_) | Instruction::AsCast(_) => {
                        let i = type_keys.len();
                        type_keys.push(TypeKeyCell::new());
                        i as u32
                    }
                    Instruction::ObjNew(insn) => {
                        let i = object_args.len();
                        let owned: Vec<String> =
                            insn.type_args.iter().map(|s| (**s).to_owned()).collect();
                        object_args.push(TypeArgs::intern(&owned));
                        i as u32
                    }
                    Instruction::StructAlloc(_) => {
                        let i = struct_types.len();
                        struct_types.push(StructTypeCell::new());
                        i as u32
                    }
                    Instruction::ArrayNew(insn) => {
                        let i = array_types.len();
                        array_types.push(ElemType::intern(&insn.element_type));
                        i as u32
                    }
                    Instruction::ArrayNewLit(insn) => {
                        let i = array_types.len();
                        array_types.push(ElemType::intern(&insn.element_type));
                        i as u32
                    }
                    Instruction::ArrayGet { dst, .. } => {
                        missing_array_reg_type |= function.reg_types.get(*dst as usize).is_none();
                        UNRESOLVED
                    }
                    _ => UNRESOLVED,
                };
                indices.push(index);
            }
        }
        if missing_array_reg_type {
            legacy_struct_views = super::sites::legacy_struct_views(function);
        }
        Self {
            block_offsets: block_offsets.into_boxed_slice(),
            indices: indices.into_boxed_slice(),
            type_keys,
            object_args,
            array_types,
            catch_keys,
            struct_types,
            legacy_struct_views,
        }
    }
}

/// Structural uses identify the compiler's concrete struct handles in bytecode without REGT.
/// A Copy can move a handle to another register before the structural use.
fn legacy_struct_views(function: &Function) -> FxHashSet<u32> {
    let mut copies = FxHashMap::<u32, Vec<u32>>::default();
    let mut pending = Vec::new();
    for instr in function.blocks.iter().flat_map(|b| &b.instructions) {
        match instr {
            Instruction::Copy { dst, src } => copies.entry(*dst).or_default().push(*src),
            Instruction::StructCopy { dst, src, .. } => pending.extend([*dst, *src]),
            Instruction::StructFieldGetPrim(insn) => pending.push(insn.base),
            Instruction::StructFieldSetPrim(insn) => pending.push(insn.base),
            _ => {}
        }
    }
    let mut views = FxHashSet::default();
    while let Some(reg) = pending.pop() {
        if views.insert(reg) {
            if let Some(sources) = copies.get(&reg) {
                pending.extend(sources);
            }
        }
    }
    views
}
