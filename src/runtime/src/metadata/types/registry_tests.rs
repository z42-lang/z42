use super::*;
use crate::zpkg::{image::ModuleData, ClassDesc};

fn ordered(classes: Vec<ClassDesc>) -> Vec<String> {
    let module = Module::new(
        ModuleData {
            name: "test".into(),
            string_pool: vec![],
            classes,
            func_index: Default::default(),
        },
        vec![],
        Default::default(),
    );
    let index = module
        .classes
        .iter()
        .map(|c| (c.name.as_str(), c))
        .collect();
    topo_sort_classes(&module, &index)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn class(name: &str, base: Option<&str>) -> ClassDesc {
    ClassDesc {
        name: name.into(),
        base_class: base.map(str::to_owned),
        ..Default::default()
    }
}

#[test]
fn shared_and_external_bases_keep_first_visit_order() {
    let order = ordered(vec![
        class("Leaf", Some("Base")),
        class("Other", Some("External")),
        class("Base", Some("External")),
        class("Sibling", Some("Base")),
    ]);
    assert_eq!(order, ["External", "Base", "Leaf", "Other", "Sibling"]);
}

#[test]
fn duplicate_names_use_last_descriptor_and_cycles_stop_at_first_revisit() {
    let order = ordered(vec![
        class("A", Some("Ignored")),
        class("B", Some("A")),
        class("A", Some("B")),
        class("Self", Some("Self")),
    ]);
    assert_eq!(order, ["B", "A", "Self"]);
}

#[test]
fn deep_reverse_declarations_do_not_require_recursive_descent() {
    let n = 16_384;
    let order = ordered(
        (0..n)
            .map(|i| ClassDesc {
                name: i.to_string(),
                base_class: (i + 1 < n).then(|| (i + 1).to_string()),
                ..Default::default()
            })
            .collect(),
    );
    assert_eq!(order.len(), n);
    assert!(order
        .iter()
        .rev()
        .enumerate()
        .all(|(i, name)| *name == i.to_string()));
}
