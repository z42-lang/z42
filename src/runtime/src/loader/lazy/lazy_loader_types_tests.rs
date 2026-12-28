//! P1-2 PR 6: the loader publishes its type registry to the VM's `TypeTable` — new
//! descriptors on package load, fixed-up versions after the inheritance fixup.

use super::*;
use crate::metadata::Module;
use crate::zpkg::ir::{ClassDesc, FieldDesc};
use crate::metadata::ids::type_table::TypeTable;

fn class(name: &str, base: Option<&str>, fields: &[&str]) -> ClassDesc {
    ClassDesc {
        static_fields: vec![].into(),
        interfaces: vec![].into(),
        enum_members: vec![].into(),
        iface_methods: vec![].into(),
        struct_layout: None,
        inline_layout: None,
        object_layout: None,
        class_flags: 0,
        visibility: 0,
        class_flags2: 0,
        union_layout: None,
        struct_field_table: Box::new([]),
        iface_slots: Box::new([]),
        name: name.to_owned(),
        base_class: base.map(str::to_owned),
        fields: fields.iter().map(|f| FieldDesc {
            name: (*f).to_owned(), type_tag: "long".to_owned(), attributes: Box::new([]), visibility: 0,
        }).collect(),
        type_params: Box::new([]),
        type_param_constraints: Box::new([]),
        attributes: Box::new([]),
    }
}

fn decoded(module_name: &str, classes: Vec<ClassDesc>) -> crate::loader::package::DecodedProgram {
    let mut module = Module::new(crate::zpkg::image::ModuleData {
        name: module_name.to_owned(),
        string_pool: vec![],
        classes,
        func_index: FxHashMap::default(),
    }, vec![], FxHashMap::default());
    crate::metadata::types::build_type_registry(&mut module);
    crate::loader::package::DecodedProgram {
        module,
        entry_hint: None,
        dependencies: vec![],
        import_namespaces: vec![],
        impl_pairs: vec![],
        package_name: Some(module_name.to_lowercase()),
        package_version: None,
        content_id: None,
    }
}

fn loader_with(table: &Arc<TypeTable>) -> LazyLoader {
    let mut loader = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    loader.set_type_table(Arc::clone(table));
    loader
}

fn slot_is_registry_entry(table: &TypeTable, loader: &LazyLoader, name: &str) -> bool {
    let td = loader.loaded_type(name).expect("registered");
    table.get(td.id).is_some_and(|t| std::ptr::eq(t, Arc::as_ptr(&td)))
}

#[test]
fn package_types_are_published_with_their_ids() {
    let table = Arc::new(TypeTable::default());
    let mut loader = loader_with(&table);
    loader.register_loaded_program(decoded("P1", vec![class("P1.A", None, &["x"]), class("P1.B", Some("P1.A"), &[])]))
        .expect("register p1");
    assert_eq!(table.len(), 2);
    assert!(slot_is_registry_entry(&table, &loader, "P1.A"));
    assert!(slot_is_registry_entry(&table, &loader, "P1.B"));
}

/// A later package with a type of the same name is not registered (the loader keeps the
/// first), so its id stays empty in the table and the first one's slot is untouched.
#[test]
fn a_duplicate_type_name_keeps_the_first_id() {
    let table = Arc::new(TypeTable::default());
    let mut loader = loader_with(&table);
    loader.register_loaded_program(decoded("P1", vec![class("Ns.T", None, &[])])).expect("p1");
    let first = loader.loaded_type("Ns.T").unwrap();
    let dup = decoded("P2", vec![class("Ns.T", None, &["y"])]);
    let dup_id = dup.module.type_registry["Ns.T"].id;
    loader.register_loaded_program(dup).expect("p2");
    assert!(std::ptr::eq(loader.loaded_type("Ns.T").unwrap().as_ref(), first.as_ref()));
    assert!(table.get(dup_id).is_none(), "the losing duplicate is never published");
    assert!(std::ptr::eq(table.get(first.id).unwrap(), Arc::as_ptr(&first)));
    assert_eq!(table.len(), 1);
}

