//! P1-2 PR 6: type tests (`is` / `as` / typed `catch`) are cached by `(receiver TypeId,
//! target key)` — never by descriptor or string address — and that holds for lazily
//! loaded and generic-instantiation types too.

use super::*;
use crate::metadata::Module;
use crate::zpkg::ir::ClassDesc;
use crate::object::tokens::{TypeId, TypeKeyCell};
use std::sync::Arc;

fn class(name: &str, base: Option<&str>, interfaces: &[&str]) -> ClassDesc {
    ClassDesc {
        static_fields: vec![].into(),
        interfaces: interfaces.iter().map(|s| s.to_string()).collect(),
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
        fields: Box::new([]),
        type_params: Box::new([]),
        type_param_constraints: Box::new([]),
        attributes: Box::new([]),
    }
}

/// A module whose `type_registry` is built the way the loader builds it (global TypeIds).
fn module(name: &str, classes: Vec<ClassDesc>) -> Module {
    let mut m = Module::new(crate::zpkg::image::ModuleData {
        name: name.to_owned(),
        string_pool: vec![],
        classes,
        func_index: rustc_hash::FxHashMap::default(),
    }, vec![], rustc_hash::FxHashMap::default());
    crate::metadata::types::build_type_registry(&mut m);
    m
}

#[test]
fn fallback_preserves_the_direct_parent_like_the_registry() {
    let mut entry = module("Entry", vec![
        class("Root", None, &[]),
        class("Middle", Some("Root"), &[]),
        class("Leaf", Some("Middle"), &["ILeaf"]),
    ]);
    let registered = entry.type_registry.remove("Leaf").unwrap();
    assert_eq!(registered.base_name.as_deref(), Some("Middle"));
    let fallback = make_fallback_type_desc(&entry, "Leaf");
    let ctx = VmContext::with_module(entry);
    assert!(isa(&ctx, &fallback, "Middle", &TypeKeyCell::new()));
    assert!(isa(&ctx, &fallback, "Root", &TypeKeyCell::new()));
    assert!(isa(&ctx, &fallback, "ILeaf", &TypeKeyCell::new()));
    assert!(!isa(&ctx, &fallback, "Other", &TypeKeyCell::new()));
    assert!(ctx.type_queries().subclass_memo_is_empty());
    assert_eq!(fallback.base_name, registered.base_name);
}

#[test]
fn entry_fallback_keeps_its_ancestry_after_a_same_name_registration() {
    let mut entry = module("Entry", vec![
        class("Root", None, &[]),
        class("Middle", Some("Root"), &[]),
        class("Leaf", Some("Middle"), &["ILeaf"]),
    ]);
    entry.type_registry.remove("Leaf");
    let ctx = VmContext::with_module(entry);
    ctx.loader().install_lazy_loader(None, 0);
    let entry = ctx.module().unwrap();
    let fallback = crate::exec::ops::obj_new::resolve_class(&ctx, entry, "Leaf", None).unwrap();
    assert!(fallback.id.is_resolved());
    assert!(isa(&ctx, &fallback, "Middle", &TypeKeyCell::new()));
    load_lazily(&ctx, module("Later", vec![class("Leaf", None, &["ILater"])]));
    let later = lazy(&ctx, "Leaf");
    assert_ne!(fallback.id, later.id);
    assert!(isa(&ctx, &fallback, "Root", &TypeKeyCell::new()));
    assert!(isa(&ctx, &fallback, "ILeaf", &TypeKeyCell::new()));
    assert!(!isa(&ctx, &fallback, "ILater", &TypeKeyCell::new()));
    assert!(isa(&ctx, &later, "ILater", &TypeKeyCell::new()));
    assert!(!isa(&ctx, &later, "Middle", &TypeKeyCell::new()));
}

#[test]
fn fallback_stops_at_repeated_declarations() {
    let entry = module("Entry", vec![
        class("Self", Some("Self"), &[]),
        class("Leaf", Some("A"), &[]),
        class("A", Some("B"), &[]),
        class("B", Some("A"), &[]),
    ]);
    let ctx = VmContext::with_module(entry);
    for name in ["Self", "Leaf"] {
        let fallback = make_fallback_type_desc(ctx.module().unwrap(), name);
        assert!(!isa(&ctx, &fallback, "Missing", &TypeKeyCell::new()));
    }
}

/// Register `pkg`'s types with the context's lazy loader, as a package load does.
fn load_lazily(ctx: &VmContext, pkg: Module) {
    let mut state = ctx.core().loader().lazy_loader.write();
    let loader = state.as_mut().expect("loader installed");
    for (name, td) in pkg.type_registry {
        loader.insert_type(name, td);
    }
    loader.publish_types();
}

/// Entry `App.Thing : Pkg.Base`; lazily loaded `Pkg.Base : IShape`, `Pkg.Leaf : Pkg.Base`,
/// and the instantiation `Pkg.Box<int>`.
fn setup() -> std::pin::Pin<Box<VmContext>> {
    let ctx = VmContext::with_module(module("App", vec![class("App.Thing", Some("Pkg.Base"), &[])]));
    ctx.loader().install_lazy_loader(None, 0);
    load_lazily(&ctx, module("Pkg", vec![
        class("Pkg.IShape", None, &[]),
        class("Pkg.Base", None, &["Pkg.IShape"]),
        class("Pkg.Leaf", Some("Pkg.Base"), &[]),
        class("Pkg.Box<int>", None, &[]),
    ]));
    ctx
}

