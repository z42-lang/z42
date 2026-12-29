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
fn registry_capacity_excludes_imported_layouts_and_duplicate_names() {
    // Exercise assembly after layout validation, with only the nominal keys
    // needed here. The private layout records must not become TypeDescs.
    let mut layouts = super::super::embedded_unions::Regions::default();
    let mut classes = Vec::new();
    for i in 0..64 {
        classes.push(class(&format!("$embedded.Frame{i}"), None));
        layouts.insert(format!("Frame{i}"), Box::new([]));
    }
    let mut private = declarations(classes.clone());
    build_registry(&mut private, &layouts, None);
    assert_eq!(private.type_registry.capacity(), 0);

    classes.extend((0..64).map(|_| class("Local", None)));
    let mut mixed = declarations(classes);
    build_registry(&mut mixed, &layouts, None);
    let mut local = declarations(vec![class("Local", None)]);
    build_package_type_registry(&mut local).unwrap();
    assert_eq!(mixed.type_registry.len(), 1);
    assert!(mixed.type_registry.contains_key("Local"));
    assert_eq!(mixed.type_registry.capacity(), local.type_registry.capacity());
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

fn method(name: String, is_static: bool) -> crate::metadata::Function {
    crate::metadata::Function::new(crate::zpkg::ir::Function {
        name,
        param_count: 0,
        ret_type: "void".into(),
        param_types: Box::new([]),
        param_names: Box::new([]),
        exec_mode: crate::zpkg::ir::ExecMode::Interp,
        blocks: vec![],
        is_static,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xff,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: vec![],
        frame_meta: Default::default(),
    })
}

#[test]
fn generic_methods_keep_specializations_overloads_and_static_flags() {
    let mut module = declarations(vec![class("Demo.Box<int>", None)]);
    module.functions = [
        ("Demo.Box.Get", false),
        ("Demo.Box<int>.Get", false),
        ("Demo.Box.Get$1$str", false),
        ("Demo.Box.Factory", true),
        ("Demo.Box.Box$1$str", false),
        ("Demo.Box.__static_init__", true),
        ("Demo.Box<int>.Box", false),
        ("Demo.Box.Set", false),
    ]
    .into_iter()
    .map(|(name, flag)| method(name.into(), flag))
    .collect();
    build_package_type_registry(&mut module).unwrap();
    let td = &module.type_registry["Demo.Box<int>"];
    let names: Vec<&str> = td.own_methods().iter().map(Box::as_ref).collect();
    assert_eq!(
        names,
        [
            "Demo.Box<int>.Get",
            "Demo.Box.Get$1$str",
            "Demo.Box.Factory",
            "Demo.Box.Set"
        ]
    );
    assert_eq!(td.own_static_flags(), &[false, false, true, false]);
    assert_eq!(td.own_constructors().len(), 1);
    assert_eq!(td.own_constructors()[0].as_ref(), "Demo.Box<int>.Box");
    assert_eq!(td.vtable.len(), 3);
    assert_eq!(td.vtable[0].1, "Demo.Box<int>.Get");
    assert_eq!(td.vtable_index.get("Get$1$str"), Some(&1));
    assert_eq!(td.vtable_index.get("Set"), Some(&2));
    assert!(!td.vtable_index.contains_key("Factory"));

    // Rebuild without any erased declarations. The specialized body and
    // constructor still belong to the constructed type.
    module
        .functions
        .retain(|f| f.name.starts_with("Demo.Box<int>."));
    build_package_type_registry(&mut module).unwrap();
    let td = &module.type_registry["Demo.Box<int>"];
    assert_eq!(td.own_methods().len(), 1);
    assert_eq!(td.own_static_flags(), &[false]);
    assert_eq!(td.own_constructors()[0].as_ref(), "Demo.Box<int>.Box");
    assert_eq!(td.vtable.len(), 1);
    assert_eq!(td.vtable[0].1, "Demo.Box<int>.Get");
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_generic_methods() {
    use std::hint::black_box;
    use std::time::Instant;
    for (case, generic, own, shared) in [
        ("plain", false, 8, 0),
        ("specialized", true, 8, 0),
        ("shared", true, 0, 8),
        ("mixed", true, 4, 8),
        ("wide", true, 32, 64),
    ] {
        let mut module = declarations(vec![]);
        for i in 0..128 {
            let def = format!("Bench.Box{i}");
            let name = if generic {
                format!("{def}<int>")
            } else {
                def.clone()
            };
            module.classes.push(class(&name, None));
            for (owner, count) in [(&name, own), (&def, shared)] {
                for j in 0..count {
                    module
                        .functions
                        .push(method(format!("{owner}.M{j}"), false));
                }
            }
        }
        build_package_type_registry(&mut module).unwrap();
        assert_eq!(module.type_registry.len(), 128);
        assert!(module
            .type_registry
            .values()
            .all(|td| td.vtable.len() == own.max(shared)));
        let mut samples = [0; 51];
        for t in &mut samples {
            module.type_registry = Default::default();
            let start = Instant::now();
            build_package_type_registry(black_box(&mut module)).unwrap();
            *t = start.elapsed().as_nanos();
            black_box(&module.type_registry);
        }
        samples.sort_unstable();
        println!("generic_methods {case} median_ns={}", samples[25]);
    }
}
