use super::*;

pub fn build_block_indices_with_fusion(module: &mut Module, fusion_inputs: FusionInputSource) {
    for func in &mut module.functions {
        let ready = !func.blocks.is_empty() && func.branch_targets.len() == func.blocks.len();
        func.prepare();
        if !ready || func.fusion_inputs.is_none() {
            func.fusion_inputs = Some(fusion_inputs.get());
            func.baseline_plan.take();
        }
    }
}

/// Precompute function name → index mapping for O(1) call dispatch.
pub fn build_func_index(module: &mut Module) {
    module.func_index = module.functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
}
