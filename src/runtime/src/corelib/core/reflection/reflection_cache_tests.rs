use super::reflection_tests::bare_td;
use super::*;
use crate::object::{FieldSlot, ReflectedTypeHandle, TypeDescCold};
use crate::metadata::ids::type_table::TypeTable;
use crate::object::tokens::{alloc_type_id_block, TypeId};

fn declaration(name: &str) -> Arc<TypeDesc> {
    let mut td = bare_td(name);
    Arc::get_mut(&mut td).unwrap().id = TypeId(alloc_type_id_block(1));
    td
}

fn fields(mut td: Arc<TypeDesc>, names: &[&str]) -> Arc<TypeDesc> {
    for name in names {
        let td = Arc::make_mut(&mut td);
        td.field_index.insert((*name).into(), td.fields.len());
        td.fields.push(FieldSlot {
            name: (*name).into(),
            type_tag: "object".into(),
            visibility: 0,
        });
    }
    td
}

fn publish(ctx: &VmContext, td: &Arc<TypeDesc>) {
    let mut loader = ctx.core().loader().lazy_loader.write();
    let loader = loader.as_mut().unwrap();
    loader.insert_type(td.name.clone(), td.clone());
    loader.publish_types();
}

fn reflection_cache_context() -> std::pin::Pin<Box<VmContext>> {
    let ctx = VmContext::new();
    ctx.loader().install_lazy_loader(None, 0);
    let shell = fields(
        bare_td("Std.Type"),
        &[
            "Name",
            "__fullName",
            "IsArray",
            "__elementType",
            "__typeArgs",
            "__asmId",
        ],
    );
    publish(&ctx, &shell);
    publish(
        &ctx,
        &fields(bare_td(STD_REFLECTION_FIELDINFO), &["Name", "FieldType"]),
    );
    ctx
}

fn same_object(a: &Value, b: &Value) -> bool {
    matches!((a, b), (Value::Object(a), Value::Object(b)) if crate::object::ObjRef::ptr_eq(a, b))
}

#[test]
fn type_objects_survive_unrelated_loads_and_pending_initialization() {
    let ctx = reflection_cache_context();
    let td = declaration("Demo.CacheTarget");
    publish(&ctx, &td);
    let first = make_type_object(&ctx, td.clone());
    publish(&ctx, &declaration("Demo.Added"));
    ctx.loader().enqueue_type_load("Demo.Pending");
    assert!(same_object(&first, &make_type_object(&ctx, td.clone())));
    assert!(ctx.loader().type_load_drain_is_noop(&[]));
    assert!(same_object(&first, &make_type_object(&ctx, td)));
}

#[test]
fn held_type_reads_republished_metadata_without_changing_identity() {
    let ctx = reflection_cache_context();
    let initial = declaration("Demo.CacheTarget");
    publish(&ctx, &initial);
    let held = make_type_object(&ctx, initial.clone());
    assert!(!type_is_sealed(&held));
    assert_eq!(
        super::reflection_tests::array_len(&type_fields(&ctx, &held).unwrap()),
        0
    );
    let mut updated = fields(initial.clone(), &["Added"]);
    Arc::make_mut(&mut updated).class_flags |= crate::zpkg::ir::CLASS_FLAG_SEALED;
    publish(&ctx, &updated);
    assert!(type_is_sealed(&held));
    assert!(Arc::ptr_eq(&type_handle_of(&held).unwrap(), &updated));
    assert_eq!(
        super::reflection_tests::array_len(&type_fields(&ctx, &held).unwrap()),
        1
    );
    assert!(same_object(&held, &make_type_object(&ctx, updated)));
    assert!(same_object(&held, &make_type_object(&ctx, initial)));
}

