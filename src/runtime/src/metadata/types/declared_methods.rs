//! Assemble the declarations used by reflection and virtual dispatch before inheritance.
use crate::metadata::Function;
use crate::object::TypeDesc;
use rustc_hash::{FxHashMap, FxHashSet};

#[derive(Default)]
pub(super) struct DeclaredMethods {
    pub(super) names: Vec<Box<str>>,
    pub(super) static_flags: Vec<bool>,
    pub(super) constructors: Vec<Box<str>>,
}

impl DeclaredMethods {
    #[inline]
    pub(super) fn collect(
        class_name: &str,
        functions: &[Function],
        owners: &FxHashMap<&str, Vec<usize>>,
    ) -> Self {
        let mut declared = Self::default();
        if let Some(indices) = owners.get(class_name) {
            for &index in indices {
                let func = &functions[index];
                let member = &func.name[class_name.len() + 1..];
                // Reflection uses the same key for nested types and mangled overloads.
                // Constructors must never be invokable as ordinary instance methods.
                if TypeDesc::is_ctor_member(class_name, member) {
                    if !func.is_static {
                        declared
                            .constructors
                            .push(func.name.clone().into_boxed_str());
                    }
                } else if !member.starts_with("__") {
                    declared.push(func.name.clone().into_boxed_str(), func.is_static);
                }
            }
            declared.constructors.sort_unstable();
            declared.constructors.dedup();
        }

        if let Some(def) = TypeDesc::erased_definition_name(class_name) {
            if let Some(indices) = owners.get(def).filter(|indices| !indices.is_empty()) {
                declared.append_shared(class_name, def, functions, indices);
            }
        }
        declared
    }

    // Keep the fully qualified names for reflection. Virtual dispatch derives
    // slot keys later and uses the matching flags to exclude static methods.
    fn push(&mut self, name: Box<str>, is_static: bool) {
        self.names.push(name);
        self.static_flags.push(is_static);
    }

    fn append_shared(
        &mut self,
        class_name: &str,
        def: &str,
        functions: &[Function],
        indices: &[usize],
    ) {
        // A constructed type can override an inherited slot with a body emitted
        // only on its erased definition. A specialized body of the same key wins.
        let candidates = indices.iter().filter_map(|&index| {
            let func = &functions[index];
            let member = &func.name[def.len() + 1..];
            (!TypeDesc::is_ctor_member(def, member) && !member.starts_with("__"))
                .then_some((func, member))
        });
        // With no specialized keys to borrow, no staging buffer is needed.
        if self.names.is_empty() {
            for (func, _) in candidates {
                self.push(func.name.clone().into_boxed_str(), func.is_static);
            }
            return;
        }
        let specialized: FxHashSet<&str> = self
            .names
            .iter()
            .map(|fq| TypeDesc::derive_simple_method_name(class_name, fq))
            .collect();
        // Stage the shared bodies while the keys borrow the specialized names.
        let mut shared = Vec::new();
        for (func, member) in candidates {
            if specialized.contains(member) {
                continue;
            }
            shared.push(func);
        }
        for func in shared {
            self.push(func.name.clone().into_boxed_str(), func.is_static);
        }
    }
}