fn lazy(ctx: &VmContext, name: &str) -> Arc<TypeDesc> {
    ctx.loader().try_lookup_type(name).unwrap_or_else(|| panic!("{name} registered"))
}

fn isa(ctx: &VmContext, td: &TypeDesc, target: &str, key: &TypeKeyCell) -> bool {
    let entry = Arc::clone(ctx.module().unwrap());
    isa_td(ctx, &entry.type_registry, td, target, key)
}

#[test]
fn lazy_types_are_registered_in_the_type_table() {
    let ctx = setup();
    for n in ["Pkg.IShape", "Pkg.Base", "Pkg.Leaf", "Pkg.Box<int>"] {
        let td = lazy(&ctx, n);
        assert!(td.id.is_resolved());
        assert!(std::ptr::eq(ctx.types().get(td.id).unwrap(), Arc::as_ptr(&td)), "{n}");
    }
    let thing = Arc::clone(&ctx.module().unwrap().type_registry["App.Thing"]);
    assert!(std::ptr::eq(ctx.types().get(thing.id).unwrap(), Arc::as_ptr(&thing)));
}

/// The key is the target's TypeId when it names a registered type; the verdict lands in
/// `isa_cache` under `(receiver id, key)`.
#[test]
fn lazy_receiver_and_target_are_keyed_by_type_id() {
    let ctx = setup();
    let leaf = lazy(&ctx, "Pkg.Leaf");
    let base = lazy(&ctx, "Pkg.Base");
    let key = TypeKeyCell::new();
    assert!(isa(&ctx, &leaf, "Pkg.Base", &key));
    assert_eq!(key.get(), Some(base.id.0), "registered target ⇒ its TypeId");
    assert_eq!(ctx.type_queries().isa_get(leaf.id.0, base.id.0), Some(true));
    // Interface reached through the base, and a miss.
    assert!(isa(&ctx, &leaf, "Pkg.IShape", &TypeKeyCell::new()));
    let thing_key = TypeKeyCell::new();
    assert!(!isa(&ctx, &leaf, "App.Thing", &thing_key));
    let thing_id = ctx.module().unwrap().type_registry["App.Thing"].id.0;
    assert_eq!(ctx.type_queries().isa_get(leaf.id.0, thing_id), Some(false));
    // An entry-module receiver whose base lives in the lazy package.
    let thing = Arc::clone(&ctx.module().unwrap().type_registry["App.Thing"]);
    assert!(isa(&ctx, &thing, "Pkg.IShape", &TypeKeyCell::new()));
}

/// A hit is answered from the cache by ids alone: a key cell already resolved for one
/// target name is never re-resolved.
#[test]
fn a_resolved_key_is_reused_without_looking_up_the_name() {
    let ctx = setup();
    let leaf = lazy(&ctx, "Pkg.Leaf");
    let key = TypeKeyCell::new();
    assert!(isa(&ctx, &leaf, "Pkg.Base", &key));
    let k = key.get().unwrap();
    assert!(isa(&ctx, &leaf, "Pkg.Base", &key));
    assert_eq!(key.get(), Some(k));
}

/// Generic instantiations: the erased name and the arity-mangled spelling name no
/// registered type, so they get reserved keys; another instantiation does not match.
#[test]
fn generic_instantiation_tests_use_reserved_keys_for_erased_names() {
    let ctx = setup();
    let boxed = lazy(&ctx, "Pkg.Box<int>");
    let erased = TypeKeyCell::new();
    assert!(isa(&ctx, &boxed, "Pkg.Box", &erased));
    let k = erased.get().unwrap();
    assert!(ctx.types().get(TypeId(k)).is_none(), "reserved for the name, not a descriptor");
    assert_eq!(ctx.type_queries().isa_get(boxed.id.0, k), Some(true));
    assert!(isa(&ctx, &boxed, "Pkg.Box$1", &TypeKeyCell::new()));
    assert!(!isa(&ctx, &boxed, "Pkg.Box<string>", &TypeKeyCell::new()));
    assert!(isa(&ctx, &boxed, "Pkg.Box<int>", &TypeKeyCell::new()));
}

/// A target that is not registered yet gets a reserved key; once its package loads, the
/// key still denotes the same name and the verdict is unchanged (keys and ids are stable
/// across lazy loads).
#[test]
fn keys_and_ids_are_stable_across_later_lazy_loads() {
    let ctx = setup();
    let leaf = lazy(&ctx, "Pkg.Leaf");
    let early = TypeKeyCell::new();
    assert!(!isa(&ctx, &leaf, "Late.Other", &early));
    let reserved = early.get().unwrap();

    load_lazily(&ctx, module("Late", vec![class("Late.Other", None, &[])]));
    let other = lazy(&ctx, "Late.Other");
    assert_ne!(other.id.0, reserved, "the reservation is not the type's id");
    assert_eq!(lazy(&ctx, "Pkg.Leaf").id, leaf.id, "earlier ids unchanged");
    assert!(std::ptr::eq(ctx.types().get(leaf.id).unwrap(), Arc::as_ptr(&leaf)));
    // Old reserved key and the new TypeId key both answer for the same name.
    assert!(!isa(&ctx, &leaf, "Late.Other", &early));
    let fresh = TypeKeyCell::new();
    assert!(isa(&ctx, &other, "Late.Other", &fresh));
    assert_eq!(fresh.get(), Some(other.id.0));
}