#[test]
fn constructed_type_uses_current_definition_and_preserves_its_arguments() {
    let ctx = reflection_cache_context();
    let mut initial = declaration("Demo.Box");
    Arc::make_mut(&mut initial).cold = Some(Box::new(TypeDescCold {
        type_params: vec!["T".into()].into_boxed_slice(),
        ..Default::default()
    }));
    publish(&ctx, &initial);
    let argument = make_type_object(&ctx, declaration("Plugin.Argument"));
    let held = super::type_object::build_constructed_type(
        &ctx,
        Some(initial.clone()),
        initial.name.clone(),
        vec![argument],
    );
    let mut updated = (*initial).clone();
    updated.class_flags |= crate::zpkg::ir::CLASS_FLAG_SEALED;
    publish(&ctx, &Arc::new(updated));
    assert!(type_is_sealed(&held));
    let repeated = super::type_object::build_constructed_type(
        &ctx,
        Some(initial.clone()),
        initial.name.clone(),
        vec![argument],
    );
    assert!(same_object(&held, &repeated));
    let Value::Array(args) = type_generic_args(&ctx, &held) else {
        panic!()
    };
    assert!(same_object(&argument, &args.borrow().get(0).unwrap()));
}

#[test]
fn type_object_cache_does_not_root_the_managed_object() {
    let ctx = reflection_cache_context();
    let td = declaration("Demo.CacheTarget");
    publish(&ctx, &td);
    let first = make_type_object(&ctx, td.clone());
    let key = reflected_type_key(&first);
    let weak = ctx.heap().make_weak(&first).unwrap();
    ctx.heap().force_collect();
    assert!(ctx.heap().upgrade_weak(&weak).is_none());
    let recreated = make_type_object(&ctx, td);
    assert!(matches!(recreated, Value::Object(_)));
    assert_eq!(reflected_type_key(&recreated), key);
}

#[test]
fn type_object_cache_is_owned_by_one_vm() {
    let left = reflection_cache_context();
    let right = reflection_cache_context();
    let td = declaration("Demo.CacheTarget");
    assert!(!same_object(
        &make_type_object(&left, td.clone()),
        &make_type_object(&right, td)
    ));
}

fn private_assembly(ctx: &VmContext, types: &[&Arc<TypeDesc>]) -> AssemblyId {
    let module = crate::metadata::Module::new(crate::zpkg::image::ModuleData {
        name: "fixture".into(),
        string_pool: vec![],
        classes: vec![],
        func_index: Default::default(),
    }, vec![], types.iter().map(|td| (td.name.clone(), Arc::clone(td))).collect());
    ctx.loader().load_reflection_fixture(module)
}

#[test]
fn closed_type_looks_up_specializations_only_in_its_definition_assembly() {
    use crate::corelib::core::assemblyloadcontext::set_type_asm_id;
    let ctx = reflection_cache_context();
    let argument = make_type_object(&ctx, declaration("Demo.Arg"));
    let closed = |definition: &Arc<TypeDesc>| super::type_object::build_constructed_type(
        &ctx, Some(definition.clone()), definition.name.clone(), vec![argument],
    );
    let root = declaration("Plugin.Box");
    let root_ty = closed(&root);
    let name = type_value_name(&root_ty).unwrap();
    let root_instance = declaration(&name);
    publish(&ctx, &root_instance);
    assert_eq!(instantiation_desc(&ctx, &root_ty).unwrap().id, root_instance.id);

    let local = declaration("Plugin.Box");
    let instance = declaration(&name);
    let ty = closed(&local);
    set_type_asm_id(&ty, private_assembly(&ctx, &[&local, &instance]));
    assert_eq!(instantiation_desc(&ctx, &ty).unwrap().id, instance.id);

    let other = declaration("Plugin.Box");
    let missing = closed(&other);
    set_type_asm_id(&missing, private_assembly(&ctx, &[&other]));
    assert!(instantiation_desc(&ctx, &missing).is_none());
}

