//! Assemble members of a single package. Packed members share one string pool.
//! Members with independent pools need package-relative literal indices.
use crate::metadata::Module;
use anyhow::Result;
use std::collections::HashSet;

/// Merge an ordered sequence of IR modules into a single flat module.
///
/// Merge rules:
/// - `string_pool`: concatenated in order; `ConstStr.idx` remapped accordingly.
/// - `classes`: idempotent merge by `name` (first definition wins).
/// - `functions`: idempotent merge by `name` (first definition wins).
/// - `name`: taken from the first module.
pub fn merge_modules(modules: Vec<Module>) -> Result<Module> {
    merge_modules_with_pool(modules, MemberPool::Local)
}

pub(super) enum MemberPool {
    Local,
    Shared(Vec<String>),
    /// The loader holds the packed pool separately and consumes the rows once.
    External,
}

/// Packed members already index the shared pool. Without one, concatenate
/// member pools and rebase their literal references in member order.
pub(super) fn merge_modules_with_pool(
    mut modules: Vec<Module>,
    pool: MemberPool,
) -> Result<Module> {
    if modules.is_empty() {
        anyhow::bail!("merge_modules: no modules provided");
    }
    if modules.len() == 1 {
        let mut single = modules.pop().unwrap();
        if let MemberPool::Shared(pool) = pool {
            single.string_pool = pool;
        }
        return Ok(single);
    }

    let name = modules[0].name.clone();
    let rebase = matches!(pool, MemberPool::Local);
    let mut classes = Vec::new();
    let mut functions = Vec::new();
    let mut string_pool = match pool {
        MemberPool::Local => Vec::new(),
        MemberPool::Shared(strings) => strings,
        MemberPool::External => {
            // Registration consumes the rows immediately. Keep normal vector
            // growth for editable modules, which can still acquire definitions.
            classes.reserve_exact(modules.iter().map(|m| m.classes.len()).sum());
            functions.reserve_exact(modules.iter().map(|m| m.functions.len()).sum());
            Vec::new()
        }
    };

    for module in modules {
        let (module, mut module_functions, _) = module.into_parts();
        if rebase {
            let str_offset = string_pool.len() as u32;
            string_pool.extend(module.string_pool);
            remap_functions(&mut module_functions, str_offset);
        }

        classes.extend(module.classes);
        functions.extend(module_functions);
    }
    retain_first_by_name(&mut classes, |class| &class.name);
    retain_first_by_name(&mut functions, |function| &function.name);

    let merged = Module::new(crate::zpkg::image::ModuleData {
        name,
        string_pool,
        classes,
        func_index: rustc_hash::FxHashMap::default(),
    }, functions, rustc_hash::FxHashMap::default());
    Ok(merged)
}

/// Borrow names only while rows are stationary. Keep duplicate positions
/// in ascending order so compaction preserves the first definition and order.
fn retain_first_by_name<T>(rows: &mut Vec<T>, name: impl Fn(&T) -> &str) {
    let mut seen = HashSet::with_capacity(rows.len());
    let mut duplicates = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if !seen.insert(name(row)) {
            duplicates.push(i);
        }
    }
    if duplicates.is_empty() {
        return;
    }
    let mut duplicates = duplicates.into_iter().peekable();
    let mut index = 0;
    rows.retain(|_| {
        let keep = duplicates.next_if_eq(&index).is_none();
        index += 1;
        keep
    });
}

/// Rebase member-local literals into the package pool before VM registration.
fn remap_functions(functions: &mut [crate::metadata::Function], str_offset: u32) {
    for func in functions { func.remap_string_ids(str_offset); }
}

#[cfg(test)]
#[path = "merge_tests.rs"]
mod tests;