/// Name-only callers (reflection) share the same id-keyed memo.
#[test]
fn name_only_entry_memoises_by_ids() {
    let ctx = setup();
    let entry = Arc::clone(ctx.module().unwrap());
    assert!(is_subclass_or_eq_td(&ctx, &entry.type_registry, "Pkg.Leaf", "Pkg.IShape"));
    assert!(!is_subclass_or_eq_td(&ctx, &entry.type_registry, "Pkg.IShape", "Pkg.Leaf"));
    assert!(!is_subclass_or_eq_td(&ctx, &entry.type_registry, "No.Such", "Pkg.Leaf"));
    let leaf = lazy(&ctx, "Pkg.Leaf");
    let shape = lazy(&ctx, "Pkg.IShape");
    assert_eq!(ctx.type_queries().subclass_memo_get(leaf.id.0, shape.id.0), Some(true));
}

/// Descriptors without an id (transient fallbacks) are answered by the walk, never cached.
#[test]
fn id_less_descriptors_are_answered_but_not_cached() {
    let ctx = setup();
    let entry = Arc::clone(ctx.module().unwrap());
    let fallback = make_fallback_type_desc(&entry, "Local");
    assert!(!fallback.id.is_resolved());
    let key = TypeKeyCell::new();
    assert!(isa(&ctx, &fallback, "Local", &key));
    assert!(!isa(&ctx, &fallback, "Pkg.Base", &key));
    assert_eq!(key.get(), None, "no key resolved for an uncached test");
    assert!(ctx.type_queries().subclass_memo_is_empty());
}

/// Explicit module (re)load clears every front cache; ids stay.
#[test]
fn explicit_reload_clears_the_caches() {
    let ctx = setup();
    let leaf = lazy(&ctx, "Pkg.Leaf");
    let base = lazy(&ctx, "Pkg.Base");
    let key = TypeKeyCell::new();
    assert!(isa(&ctx, &leaf, "Pkg.Base", &key));
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let entry = Arc::clone(ctx.module().unwrap());
    let inst = crate::object::TypeArgs::intern(&args(&["App.Entry"]));
    assert!(isa_object(&ctx, &entry.type_registry, &base, inst, "Pkg.Base<App.Entry>", &TypeKeyCell::new()));
    assert!(ctx.type_queries().inst_isa_memo_len() > 0);
    let _ = ctx.loader().load_module_bytes_into_vm(&[]); // fails to parse, still clears first
    assert_eq!(ctx.type_queries().isa_get(leaf.id.0, key.get().unwrap()), None);
    assert!(ctx.type_queries().subclass_memo_is_empty());
    assert!(ctx.type_queries().inst_isa_memo_len() == 0);
    assert!(ctx.type_queries().type_param_elem_memo_len() == 0);
    assert!(ctx.type_queries().array_elem_memo_len() == 0);
}

/// An imported generic instantiated in another package carries the **definition's** descriptor
/// plus per-instance type arguments; `is Def<args>` reads those arguments. An argument that is
/// still a type parameter (`T`, recorded by `new List<T>()` in a generic body) cannot be decided
/// and matches. A test with concrete arguments is memoised by (definition, arguments, target);
/// one with an open argument is answered every time.
#[test]
fn erased_generic_instance_compares_its_own_type_args() {
    let ctx = setup();
    let entry = Arc::clone(ctx.module().unwrap());
    let base = lazy(&ctx, "Pkg.Base");
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let test = |inst: &[String], target: &str| {
        isa_object(&ctx, &entry.type_registry, &base, crate::object::TypeArgs::intern(inst), target, &TypeKeyCell::new())
    };
    let memo = |ctx: &VmContext| ctx.type_queries().inst_isa_memo_len();
    assert!(test(&args(&["App.Entry"]), "Pkg.Base<App.Entry>"));
    assert!(!test(&args(&["App.Entry"]), "Pkg.Base<int>"));
    assert!(!test(&args(&["App.Entry"]), "Pkg.Base<App.Entry,int>"));
    assert_eq!(memo(&ctx), 3, "one entry per (definition, arguments, target)");
    assert!(test(&args(&["string", "Pkg.Box<int>"]), "Pkg.Base<string,Pkg.Box<int>>"));
    assert!(!test(&args(&["string", "Pkg.Box<int>"]), "Pkg.Base<string,Pkg.Box<long>>"));
    assert!(test(&args(&["T"]), "Pkg.Base<App.Entry>"), "open argument ⇒ erased answer");
    assert_eq!(memo(&ctx), 5, "an open argument is never memoised");
    // Not an instantiation of the receiver's definition ⇒ the ordinary descriptor test.
    assert!(test(&args(&["App.Entry"]), "Pkg.Base"));
    assert!(test(&args(&["App.Entry"]), "Pkg.IShape"));
    assert!(!test(&args(&["App.Entry"]), "Pkg.Leaf"));
}