#[test]
fn base_type_preserves_private_declarations_across_collectible_assemblies() {
    use crate::corelib::core::assemblyloadcontext::{set_type_asm_id, type_asm_id};
    let ctx = reflection_cache_context();
    let root = declaration("Plugin.Base");
    publish(&ctx, &root);
    let mut derived = declaration("Plugin.Child");
    Arc::get_mut(&mut derived).unwrap().base_name = Some(root.name.clone());
    let root_child = make_type_object(&ctx, derived);
    for _ in 0..2 {
        let interface = declaration("Plugin.ITag");
        let mut base = declaration("Plugin.Base");
        Arc::make_mut(&mut base).cold = Some(Box::new(TypeDescCold {
            interfaces: vec![interface.name.clone().into()].into_boxed_slice(),
            ..Default::default()
        }));
        let mut child = declaration("Plugin.Child");
        Arc::get_mut(&mut child).unwrap().base_name = Some(base.name.clone());
        let assembly = private_assembly(&ctx, &[&interface, &base, &child]);
        let ty = make_type_object(&ctx, child);
        set_type_asm_id(&ty, assembly);
        let parent = type_base(&ctx, &ty);
        assert_eq!(type_handle_of(&parent).unwrap().id, base.id);
        assert!(type_is_assignable_from(&ctx, &parent, &ty));
        assert!(!type_is_assignable_from(&ctx, &make_type_object(&ctx, root.clone()), &ty));
        assert_eq!(type_asm_id(&[parent]), assembly);
        let Value::Array(list) = type_query::type_interfaces(&ctx, &ty) else { panic!() };
        let interfaces: Vec<_> = list.borrow().iter_boxed().collect();
        assert_eq!(interfaces.len(), 1);
        assert_eq!(type_handle_of(&interfaces[0]).unwrap().id, interface.id);
        assert!(type_is_assignable_from(&ctx, &interfaces[0], &ty));
        assert_eq!(type_asm_id(&interfaces), assembly);
    }
    let parent = type_base(&ctx, &root_child);
    assert_eq!(type_handle_of(&parent).unwrap().id, root.id);
    assert_eq!(type_asm_id(&[parent]), AssemblyId::ROOT);
}

#[test]
fn same_named_declarations_keep_identity_and_assignability_separate() {
    let ctx = reflection_cache_context();
    let first = declaration("Plugin.Item");
    let second = declaration("Plugin.Item");
    publish(&ctx, &first);
    let left = make_type_object(&ctx, first.clone());
    let right = make_type_object(&ctx, second.clone());
    assert_ne!(reflected_type_key(&left), reflected_type_key(&right));
    assert!(!type_is_assignable_from(&ctx, &left, &right));
    assert!(!type_is_assignable_from(&ctx, &right, &left));
    assert!(same_object(&left, &make_type_object(&ctx, first)));
    publish(&ctx, &second);
    assert_ne!(
        type_handle_of(&left).unwrap().id,
        type_handle_of(&right).unwrap().id
    );
}

#[test]
fn published_handle_does_not_keep_its_owner_alive_or_resurrect_metadata() {
    let table = Arc::new(TypeTable::default());
    let td = declaration("Demo.Target");
    table.publish(&td);
    let owner = Arc::downgrade(&table);
    let handle = ReflectedTypeHandle::new(&table, td);
    assert!(handle.resolve().is_some());
    drop(table);
    assert!(owner.upgrade().is_none());
    assert!(handle.resolve().is_none());
}

#[test]
fn thread_type_lookup_cache_follows_same_id_publication() {
    let ctx = reflection_cache_context();
    let initial = declaration("Demo.Target");
    publish(&ctx, &initial);
    ctx.loader().seed_type_lookup(&initial);
    let mut updated = (*initial).clone();
    updated.class_flags |= crate::zpkg::ir::CLASS_FLAG_SEALED;
    let updated = Arc::new(updated);
    publish(&ctx, &updated);
    assert!(Arc::ptr_eq(
        &ctx.loader().try_lookup_type(&initial.name).unwrap(),
        &updated
    ));
}

