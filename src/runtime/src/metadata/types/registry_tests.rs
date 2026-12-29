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
fn private_base_layout_and_lineage_require_the_same_import_and_arguments() {
    use crate::metadata::private_binding::lineage;
    use crate::metadata::private_imports::{PrivateImports, SharedTarget};
    use crate::object::{identity::AssemblyId, Value};

    let mut base = class("Lib.Base", None);
    base.type_params = Box::new(["T".into()]);
    base.fields = Box::new([crate::zpkg::ir::FieldDesc {
        name: "value".into(),
        type_tag: "int".into(),
        attributes: Box::new([]),
        visibility: 0,
    }]);
    let mut stateful = class("Lib.Stateful", None);
    stateful.type_params = base.type_params.clone();
    stateful.static_fields = base.fields.clone();
    let mut library = declarations(vec![base, stateful, class("Lib.Hidden", None)]);
    build_package_type_registry(&mut library).unwrap();
    let target = SharedTarget { assembly: AssemblyId(1), module: Arc::new(library) };
    let mut imports = PrivateImports::default();
    imports.bind("lib.zpkg".into(), target.clone(), Value::Null);
    imports.fixture_symbol("lib.zpkg", "Lib.Base");
    imports.fixture_symbol("lib.zpkg", "Lib.Stateful");

    let mut caller = declarations(vec![
        class("Good", Some("Lib.Base<int>")),
        class("Local", Some("Lib.Base<bool>")),
        class("Lib.Base<bool>", None),
        class("Stateful", Some("Lib.Stateful<int>")),
        class("Open", Some("Lib.Base")),
        class("WrongArity", Some("Lib.Base<int,bool>")),
        class("NonScalar", Some("Lib.Base<Lib.Hidden>")),
        class("Unlisted", Some("Lib.Hidden")),
    ]);
    build_package_type_registry(&mut caller).unwrap();
    assert!(caller.type_registry["Good"].base_unmerged());
    link_private_bases(&mut caller, &imports).unwrap();
    caller.prepare_private_statics(AssemblyId(2));
    caller.private.as_mut().unwrap().imports = imports;

    assert!(!caller.type_registry.contains_key("Lib.Base"));
    let good = &caller.type_registry["Good"];
    assert!(!good.base_unmerged());
    assert_eq!(good.fields[0].name.as_ref(), "value");
    let parent = lineage(&caller, good).nth(1).unwrap();
    assert!(std::ptr::eq(parent.td, target.module.type_registry["Lib.Base"].as_ref()));
    assert_eq!(parent.substitute("T"), "int");

    let local = &caller.type_registry["Local"];
    assert!(!local.base_unmerged());
    assert!(local.fields.is_empty());
    let parent = lineage(&caller, local).nth(1).unwrap();
    assert!(std::ptr::eq(parent.td, caller.type_registry["Lib.Base<bool>"].as_ref()));
    assert!(parent.import.is_none());

    for name in ["Open", "WrongArity", "NonScalar", "Stateful", "Unlisted"] {
        let child = &caller.type_registry[name];
        assert!(child.base_unmerged(), "{name}");
        assert!(child.fields.is_empty(), "{name}");
        assert_eq!(lineage(&caller, child).count(), 1, "{name}");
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

fn indexed_members(module: &Module) -> FxHashMap<&str, Vec<usize>> {
    functions_by_owner(module.classes.iter().map(|c| c.name.as_str()), &module.functions)
}

#[test]
fn functionless_module_registers_base_fields_before_derived_types() {
    let mut module = type_chains(12, 4, true);
    assert_eq!(indexed_members(&module).capacity(), 0);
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
fn nested_constructors_stay_separate_from_ordered_methods() {
    let mut module = declarations(vec![class("Demo.Outer+Inner", None)]);
    module.functions = [
        ("Inner$1$str", false),
        ("Create", true),
        ("Inner", false),
        ("__helper", false),
        ("Inner$1$str", false),
        ("Read", false),
        ("Inner$1$int", true),
        ("Reset", true),
    ]
    .into_iter()
    .map(|(name, flag)| method(format!("Demo.Outer+Inner.{name}"), flag))
    .collect();
    build_package_type_registry(&mut module).unwrap();
    let td = &module.type_registry["Demo.Outer+Inner"];
    assert_eq!(
        td.own_constructors().iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["Demo.Outer+Inner.Inner", "Demo.Outer+Inner.Inner$1$str"]
    );
    assert_eq!(
        td.own_methods().iter().map(Box::as_ref).collect::<Vec<_>>(),
        ["Demo.Outer+Inner.Create", "Demo.Outer+Inner.Read", "Demo.Outer+Inner.Reset"]
    );
    assert_eq!(td.own_static_flags(), &[true, false, true]);
    assert_eq!(td.vtable.len(), 1);
    assert_eq!(td.vtable[0].1, "Demo.Outer+Inner.Read");
}

#[test]
fn shared_methods_without_specializations_exclude_definition_constructors() {
    let mut module = declarations(vec![class("Demo.Box<int>", None)]);
    module.functions = [
        ("Box$1$str", false),
        ("Factory", true),
        ("__static_init__", true),
        ("Read", false),
    ]
    .into_iter()
    .map(|(name, flag)| method(format!("Demo.Box.{name}"), flag))
    .collect();
    build_package_type_registry(&mut module).unwrap();
    let td = &module.type_registry["Demo.Box<int>"];
    assert!(td.own_constructors().is_empty());
    assert_eq!(td.own_static_flags(), &[true, false]);
    assert_eq!(td.own_methods()[0].as_ref(), "Demo.Box.Factory");
    assert_eq!(td.vtable.len(), 1);
    assert_eq!(td.vtable[0].1, "Demo.Box.Read");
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

#[test]
fn owner_prefix_can_start_scanning_inside_an_unrelated_utf8_name() {
    let mut module = declarations(vec![class("Ab<int>", None), class("示例.类", None)]);
    module.functions = ["X", "示例.类.读取", "Ab.Run", "Ab<int>.Run", "示例.类型.读取"]
        .into_iter()
        .map(|name| method(name.into(), false))
        .collect();
    let owners = indexed_members(&module);
    assert_eq!(owners["示例.类"], [1]);
    assert_eq!(owners["Ab"], [2]);
    assert_eq!(owners["Ab<int>"], [3]);
}

#[test]
fn owner_index_keeps_all_prefixes_and_declaration_order() {
    let mut module = declarations(vec![
        class("A.B", None),
        class("A.B.C<int>", None),
        class("A.B.C<int>", None),
        class("A.B.C<long>", None),
    ]);
    module.functions = [
        "A.B.C.First", "A.B.C<int>.Second", "A.B.C.More.Third",
        "A.Beta.Other", "A.B.C<long>.Fourth", "A.B.C.First",
    ].into_iter().map(|name| method(name.into(), false)).collect();
    let owners = indexed_members(&module);
    assert_eq!(owners.len(), 4);
    assert_eq!(owners["A.B"], [0, 1, 2, 4, 5]);
    assert_eq!(owners["A.B.C"], [0, 2, 5]);
    assert_eq!(owners["A.B.C<int>"], [1]);
    assert_eq!(owners["A.B.C<long>"], [4]);
    module.classes.clear();
    assert_eq!(indexed_members(&module).capacity(), 0);
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_owner_index() {
    use std::hint::black_box;
    use std::time::Instant;
    for (label, count, active, methods) in [
        ("free", 0, 0, 0), ("small", 8, 8, 2), ("sparse", 1024, 8, 2),
        ("one", 1, 1, 2), ("four", 4, 4, 2), ("six", 6, 6, 2), ("ten", 10, 10, 2),
        ("dozen", 12, 12, 2), ("sixteen", 16, 16, 2), ("medium", 32, 32, 2), ("many", 64, 64, 2),
        ("dense", 1024, 1024, 2), ("deep", 128, 128, 8), ("long", 128, 128, 8),
    ] {
        let mut module = declarations(vec![]);
        let ns = if label == "deep" { "One.Two.Three.Four.Five" } else { "Bench" };
        for i in 0..count {
            let name = format!("{ns}.Type{i}");
            module.classes.push(class(&name, None));
            if i < active {
                for j in 0..methods {
                    let suffix = if label == "long" { "$1$Other.Long.Namespace.Inner.Box<Other.Arg>" } else { "" };
                    module.functions.push(method(format!("{name}.M{j}{suffix}"), false));
                }
            }
        }
        if active == 0 || active < count {
            for i in 0..1024 {
                module.functions.push(method(format!("Other.Lib.Function{i}"), true));
            }
        }
        build_package_type_registry(&mut module).unwrap();
        assert_eq!(module.type_registry.len(), count);
        assert_eq!(module.type_registry.values().map(|t| t.vtable.len()).sum::<usize>(), active * methods);
        let mut samples = [0; 101];
        for t in &mut samples {
            module.type_registry = Default::default();
            let start = Instant::now();
            build_package_type_registry(black_box(&mut module)).unwrap();
            *t = start.elapsed().as_nanos();
            black_box(&module.type_registry);
        }
        samples.sort_unstable();
        println!("owner {label} ns={}", samples[50]);

        // Rebuild outside the timed region. Count live Vec backing storage,
        // excluding table buckets, allocator overhead and transient reallocations.
        let owners = indexed_members(&module);
        let used: usize = owners.values().map(Vec::len).sum();
        let capacity: usize = owners.values().map(Vec::capacity).sum();
        let buffers = owners.values().filter(|v| v.capacity() != 0).count();
        assert_eq!(used, active * methods);
        assert_eq!(buffers, active);
        let bytes = capacity * std::mem::size_of::<usize>();
        println!(
            "owner_storage {label} types={count} buffers={buffers} indices={used} capacity={capacity} bytes={bytes}"
        );
    }
}