/// Two descriptors name the same type when their ids say so; without ids the names decide.
#[test]
fn same_type_compares_ids_and_falls_back_to_names() {
    let ctx = setup();
    let base = lazy(&ctx, "Pkg.Base");
    assert!(base.same_type(&lazy(&ctx, "Pkg.Base")));
    assert!(!base.same_type(&lazy(&ctx, "Pkg.Leaf")));
    let entry = Arc::clone(ctx.module().unwrap());
    let fallback = make_fallback_type_desc(&entry, "Local");
    assert!(fallback.same_type(&make_fallback_type_desc(&entry, "Local")), "id-less: by name");
    assert!(!fallback.same_type(&base));
    assert!(!base.same_type(&fallback));
}

/// `new T[n]` on a receiver: the bound element is memoised per (receiver type, arguments,
/// owner, index) for concrete arguments, and an explicit reload clears the memo.
#[test]
fn class_level_array_element_is_memoised_per_receiver() {
    use crate::exec::ops::object::array::class_type_param_array_args;
    let ctx = setup();
    let base = lazy(&ctx, "Pkg.Base");
    let owner = |args: &[&str], index: usize, owner: &str| {
        let args = crate::object::TypeArgs::intern(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let object = ctx.heap().alloc_instance(Arc::clone(&base), args);
        class_type_param_array_args(&ctx, Some(&object), index, Some(owner))
    };
    let memo = |ctx: &VmContext| ctx.type_queries().type_param_elem_memo_len();
    let int = owner(&["int"], 0, "Pkg.Base");
    assert_eq!(int.1, Some(crate::object::ElemType::intern("int")));
    assert!(int.0.is_some(), "a primitive argument packs");
    assert_eq!(memo(&ctx), 1);
    assert_eq!(owner(&["int"], 0, "Pkg.Base"), int, "second time: from the memo");
    assert_eq!(memo(&ctx), 1);
    assert_eq!(owner(&["int"], 1, "Pkg.Base"), (None, None), "index past the arguments");
    assert_eq!(owner(&["App.Entry"], 0, "Pkg.Base").1, Some(crate::object::ElemType::intern("App.Entry")));
    // Another owner names another parameter: resolved through the base chain, not the memo entry.
    assert_eq!(owner(&["int"], 0, "Pkg.Other"), (None, None));
    assert_eq!(memo(&ctx), 4);
    let _ = ctx.loader().load_module_bytes_into_vm(&[]); // fails to parse, still clears first
    assert_eq!(memo(&ctx), 0);
}

/// `new T[n]`'s element name with a class-level marker is bound per receiver and memoised by
/// (element, receiver type, receiver arguments); a method-level marker is bound every time.
#[test]
fn element_names_with_class_markers_are_memoised_per_receiver() {
    use crate::exec::ops::object::array::array_elem_for_activation;
    let ctx = setup();
    let base = lazy(&ctx, "Pkg.Base");
    let args = |a: &[&str]| crate::object::TypeArgs::intern(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    let object = |a: &[&str]| ctx.heap().alloc_instance(Arc::clone(&base), args(a));
    let element = crate::object::ElemType::intern("$cta:0@Pkg.Base[]");
    let memo = |ctx: &VmContext| ctx.type_queries().array_elem_memo_len();
    let int = object(&["int"]);
    assert_eq!(array_elem_for_activation(&ctx, element, &[], || Some(&int)), crate::object::ElemType::intern("int[]"));
    assert_eq!(memo(&ctx), 1);
    let entry = object(&["App.Entry"]);
    assert_eq!(array_elem_for_activation(&ctx, element, &[], || Some(&entry)), crate::object::ElemType::intern("App.Entry[]"));
    assert_eq!(memo(&ctx), 2, "one entry per receiver arguments");
    let method = crate::object::ElemType::intern("$mta:0[]");
    let mta = [std::sync::Arc::from("string")];
    assert_eq!(array_elem_for_activation(&ctx, method, &mta, || Some(&int)), crate::object::ElemType::intern("string[]"));
    assert_eq!(memo(&ctx), 2, "a method-level marker is never memoised");
    let _ = ctx.loader().load_module_bytes_into_vm(&[]); // fails to parse, still clears first
    assert_eq!(memo(&ctx), 0);
}

/// A descriptor that records a base / interface erased (non-generic class implementing
/// `IShape<int>` lists `Pkg.IShape`) cannot tell instantiations apart: an instantiated target
/// of it matches, as the erased test does. Instantiation descriptors still compare exactly.
#[test]
fn erased_descriptor_entries_match_instantiated_targets() {
    let ctx = setup();
    let leaf = lazy(&ctx, "Pkg.Leaf");
    assert!(isa(&ctx, &leaf, "Pkg.IShape<int>", &TypeKeyCell::new()));
    assert!(isa(&ctx, &leaf, "Pkg.Base<int>", &TypeKeyCell::new()));
    let boxed = lazy(&ctx, "Pkg.Box<int>");
    assert!(!isa(&ctx, &boxed, "Pkg.Box<string>", &TypeKeyCell::new()));
}

/// A constructed name no package declares a descriptor for (an imported generic instantiated
/// elsewhere — `Type.IsAssignableFrom` on `typeof(List<int>)`) is tested as an instance of the
/// definition carrying those arguments would be: arguments compare exactly, the definition's
/// own bases / interfaces still apply.
#[test]
fn name_test_on_an_undeclared_instantiation_reads_its_arguments() {
    let ctx = setup();
    let pkg = module("Pkg2", vec![class("Pkg.List", Some("Pkg.Base"), &[])]);
    load_lazily(&ctx, pkg);
    let entry = Arc::clone(ctx.module().unwrap());
    let reg = &entry.type_registry;
    assert!(is_subclass_or_eq_td(&ctx, reg, "Pkg.List<int>", "Pkg.List<int>"));
    assert!(!is_subclass_or_eq_td(&ctx, reg, "Pkg.List<int>", "Pkg.List<string>"));
    assert!(is_subclass_or_eq_td(&ctx, reg, "Pkg.List<int>", "Pkg.List"));
    assert!(is_subclass_or_eq_td(&ctx, reg, "Pkg.List<int>", "Pkg.Base"));
    assert!(is_subclass_or_eq_td(&ctx, reg, "Pkg.List<int>", "Pkg.IShape"));
    assert!(!is_subclass_or_eq_td(&ctx, reg, "Pkg.List<int>", "App.Thing"));
    // A declared instantiation keeps answering from its own descriptor.
    assert!(is_subclass_or_eq_td(&ctx, reg, "Pkg.Box<int>", "Pkg.Box"));
    assert!(!is_subclass_or_eq_td(&ctx, reg, "Pkg.Box<int>", "Pkg.Box<string>"));
    // Neither declared nor constructed: unknown.
    assert!(!is_subclass_or_eq_td(&ctx, reg, "Pkg.Nope", "Pkg.Base"));
}

#[test]
fn bound_parameter_extra_matches() {
    let ctx = VmContext::new();
    let registry = rustc_hash::FxHashMap::default();
    // Written and bound targets both check the element type.
    assert!(array_isa("int", "Std.Array"));
    assert!(!array_isa("int", "string[]"));
    // A bound parameter does not bypass the ordinary array check.
    let arr = crate::object::ArrayObject::alloc_typed_filled(ctx.heap(),
        crate::object::ElemType::intern("int"), 1, Value::I64(0));
    assert!(!bound_param_extra_isa(&ctx, &registry, &arr, "string[]"));
    assert!(!bound_param_extra_isa(&ctx, &registry, &arr, "Demo.Entry"));
    // An integer is no extra match for a non-enum (here: unknown) type.
    assert!(!bound_param_extra_isa(&ctx, &registry, &Value::I64(1), "Demo.Plat"));
}

#[test]
fn unboxed_struct_matches_object_and_misses_a_stale_slot() {
    let ctx = VmContext::new();
    let registry = rustc_hash::FxHashMap::default();
    assert!(struct_ref_isa(&ctx, &registry, 0, 1, "Std.Object"));
    // No such arena slot: no type to compare — not an instance.
    assert!(!struct_ref_isa(&ctx, &registry, 0, 1, "Demo.Pt"));
}

#[test]
fn callable_matches_a_bound_parameter_unless_it_is_a_known_non_delegate() {
    // `callable_isa` is the callable arm of `bound_param_extra_isa`.
    let ctx = VmContext::new();
    let registry = rustc_hash::FxHashMap::default();
    assert!(callable_isa(&ctx, &registry, "Action<Int32>"));       // delegate types are not decidable
    assert!(callable_isa(&ctx, &registry, "Std.Object"));
    assert!(!callable_isa(&ctx, &registry, "int"));
    assert!(!callable_isa(&ctx, &registry, "Std.Int32"));
    assert!(!callable_isa(&ctx, &registry, "Std.String"));
    assert!(!callable_isa(&ctx, &registry, "string[]"));
}

#[test]
fn arrays_test_by_element_type_and_are_invariant() {
    // Array / Object roots.
    for root in ["Std.Array", "Std.Object", "Array", "Object"] {
        assert!(array_isa("int", root));
    }
    // Same element ⇒ is-a; different element ⇒ not (no covariance).
    assert!(array_isa("int", "int[]"));
    assert!(!array_isa("int", "long[]"));
    assert!(!array_isa("Demo.Dog", "Demo.Animal[]"));
    assert!(!array_isa("Demo.Dog", "object[]"));
    assert!(!array_isa("int", "Demo.Box"));
    // Constructed generic elements compare their arguments; nested arrays recurse.
    assert!(array_isa("Demo.Box<int>", "Demo.Box<int>[]"));
    assert!(!array_isa("Demo.Box<int>", "Demo.Box<string>[]"));
    assert!(array_isa("int[]", "int[][]"));
    assert!(!array_isa("int[]", "long[][]"));
    // Undecidable elements: an unsubstituted type parameter (whole or as an argument) and an
    // element-less runtime array match any element type.
    assert!(array_isa("T", "Demo.Box<int>[]"));
    assert!(array_isa("Demo.Box<T>", "Demo.Box<int>[]"));
    assert!(!array_isa("Demo.Box<T>", "Demo.Pair<int>[]"));
    assert!(array_isa("", "string[]"));
    assert!(!array_isa("", "Demo.Box"));
}

use crate::metadata::dispatch::ctor::make_fallback_type_desc;

#[test]
fn substituted_value_tests_leave_the_instruction_key_available_for_the_declared_target() {
    let ctx = setup();
    let module = ctx.module().unwrap();
    let leaf = lazy(&ctx, "Pkg.Leaf");
    let value = ctx.heap().alloc_instance(leaf, crate::object::TypeArgs::empty());
    let site = TypeKeyCell::new();
    let unused_frame = || panic!("reference casts do not allocate frame storage");

    assert!(is_instance(&ctx, module, &value, "T", &site, Some("Pkg.Base")));
    assert!(matches!(as_cast(&ctx, module, value.clone(), "T", &site, Some("App.Thing"), unused_frame).unwrap(), Value::Null));
    assert_eq!(site.get(), None);
    assert!(matches!(as_cast(&ctx, module, value, "Pkg.Base", &site, None, unused_frame).unwrap(), Value::Object(_)));
    assert_eq!(site.get(), Some(lazy(&ctx, "Pkg.Base").id.0));
}

#[test]
fn null_casts_do_not_need_frame_storage_and_struct_view_copy_errors_reach_the_adapter() {
    let ctx = setup();
    let module = ctx.module().unwrap();
    let key = TypeKeyCell::new();
    assert!(!is_instance(&ctx, module, &Value::Null, "Std.Object", &key, None));
    assert!(matches!(as_cast(&ctx, module, Value::Null, "Std.Object", &key, None,
        || panic!("null casts do not allocate frame storage")).unwrap(), Value::Null));
    let missing = Value::StructRefHeap { idx: 0, frame_id: 1 };
    assert!(as_cast(&ctx, module, missing, "App.Thing", &key, None, || 2).is_err());
}

#[test]
fn target_binding_skips_static_receivers_and_rebinds_generic_sites() {
    let ctx = setup();
    let concrete = TypeKeyCell::new();
    assert!(bind_target(&ctx, "Pkg.Leaf", &concrete, &[], || panic!("static receiver read")).is_none());
    let generic = TypeKeyCell::new();
    for (argument, expected) in [("int", "Std.Int32"), ("string", "Std.String")] {
        let args = [std::sync::Arc::from(argument)];
        let target = bind_target(&ctx, "$mta:0", &generic, &args, || None);
        assert_eq!(target.as_deref(), Some(expected));
        assert_eq!(generic.get(), None);
    }
}

#[test]
fn checked_struct_cast_uses_the_same_closed_target_as_is() {
    let ctx = setup();
    let module = ctx.module().unwrap();
    let slot = super::super::structs::struct_alloc_val(&ctx, 7, "Pkg.Box<int>", 8);
    let key = TypeKeyCell::new();
    for (target, matches) in [("Pkg.Box<string>", false), ("Pkg.Box<int>", true), ("Pkg.Leaf", false)] {
        assert_eq!(is_instance(&ctx, module, &slot, "$mta:0", &key, Some(target)), matches);
        let value = as_cast(&ctx, module, slot, "$mta:0", &key, Some(target),
            || panic!("local slot should not need a new frame")).unwrap();
        if matches {
            let Value::StructRef { idx, frame_id } = slot else { panic!() };
            assert!(matches!(value, Value::StructRef { idx: i, frame_id: f } if (i, f) == (idx, frame_id)));
        } else {
            assert_eq!(value, Value::Null);
        }
    }
}

#[test]
fn checked_struct_cast_checks_array_element_before_allocating_a_copy() {
    use crate::object::{ArrayObject, StructArrayElem, StructTypeLayout};
    let ctx = setup();
    let module = ctx.module().unwrap();
    let layout = Arc::new(StructTypeLayout {
        union_layout: None, embedded_unions: Box::new([]), float_field_ranges: Default::default(),
        size: 8, ref_offsets: Box::new([]), ref_kinds: Box::new([]), fields: Box::new([]),
    });
    let arr = ArrayObject::struct_leaked("Pkg.Box<int>", 1, layout);
    let view = ctx.exec().alloc_struct_elem(7, StructArrayElem { arr, index: 0 });
    let key = TypeKeyCell::new();
    assert!(!is_instance(&ctx, module, &view, "Pkg.Box<string>", &key, None));
    let miss = as_cast(&ctx, module, view, "Pkg.Box<string>", &key, None,
        || panic!("mismatch must not allocate a frame slot")).unwrap();
    assert_eq!(miss, Value::Null);
    let copy = as_cast(&ctx, module, view, "Pkg.Box<int>", &TypeKeyCell::new(), None, || 9).unwrap();
    assert!(matches!(copy, Value::StructRef { frame_id: 9, .. }));
}

#[test]
fn checked_struct_cast_distinguishes_stale_slots_from_type_misses() {
    let ctx = setup();
    let module = ctx.module().unwrap();
    let stale = Value::StructRef { idx: 99, frame_id: 7 };
    assert!(as_cast(&ctx, module, stale, "Pkg.Box<int>", &TypeKeyCell::new(), None, || 0).is_err());
}

#[test]
fn late_interface_rechecks_the_same_site_and_instance_after_publication() {
    let ctx = setup();
    load_lazily(&ctx, module("Consumer", vec![class("Consumer.Item", None, &["Later.IMiddle"])]));
    let item = lazy(&ctx, "Consumer.Item");
    let key = TypeKeyCell::new();
    let inst_key = TypeKeyCell::new();
    let args = crate::object::TypeArgs::intern(&["int".into()]);
    let instance = || isa_object(&ctx, &ctx.module().unwrap().type_registry,
        &item, args, "Pkg.IShape", &inst_key);
    assert!(!isa(&ctx, &item, "Pkg.IShape", &key));
    assert!(!instance());
    load_lazily(&ctx, module("Later", vec![class("Later.IMiddle", None, &["Pkg.IShape"])]));
    assert!(is_subclass_or_eq_td_walk(&ctx, &ctx.module().unwrap().type_registry,
        "Consumer.Item", "Pkg.IShape", &[]));
    assert_eq!((isa(&ctx, &item, "Pkg.IShape", &key), instance()), (true, true));
}

#[test]
fn namespace_swap_retires_sibling_type_names_and_cached_verdicts() {
    let ctx = setup();
    let worker = VmContext::new_with_core(Arc::clone(ctx.core()));
    let original = lazy(&worker, "Pkg.Leaf");
    let key = TypeKeyCell::new();
    assert!(isa(&worker, &original, "Pkg.IShape", &key));
    ctx.loader().install_lazy_loader(None, 0);
    load_lazily(&ctx, module("Replacement", vec![class("Pkg.Leaf", None, &[])]));
    let replacement = lazy(&worker, "Pkg.Leaf");
    assert_ne!(original.id, replacement.id);
    assert!(!isa(&worker, &replacement, "Pkg.IShape", &key));
    ctx.loader().uninstall_lazy_loader();
    assert!(worker.loader().try_lookup_type("Pkg.Leaf").is_none());
}

#[test]
fn namespace_reload_releases_all_worker_tables_without_touching_another_core() {
    let ctx = setup();
    let worker = VmContext::new_with_core(Arc::clone(ctx.core()));
    let unrelated = setup();
    for view in [&worker, &unrelated] {
        let queries = view.type_queries();
        for id in 0..4096 {
            queries.cached_subclass(1, id, || Some(false));
            queries.cached_inst_isa(1, id, 7, || Some(true));
            queries.cached_array_elem(1, 1, id, || crate::object::ElemType::intern("int"));
            queries.cached_type_param_elem(1, id, None, 0, || (None, None));
        }
    }
    assert!(ctx.loader().load_module_bytes_into_vm(&[]).is_err());
    let usage = worker.query_cache_usage();
    for sample in [usage.subclass, usage.inst_isa, usage.array_elem, usage.type_param_elem] {
        assert_eq!(sample, Some((0, 0)));
    }
    assert_eq!(unrelated.type_queries().inst_isa_memo_len(), 4096);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "high-cardinality worker cache probe; run alone with --ignored --nocapture"]
fn namespace_reload_worker_cache_pressure() {
    use std::sync::mpsc;
    const WORKERS: usize = 4;
    const KEYS: u32 = 16_384;
    fn rss_kib() -> Option<usize> {
        std::fs::read_to_string("/proc/self/status").ok()?.lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))?
            .split_whitespace().next()?.parse().ok()
    }

    let ctx = setup();
    let (send, recv) = mpsc::channel();
    let mut workers = Vec::new();
    for _ in 0..WORKERS {
        let core = Arc::clone(ctx.core());
        let result = send.clone();
        let (jobs, queue) = mpsc::channel::<bool>();
        let thread = std::thread::spawn(move || {
            let view = VmContext::new_with_core(core);
            let queries = view.type_queries();
            while let Ok(populate) = queue.recv() {
                let mut computed = 0;
                if populate {
                    for _ in 0..2 {
                        for id in 0..KEYS {
                            queries.cached_inst_isa(3, id, 7, || {
                                computed += 1;
                                Some(id % 3 == 0)
                            });
                        }
                    }
                }
                result.send((computed, view.query_cache_usage().inst_isa)).unwrap();
            }
        });
        workers.push((jobs, thread));
    }
    drop(send);
    for round in 0..16 {
        for populate in [true, false] {
            if !populate {
                if round % 2 == 0 {
                    ctx.loader().load_module_bytes_into_vm(&crate::loader::test_support::empty_zbc()).unwrap();
                } else {
                    assert!(ctx.loader().load_module_bytes_into_vm(&[]).is_err());
                }
            }
            for (jobs, _) in &workers {
                jobs.send(populate).unwrap();
            }
            let mut capacity = 0;
            for _ in 0..WORKERS {
                let (computed, usage) = recv.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
                let (len, slots) = usage.unwrap();
                if populate {
                    assert_eq!(computed, KEYS);
                    assert_eq!(len, KEYS as usize);
                } else {
                    assert_eq!((len, slots), (0, 0));
                }
                capacity += slots;
            }
            println!("round={round} populated={populate} capacity={capacity} rss_kib={:?}", rss_kib());
        }
    }
    for (jobs, thread) in workers {
        drop(jobs);
        thread.join().unwrap();
    }
}