#[test]
fn isolated_object_name_does_not_gain_root_object_assignability() {
    let ctx = reflection_cache_context();
    let root = declaration(STD_OBJECT);
    publish(&ctx, &root);
    let root = make_type_object(&ctx, root);
    let isolated = make_type_object(&ctx, declaration(STD_OBJECT));
    let value_type = make_type_object(&ctx, declaration("Plugin.Value"));
    assert!(type_is_assignable_from(&ctx, &root, &value_type));
    assert!(!type_is_assignable_from(&ctx, &isolated, &value_type));
}

#[test]
fn array_element_keeps_identity_and_reads_current_metadata() {
    let ctx = reflection_cache_context();
    let initial = declaration("Demo.Element");
    publish(&ctx, &initial);
    let element = make_type_object(&ctx, initial.clone());
    let array = super::type_object::make_array_type(&ctx, &initial.name, element);
    let mut updated = (*initial).clone();
    updated.class_flags |= crate::zpkg::ir::CLASS_FLAG_SEALED;
    publish(&ctx, &Arc::new(updated));
    let projected = read_obj_slot(&array, "__elementType");
    assert!(same_object(&element, &projected));
    assert!(type_is_sealed(&projected));
}

#[test]
fn projected_base_uses_private_definition_and_exact_argument() {
    use crate::corelib::core::assemblyloadcontext::{set_type_asm_id, type_asm_id};
    let ctx = reflection_cache_context();
    publish(&ctx, &declaration("Plugin.Parent"));
    let argument = declaration("Demo.Arg");
    let value = make_type_object(&ctx, argument.clone());
    for _ in 0..2 {
        let parent = declaration("Plugin.Parent");
        let mut child = declaration("Plugin.Child");
        let td = Arc::get_mut(&mut child).unwrap();
        td.base_name = Some(parent.name.clone());
        td.cold = Some(Box::new(TypeDescCold {
            type_params: Box::new(["T".into()]),
            custom_attributes: Box::new([crate::zpkg::ir::AttributeRef {
                type_name: "$ReflectionBase".into(),
                factory_func: "Plugin.Parent<T>".into(),
            }]),
            ..Default::default()
        }));
        let assembly = private_assembly(&ctx, &[&child, &parent, &declaration("Demo.Arg")]);
        let ty = super::type_object::build_constructed_type(
            &ctx, Some(child.clone()), child.name.clone(), vec![value],
        );
        set_type_asm_id(&ty, assembly);
        let base = type_base(&ctx, &ty);
        assert_eq!(type_handle_of(&base).unwrap().id, parent.id);
        assert!(type_is_assignable_from(&ctx, &base, &ty));
        assert_eq!(type_asm_id(&[base]), assembly);
        let Value::Array(args) = type_query::type_generic_args(&ctx, &base) else { panic!() };
        let arg = args.borrow().iter_boxed().next().unwrap();
        assert_eq!(type_handle_of(&arg).unwrap().id, argument.id);
    }
}

#[test]
fn projected_member_keeps_private_generic_and_sibling_argument() {
    use crate::corelib::core::assemblyloadcontext::{set_type_asm_id, type_asm_id};
    let ctx = reflection_cache_context();
    let mut owner = declaration("Plugin.Owner");
    Arc::make_mut(&mut owner).cold = Some(Box::new(TypeDescCold {
        type_params: Box::new(["T".into()]),
        ..Default::default()
    }));
    let pair = declaration("Plugin.Pair");
    let sibling = declaration("Plugin.Tag");
    publish(&ctx, &declaration(&pair.name));
    publish(&ctx, &declaration(&sibling.name));
    let assembly = private_assembly(&ctx, &[&owner, &pair, &sibling]);
    let arg = declaration("Plugin.Tag");
    let ty = super::type_object::build_constructed_type(
        &ctx, Some(owner.clone()), owner.name.clone(), vec![make_type_object(&ctx, arg.clone())],
    );
    set_type_asm_id(&ty, assembly);
    let subst = member_subst(&ty).unwrap();
    let tag = "Plugin.Pair<T,Plugin.Tag>";
    assert!(projected_member_type(&ctx, tag, &subst, &["T".into()]).is_none());
    let projected = projected_member_type(&ctx, tag, &subst, &[]).unwrap();
    assert_eq!(type_handle_of(&projected).unwrap().id, pair.id);
    assert_eq!(type_asm_id(&[projected]), assembly);
    let Value::Array(args) = type_query::type_generic_args(&ctx, &projected) else { panic!() };
    let ids: Vec<_> = args.borrow().iter_boxed().map(|v| type_handle_of(&v).unwrap().id).collect();
    assert_eq!(ids, [arg.id, sibling.id]);
}

