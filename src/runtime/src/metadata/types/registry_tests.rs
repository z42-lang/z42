use super::*;
use crate::zpkg::{image::ModuleData, ClassDesc};

fn declarations(classes: Vec<ClassDesc>) -> Module {
    Module::new(
        ModuleData {
            name: "test".into(),
            string_pool: vec![],
            classes,
            func_index: Default::default(),
        },
        vec![],
        Default::default(),
    )
}

fn ordered(classes: Vec<ClassDesc>) -> Vec<String> {
    let module = declarations(classes);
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

fn type_chains(count: usize, depth: usize, data: bool) -> Module {
    assert!(depth > 0 && count % depth == 0);
    let name = |i| format!("Bench.Namespace.Type{i}");
    let classes = (0..count)
        .map(|i| {
            let mut desc = ClassDesc {
                name: name(i),
                base_class: ((i + 1) % depth != 0).then(|| name(i + 1)),
                ..Default::default()
            };
            if data && desc.base_class.is_none() {
                desc.fields = Box::new([crate::zpkg::ir::FieldDesc {
                    name: "value".into(),
                    type_tag: "int".into(),
                    attributes: Box::new([]),
                    visibility: 0,
                }]);
            }
            desc
        })
        .collect();
    declarations(classes)
}

fn check_chains(module: &Module, data: bool) {
    assert_eq!(module.type_registry.len(), module.classes.len());
    for class in &module.classes {
        let td = &module.type_registry[&class.name];
        if let Some(base) = &class.base_class {
            assert!(module.type_registry[base].id.0 < td.id.0);
        }
        assert_eq!(td.fields.len(), usize::from(data));
        if data {
            assert_eq!(td.field_index.get("value"), Some(&0));
        }
    }
}

#[test]
fn functionless_module_registers_base_fields_before_derived_types() {
    let mut module = type_chains(12, 4, true);
    assert_eq!(functions_by_owner(&module).capacity(), 0);
    build_package_type_registry(&mut module).unwrap();
    check_chains(&module, true);
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_type_assembly() {
    use std::hint::black_box;
    use std::time::Instant;

    for (count, depth, data) in [
        (8, 1, false),
        (1024, 1, false),
        (1024, 16, false),
        (1024, 128, false),
        (1024, 16, true),
    ] {
        let mut module = type_chains(count, depth, data);
        build_package_type_registry(&mut module).unwrap();
        check_chains(&module, data);
        let mut samples = [0; 101];
        for elapsed in &mut samples {
            // Drop the previous descriptors before timing a fresh assembly.
            module.type_registry = Default::default();
            let start = Instant::now();
            build_package_type_registry(black_box(&mut module)).unwrap();
            *elapsed = start.elapsed().as_nanos();
            black_box(&module.type_registry);
        }
        check_chains(&module, data);
        samples.sort_unstable();
        println!(
            "types={count} depth={depth} data={data} median_ns={}",
            samples[50]
        );
    }
}