#[test]
fn stack_object_and_stack_array_match_runtime_types() {
    let ctx = setup();
    let entry = Arc::clone(ctx.module().unwrap());
    let thing_td = Arc::clone(&entry.type_registry["App.Thing"]);
    let frame_id = ctx.exec().next_frame_id();

    let heap_obj = ctx.heap().alloc_object(Arc::clone(&thing_td), Vec::new(), crate::object::NativeData::None);
    let stack_obj = ctx.exec().alloc_stack_object(
        frame_id,
        crate::object::OwnedObject::new_instance(thing_td, crate::object::TypeArgs::default()),
    );
    for (target, expected) in [
        ("App.Thing", true),
        ("Pkg.Base", true),
        ("Pkg.IShape", true),
        ("Pkg.Leaf", false),
    ] {
        assert_eq!(is_instance(&ctx, &entry, &heap_obj, target, &TypeKeyCell::new(), None), expected);
        assert_eq!(is_instance(&ctx, &entry, &stack_obj, target, &TypeKeyCell::new(), None), expected);
    }

    let heap_arr = ctx.heap().alloc_array_typed(
        "int",
        vec![crate::object::Value::I64(1), crate::object::Value::I64(2)],
    );
    let stack_arr = ctx.exec().alloc_typed_stack_array_iter(
        frame_id,
        crate::object::ElemType::intern("int"),
        crate::object::ElemKind::I32,
        [crate::object::Value::I64(1), crate::object::Value::I64(2)].into_iter(),
    );
    for (target, expected) in [("int[]", true), ("Std.Object", true), ("string[]", false)] {
        assert_eq!(is_instance(&ctx, &entry, &heap_arr, target, &TypeKeyCell::new(), None), expected);
        assert_eq!(is_instance(&ctx, &entry, &stack_arr, target, &TypeKeyCell::new(), None), expected);
    }
}