#[test]
fn private_interface_projection_preserves_the_supplied_argument_identity() {
    use crate::corelib::core::assemblyloadcontext::set_type_asm_id;
    let ctx = reflection_cache_context();
    let argument = make_type_object(&ctx, declaration("Demo.Arg"));
    let sibling = declaration("Demo.Arg");
    let interface = declaration("Plugin.IBox");
    let mut child = declaration("Plugin.Child");
    Arc::get_mut(&mut child).unwrap().cold = Some(Box::new(TypeDescCold {
        type_params: Box::new(["T".into()]),
        custom_attributes: Box::new([crate::zpkg::ir::AttributeRef {
            type_name: "$InterfaceTemplate".into(),
            factory_func: "Plugin.IBox<$cta:0@Plugin.Child>".into(),
        }]),
        ..Default::default()
    }));
    let assembly = private_assembly(&ctx, &[&child, &interface, &sibling]);
    let instantiate = |definition: &Arc<TypeDesc>, arg| {
        let ty = super::type_object::build_constructed_type(
            &ctx, Some(definition.clone()), definition.name.clone(), vec![arg],
        );
        set_type_asm_id(&ty, assembly);
        ty
    };
    let source = instantiate(&child, argument);
    let target = instantiate(&interface, argument);
    let wrong = instantiate(&interface, make_type_object(&ctx, sibling));
    let Value::Array(list) = type_query::type_interfaces(&ctx, &source) else { panic!() };
    let actual = list.borrow().iter_boxed().next().unwrap();
    assert_eq!(reflected_type_key(&actual), reflected_type_key(&target));
    assert!(type_is_assignable_from(&ctx, &target, &source));
    assert!(!type_is_assignable_from(&ctx, &wrong, &source));
}

