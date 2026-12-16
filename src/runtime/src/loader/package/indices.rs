use super::*;

pub fn build_block_indices(module: &mut Module) {
    for func in &mut module.functions {
        func.prepare();
    }
}

/// Precompute function name → index mapping for O(1) call dispatch.
pub fn build_func_index(module: &mut Module) {
    module.func_index = module
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
}