#[test]
fn nullable_instance_arguments_do_not_match_unrelated_types_at_a_warm_site() {
    let ctx = setup();
    let base = lazy(&ctx, "Pkg.Base");
    let registry = &ctx.module().unwrap().type_registry;
    let args = crate::object::TypeArgs::intern(&["string?".to_owned()]);
    assert!(args.is_concrete());
    let site = TypeKeyCell::new();
    for _ in 0..2 {
        assert!(!isa_object(&ctx, registry, &base, args, "Pkg.Base<Demo.Other?>", &site));
    }
    assert!(isa_object(&ctx, registry, &base, args, "Pkg.Base<string?>", &TypeKeyCell::new()));
    assert!(isa_object(&ctx, registry, &base, args, "Pkg.Base<string>?", &TypeKeyCell::new()));
}

#[test]
fn nullable_array_elements_keep_their_shape_and_registered_leaf_identity() {
    let registered = |name: &str| name == "Global";
    assert!(!array_isa("string?", "Demo.Other?[]"));
    assert!(array_isa("string?", "string[]"));
    assert!(array_isa("string", "string?[]"));
    assert!(array_isa("Demo.Item?", "Demo.Item[]"));
    assert!(array_isa("Demo.Item?[]?", "Demo.Item[][]?"));
    assert!(!array_isa("Demo.Item?[]?", "Demo.Other[][]?"));
    assert!(array_isa("string?", "string?[]"));
    assert!(!array_isa_with_nominal_types("Global?", "Other?[]", registered));
    assert!(!has_erased_array_type_argument("Demo.Box<Global?[]>?", &registered));
    assert!(has_erased_array_type_argument("Demo.Box<T?[]>?", &registered));
    assert!(array_isa("Demo.Box<T?[]>?", "Demo.Box<string?[]>?[]"));
    assert!(array_isa("T?", "int[]"));
}