#[test]
fn empty_generic_instance_preserves_nested_private_identities_until_last_root_drops() {
    use crate::corelib::core::{assemblyloadcontext as alc, object::obj_get_type};
    let ctx = VmContext::with_module(Module::new(crate::zpkg::image::ModuleData {
        name: "host".into(), string_pool: vec![], classes: vec![], func_index: Default::default(),
    }, vec![], Default::default()));
    ctx.loader().install_lazy_loader(None, 0);
    publish(&ctx, &fields(bare_td("Std.Type"), &[
        "Name", "__fullName", "IsArray", "__elementType", "__typeArgs", "__asmId",
    ]));
    let mut pair = declaration("Host.Pair");
    Arc::make_mut(&mut pair).cold_mut().type_params = vec!["T".into(), "U".into()].into_boxed_slice();
    publish(&ctx, &pair);
    let def = make_type_object(&ctx, pair.clone());
    let plugin = || {
        let td = declaration("Plugin.Item");
        let aid = private_assembly(&ctx, &[&td]);
        let module = Arc::downgrade(&ctx.loader().assembly_module(aid).unwrap());
        let ty = make_type_object(&ctx, td);
        alc::set_type_asm_id(&ty, aid);
        (ty, ctx.loader().assembly_context(aid).unwrap(), module)
    };
    let (a, first, first_module) = plugin();
    let (b, second, second_module) = plugin();
    let (_, other, other_module) = plugin();
    let close = |a, b| type_make_generic(&ctx, &def, &ctx.heap().alloc_array(vec![a, b])).unwrap();
    let nested = close(a, make_array_type(&ctx, "Plugin.Item", b));
    let closed = close(nested, a);
    let swapped = close(close(b, make_array_type(&ctx, "Plugin.Item", a)), b);
    assert!(!type_is_assignable_from(&ctx, &closed, &swapped));
    assert!(matches!(alc::typed::type_is_collectible(&ctx, &closed), Ok(Value::Bool(true))));
    assert!(matches!(alc::typed::type_is_collectible(&ctx, &def), Ok(Value::Bool(false))));
    let expected = reflected_type_key(&closed).unwrap();
    let nested_key = reflected_type_key(&nested);
    assert!(!ctx.heap().has_private_instances());
    let instance = invoke::activator_create(&ctx, &closed).unwrap();
    assert!(ctx.heap().has_private_instances());
    let mut roots = ctx.heap().pinned_roots();
    roots.pin(instance);
    for cid in [first, second, other] { ctx.loader().unload_context(cid); }
    for cid in [first, second] {
        let path = crate::diagnostics::unload_path(&ctx, cid, 100);
        assert_eq!(path.last().map(String::as_str), Some("GenericArgument"));
    }
    assert!(crate::diagnostics::unload_path(&ctx, other, 100).is_empty());
    ctx.heap().collect_full();
    assert!(other_module.upgrade().is_none());
    assert!(first_module.upgrade().is_some() && second_module.upgrade().is_some());
    let actual = obj_get_type(&ctx, &instance).unwrap();
    assert_eq!(reflected_type_key(&actual), Some(expected));
    let arg = generics::class_type_arg(&ctx, &instance, 0, &"Host.Pair".into());
    assert_eq!(reflected_type_key(&arg), nested_key);
    // A shared method constructs Pair<U, T> and returns it after the original receiver dies.
    let site = crate::object::TypeArgs::intern(&["$cta:1@Host.Pair".into(), "$cta:0@Host.Pair".into()]);
    let env = crate::exec::type_param_env::TypeParamEnv::new(&[], Some(&instance));
    let spelling = type_value_name(&actual).unwrap();
    assert_eq!(env.exact_generic_match(&ctx, &instance, &spelling, None), Some(false));
    let target = "Host.Pair<$cta:0@Host.Pair,$cta:1@Host.Pair>";
    assert_eq!(env.exact_generic_match(&ctx, &instance, target, Some(&spelling)), Some(true));
    // The same spelling without a private identity can use the ordinary ISA cache
    // for a literal target, but must not match a private receiver's bound target.
    let args = crate::object::TypeArgs::intern(&crate::object::type_args_from_name(&spelling));
    let plain = ctx.heap().alloc_script_object(crate::object::OwnedObject::new_instance(pair.clone(), args));
    assert_eq!(env.exact_generic_match(&ctx, &plain, &spelling, None), None);
    assert_eq!(env.exact_generic_match(&ctx, &plain, target, Some(&spelling)), Some(false));
    let identity = env.instance_identity(&ctx, site, &pair).unwrap();
    let child = crate::object::OwnedObject::new_instance(pair, env.instantiate(&ctx, site));
    let child = ctx.heap().alloc_private_instance(child, identity);
    let child_root = ctx.heap().pin_root(child);
    drop(roots);
    ctx.heap().collect_full();
    assert!(first_module.upgrade().is_some() && second_module.upgrade().is_some());
    let arg = generics::class_type_arg(&ctx, &child, 1, &"Host.Pair".into());
    assert_eq!(reflected_type_key(&arg), nested_key);
    ctx.heap().unpin_root(child_root);
    ctx.heap().collect_full();
    assert!(first_module.upgrade().is_none() && second_module.upgrade().is_none());
}