#[test]
fn identical_union_storage_names_require_identical_branch_layouts() {
    use crate::object::STRUCT_REF_GCREF;
    use crate::zpkg::ir::{
        CLASS_FLAG_STRUCT, StructLayoutDesc, UnionLayoutDesc, UnionLayoutEntry, UnionLayoutNode,
    };

    let name = "$union.Demo.Item";
    let make = |offset| {
        let mut desc = class(name, None, &[]);
        desc.class_flags = CLASS_FLAG_STRUCT;
        desc.struct_layout = Some(StructLayoutDesc {
            size: 24,
            ref_offsets: Box::new([8]),
            ref_kinds: Box::new([STRUCT_REF_GCREF]),
        });
        desc.union_layout = Some(Arc::new(UnionLayoutDesc {
            nodes: Box::new([UnionLayoutNode {
                size: 24,
                align: 8,
                tag_bytes: 1,
                reference_count: 1,
                cases: Box::new([
                    Box::new([]) as Box<[UnionLayoutEntry]>,
                    Box::new([UnionLayoutEntry { offset, slot: 0, child: None }]),
                ]),
            }]),
        }));
        decoded("storage", vec![desc]).module.type_registry[name].clone()
    };

    let defining = make(8);
    assert!(super::registry::same_type_shape(&defining, &make(8)));
    assert!(!super::registry::same_type_shape(&defining, &make(16)));
}

/// A subclass loaded before its cross-package base is published own-only; when the base
/// arrives, the fixup replaces it (same id) and the slot follows — ids never move.
#[test]
fn the_fixed_up_version_replaces_the_own_only_one() {
    let table = Arc::new(TypeTable::default());
    let mut loader = loader_with(&table);
    loader.register_loaded_program(decoded("Sub", vec![class("Sub.D", Some("Base.B"), &["own"])]))
        .expect("sub");
    let own_only = loader.loaded_type("Sub.D").unwrap();
    assert_eq!(own_only.fields.len(), 1);
    let id = own_only.id;
    assert!(std::ptr::eq(table.get(id).unwrap(), Arc::as_ptr(&own_only)));

    loader.register_loaded_program(decoded("Base", vec![class("Base.B", None, &["inherited"])]))
        .expect("base");
    let merged = loader.loaded_type("Sub.D").unwrap();
    assert_eq!(merged.id, id, "the fixup keeps the id");
    assert_eq!(merged.fields.len(), 2, "base field merged in");
    assert!(std::ptr::eq(table.get(id).unwrap(), Arc::as_ptr(&merged)), "slot repointed at the merged copy");
    assert_eq!(table.len(), 2);
}

/// A program registered by any path contributes its `impl Trait for Type` pairs. An ad-hoc
/// load (`ModuleLoader.Load`, the REPL) used to skip them, so `GetInterfaces` missed its traits.
#[test]
fn every_registration_path_seeds_impl_pairs() {
    let table = Arc::new(TypeTable::default());
    let mut loader = loader_with(&table);
    let mut program = decoded("P1", vec![class("P1.Greeter", None, &[])]);
    program.impl_pairs = vec![("P1.Greeter".to_owned(), "P1.IGreet".to_owned())];
    loader.register_loaded_program(program).expect("register");
    assert_eq!(loader.impl_traits_for("P1.Greeter"), ["P1.IGreet"]);
}

/// An ad-hoc load that meets a type another module already provides keeps the resident one
/// without recording an ambiguity: redefinition is expected on that path (REPL rounds).
#[test]
fn an_adhoc_load_redefines_types_quietly() {
    let table = Arc::new(TypeTable::default());
    let mut loader = loader_with(&table);
    loader.register_loaded_program(decoded("Round1", vec![class("Repl.A", None, &[])])).expect("round 1");
    let first = loader.loaded_type("Repl.A").expect("registered").id;
    loader.register_loaded_program(decoded(
        "Round2", vec![class("Repl.A", None, &[]), class("Repl.B", None, &[])]),
    ).expect("round 2");
    assert_eq!(loader.loaded_type("Repl.A").expect("registered").id, first, "first-wins");
    assert!(!loader.is_ambiguous_type("Repl.A"), "not an ambiguity on the ad-hoc path");
    assert!(loader.loaded_type("Repl.B").is_some(), "the rest of the module registers");
}

#[test]
fn distinct_packages_can_contribute_types_to_one_namespace() {
    let table = Arc::new(TypeTable::default());
    let mut loader = loader_with(&table);
    for (package, ty) in [("first", "Shared.A"), ("second", "Shared.B"), ("first", "Shared.C")] {
        let mut program = decoded("Shared", vec![class(ty, None, &[])]);
        program.package_name = Some(package.to_owned());
        loader.register_loaded_program(program).expect("register package");
    }
    assert!(slot_is_registry_entry(&table, &loader, "Shared.A"));
    assert!(slot_is_registry_entry(&table, &loader, "Shared.B"));
    assert!(loader.loaded_type("Shared.C").is_none(), "a reload must remain a no-op");
}