#[test]
fn open_generic_array_stores_preserve_definition_and_fixed_arguments() {
    use crate::exec::ops::object::array_bulk::{check_untyped_store, copy_range};
    let ctx = setup();
    let heap = ctx.heap();
    let boxed = heap.alloc_instance(lazy(&ctx, "Pkg.Box<int>"), crate::object::TypeArgs::empty());
    let instance = heap.alloc_instance(lazy(&ctx, "Pkg.Base"),
        crate::object::TypeArgs::intern(&["int".to_owned(), "string".to_owned()]));
    for (elem, good, wrong) in [
        ("Pkg.Box<T>", boxed, instance),
        ("Pkg.Base<int,$cta:0@Demo.Owner>", instance, boxed),
    ] {
        let Value::Array(dst) = heap.alloc_array_typed(elem, vec![Value::Null]) else { panic!() };
        check_untyped_store(&ctx, &dst.borrow(), &good).unwrap();
        assert!(check_untyped_store(&ctx, &dst.borrow(), &wrong).is_err());
        let Value::Array(src) = heap.alloc_array(vec![good, wrong]) else { panic!() };
        copy_range(&ctx, &src, 0, &dst, 0, 1).unwrap();
        assert!(copy_range(&ctx, &src, 1, &dst, 0, 1).is_err());
    }
    let Value::Array(dst) = heap.alloc_array_typed("Pkg.Base<long,T>", vec![Value::Null]) else { panic!() };
    assert!(check_untyped_store(&ctx, &dst.borrow(), &instance).is_err());
}