#[test]
fn reflection_cache_compares_all_object_identities_in_order() {
    let ctx = reflection_cache_context();
    let cache = &ctx.core().runtime().reflection_types;
    let key = crate::object::ReflectedTypeKey::Symbol("Demo.Projected".into());
    let a = make_type_from_name(&ctx, "Demo.A");
    let b = make_type_from_name(&ctx, "Demo.B");
    let held = make_type_from_name(&ctx, "Demo.Held");
    let (Value::Object(first), Value::Object(second)) = (a, b) else { panic!("missing argument types") };
    for mismatch in [&[a][..], &[a, b, a], &[b, a], &[a, a]] {
        cache.publish(ctx.heap(), key.clone(), vec![first, second], held);
        let hit = cache.get(ctx.heap(), &key, &[Value::Null, a, Value::I64(1), b]).unwrap();
        assert!(same_object(&held, &hit));
        assert!(cache.get(ctx.heap(), &key, mismatch).is_none());
    }
}

#[test]
fn reflected_names_match_on_creation_and_cache_hit() {
    let ctx = reflection_cache_context();
    for (tag, simple, full) in [
        ("Demo.记录", "记录", "Demo.记录"),
        ("[]", "Array", "Std.Array"),
        ("Demo.记录[][]", "记录[][]", "Demo.记录[][]"),
        ("Demo.Box<Demo.记录>", "Box", "Demo.Box<Demo.记录>"),
        ("Demo.Pair<Demo.Box<Demo.记录>, Demo.Item[]>[]", "Pair[]", "Demo.Pair<Demo.Box<Demo.记录>,Demo.Item[]>[]"),
    ] {
        let first = make_type_from_name(&ctx, tag);
        let again = make_type_from_name(&ctx, tag);
        assert!(same_object(&first, &again), "{tag}");
        assert!(matches!(read_obj_slot(&first, "Name"), Value::Str(s) if &*s == simple), "{tag}");
        assert!(matches!(type_full_name(&again), Value::Str(s) if &*s == full), "{tag}");
    }
}

#[test]
fn typeof_arguments_match_nested_member_tags_after_input_is_dropped() {
    let ctx = reflection_cache_context();
    let env = crate::exec::type_param_env::TypeParamEnv::new(&[], None);
    let args: [Arc<str>; 2] = ["Demo.记录", "Demo.Pair<int,string[]>"].map(Arc::from);
    let ty = env.reflect_type(&ctx, "Demo.Box", &args);
    drop(args);
    let tag = make_type_from_name(&ctx, "Demo.Box< Demo.记录 , Demo.Pair<int, string[]> >");
    assert!(same_object(&ty, &tag));
    let reversed = make_type_from_name(&ctx, "Demo.Box<Demo.Pair<int,string[]>,Demo.记录>");
    assert!(!same_object(&ty, &reversed));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_reflection_args_cached() {
    use crate::exec::type_param_env::TypeParamEnv;
    use std::hint::black_box;
    let ctx = reflection_cache_context();
    let args: [Arc<str>; 3] = ["int", "Demo.Box<string>", "Demo.记录[]"].map(Arc::from);
    let env = TypeParamEnv::new(&[], None);
    const N: usize = 10_000;
    for count in [0, 1, 3] {
        let resolve = || env.reflect_type(&ctx, black_box("Demo.Generic"), black_box(&args[..count]));
        let first = resolve();
        assert!(same_object(&first, &resolve()));
        let start = std::time::Instant::now();
        for _ in 0..N {
            black_box(resolve());
        }
        println!("cached{count} {:.2} ns/op", start.elapsed().as_secs_f64() * 1e9 / N as f64);
    }
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_reflection_names_cold() {
    use std::hint::black_box;
    const N: usize = 512;
    for (label, suffix) in [("plain", ""), ("array", "[]"), ("generic", "<Demo.Item,Demo.记录[]>")] {
        let ctx = reflection_cache_context();
        let tags: Vec<_> = (0..N).map(|i| format!("Demo.Type{i}{suffix}")).collect();
        let start = std::time::Instant::now();
        for tag in &tags {
            black_box(make_type_from_name(&ctx, black_box(tag)));
        }
        println!("{label} {:.2} ns/op", start.elapsed().as_secs_f64() * 1e9 / N as f64);
    }
}
