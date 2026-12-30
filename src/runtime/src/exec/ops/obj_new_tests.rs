//! P1-2 PR 5: the `ObjNew` site cache holds the class descriptor and the ctor's `FnId`, so a
//! `new` of a class from a lazily loaded package hashes no names after its first execution.

use super::*;
use crate::metadata::dispatch::ctor::site_for;
use crate::zpkg::ir::{BasicBlock, Instruction, ObjNewInsn, Terminator};
use crate::zpkg::index::name::NameIndex;
use crate::object::tokens::{alloc_type_id_block, FnId, TypeId};
use crate::zpkg::ir::ExecMode;
use crate::object::TypeDescCold;

/// A ctor (receiver in reg 0) with `params` physical parameters, body `Ret`.
fn ctor(name: &str, params: usize) -> Function {
    func(name, params, vec![])
}

fn func(name: &str, params: usize, instructions: Vec<Instruction>) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.into(),
        param_count: params,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions,
            terminator: Terminator::Ret { reg: None },
        }],
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 4,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn class(name: &str, base_unmerged: bool) -> Arc<TypeDesc> {
    Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: name.into(),
        base_name: base_unmerged.then(|| "Gone.Base".to_string()),
        fields: Vec::new(),
        field_index: NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: NameIndex::new(),
        cold: base_unmerged.then(|| Box::new(TypeDescCold { base_unmerged: true, ..Default::default() })),
        id: TypeId(alloc_type_id_block(1)),
    })
}

fn module(name: &str, functions: Vec<Function>, types: Vec<Arc<TypeDesc>>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    Module::new(crate::zpkg::image::ModuleData {
        name: name.into(),
        string_pool: vec![],
        classes: vec![],
        func_index,
    }, functions, types.into_iter().map(|t| (t.name.clone(), t)).collect())
}

fn register_lazy_fn(ctx: &VmContext, f: Function) -> Arc<Function> {
    let f = Arc::new(f);
    let mut state = ctx.core.loader.lazy_loader.write();
    assert!(state.as_mut().unwrap().insert_function(f.name.clone(), Arc::clone(&f)));
    f
}

fn register_lazy_type(ctx: &VmContext, td: &Arc<TypeDesc>) {
    let mut state = ctx.core.loader.lazy_loader.write();
    state.as_mut().unwrap().insert_type(td.name.clone(), Arc::clone(td));
}

/// `new Pkg.Foo()` with both the class and its ctor in a lazily loaded package.
fn lazy_pkg_ctx() -> (std::pin::Pin<Box<VmContext>>, Arc<TypeDesc>, Arc<Function>) {
    let ctx = VmContext::with_module(module("Entry", vec![ctor("Entry.Other..ctor$0", 1)], vec![]));
    ctx.loader().install_lazy_loader(None, 0);
    let td = class("Pkg.Foo", false);
    register_lazy_type(&ctx, &td);
    let f = register_lazy_fn(&ctx, ctor("Pkg.Foo..ctor$0", 1));
    (ctx, td, f)
}

fn ctor_of<'a>(r: &Result<Option<(&'a Function, Option<usize>)>, Value>) -> Option<(*const Function, Option<usize>)> {
    match r {
        Ok(c) => c.map(|(f, id)| (f as *const Function, id)),
        Err(_) => panic!("unexpected exception"),
    }
}

/// Class and ctor from a lazily loaded package enter the site cache as the loader's
/// descriptor and the ctor's `FnId`; the hit reads them back without any name lookup —
/// after the loader forgets both names, the site still resolves.
#[test]
fn lazy_class_and_ctor_are_cached_by_identity() {
    let (ctx, td, f) = lazy_pkg_ctx();
    let entry = Arc::clone(ctx.module().unwrap());
    let site = ObjNewSite::default();
    let s = site_for((&ctx).funcs(), &entry, Some(&site));
    assert!(s.is_some(), "entry module uses the cache");

    let got = resolve_class(&ctx, &entry, "Pkg.Foo", s).unwrap();
    assert!(Arc::ptr_eq(&got, &td));
    assert!(Arc::ptr_eq(site.class.get().expect("class cached"), &td));
    let mut holder = None;
    let r = resolve_ctor(&ctx, &entry, "Pkg.Foo", "Pkg.Foo..ctor$0", 1, true, s, &mut holder);
    let id = f.id.get().expect("registered").0 as usize;
    assert_eq!(ctor_of(&r), Some((Arc::as_ptr(&f), Some(id))));
    assert_eq!(site.ctor.load(Ordering::Relaxed), id as u32, "the lazy FnId is cached");

    // Fresh loader name space, seen from a context without a per-ctx lookup cache.
    ctx.loader().install_lazy_loader(None, 0);
    let ctx2 = VmContext::new_with_core(Arc::clone(&ctx.core));
    assert!(ctx2.loader().try_lookup_function("Pkg.Foo..ctor$0").is_none());
    assert!(ctx2.loader().try_lookup_type("Pkg.Foo").is_none());
    let s = site_for((&ctx2).funcs(), &entry, Some(&site));
    assert!(Arc::ptr_eq(&resolve_class(&ctx2, &entry, "Pkg.Foo", s).unwrap(), &td));
    let mut holder = None;
    let r = resolve_ctor(&ctx2, &entry, "Pkg.Foo", "Pkg.Foo..ctor$0", 1, true, s, &mut holder);
    assert_eq!(ctor_of(&r), Some((Arc::as_ptr(&f), Some(id))), "hit by FnId");
}

/// The interpreter's `ObjNew` end to end: allocates the cached class and runs the cached
/// ctor — also once neither name resolves any more.
#[test]
fn interp_obj_new_hits_the_site_cache() {
    use z42_abi::component::ComponentInterface;
    use z42_rs::engine::layout::NativeFrame;
    use z42_rs::engine::services::{AbiRegBuffer, ObjectService};
    use z42_abi::types::{AbiOpaqueSpan, AbiValue};
    let (ctx, td, _f) = lazy_pkg_ctx();
    let site = ObjNewSite::default();
    let obj_svc = unsafe {
        &*crate::exec::services::lookup(ObjectService::ID, ObjectService::VERSION)
            .expect("ObjectService")
            .cast::<ObjectService>()
    };
    let run = |ctx: &VmContext| {
        let mut regs = [Value::Null; 4];
        let mut nf = NativeFrame {
            regs: AbiRegBuffer { ptr: regs.as_mut_ptr().cast(), len: regs.len(), cap: regs.len() },
            ret: AbiValue::NULL,
            has_ret: 0,
            _pad: [0; 3],
            frame_id: 0,
            method_type_args: AbiOpaqueSpan::EMPTY,
        };
        let rc = unsafe {
            (obj_svc.obj_new_frame)(
                &mut nf,
                (ctx as *const VmContext).cast(),
                1,
                "Pkg.Foo".as_ptr(),
                "Pkg.Foo".len(),
                "Pkg.Foo..ctor$0".as_ptr(),
                "Pkg.Foo..ctor$0".len(),
                std::ptr::null(),
                0,
                crate::object::TypeArgs::empty().as_raw().cast(),
                (&site as *const ObjNewSite).cast(),
                1,
            )
        };
        assert_eq!(rc, 0);
        match regs[1] {
            Value::Object(rc) => assert!(std::ptr::eq(rc.type_desc(), td.as_ref())),
            other => panic!("expected an object, got {other:?}"),
        }
    };
    run(&ctx);
    ctx.loader().install_lazy_loader(None, 0);
    let ctx2 = VmContext::new_with_core(Arc::clone(&ctx.core));
    run(&ctx2);
}

/// An entry-module ctor caches its `module.functions` index (= its `FnId`).
#[test]
fn entry_ctor_payload_is_its_index() {
    let td = class("Entry.Foo", false);
    let ctx = VmContext::with_module(module(
        "Entry", vec![ctor("Entry.Other..ctor$0", 1), ctor("Entry.Foo..ctor$0", 1)], vec![Arc::clone(&td)],
    ));
    let entry = Arc::clone(ctx.module().unwrap());
    let site = ObjNewSite::default();
    let s = site_for((&ctx).funcs(), &entry, Some(&site));
    assert!(Arc::ptr_eq(&resolve_class(&ctx, &entry, "Entry.Foo", s).unwrap(), &td));
    let mut holder = None;
    let r = resolve_ctor(&ctx, &entry, "Entry.Foo", "Entry.Foo..ctor$0", 1, true, s, &mut holder);
    assert_eq!(ctor_of(&r), Some((&entry.functions[1] as *const Function, Some(1))));
    assert_eq!(site.ctor.load(Ordering::Relaxed), 1);
    assert_eq!(entry.functions[1].id.get(), Some(FnId(1)));
}

/// A ctor whose signature cannot take the call throws and is never cached.
#[test]
fn arity_mismatch_is_not_cached() {
    let (ctx, _td, _f) = lazy_pkg_ctx();
    let entry = Arc::clone(ctx.module().unwrap());
    let site = ObjNewSite::default();
    let s = site_for((&ctx).funcs(), &entry, Some(&site));
    let mut holder = None;
    let r = resolve_ctor(&ctx, &entry, "Pkg.Foo", "Pkg.Foo..ctor$0", 2, true, s, &mut holder);
    assert!(r.is_err(), "wrong arity throws");
    assert_eq!(site.ctor.load(Ordering::Relaxed), UNRESOLVED);
}

/// A class without a ctor: the site remembers it and stops resolving until a function is
/// registered — then the ctor that appeared is found and cached.
#[test]
fn ctorless_site_resolves_again_after_a_registration() {
    let (ctx, _td, _f) = lazy_pkg_ctx();
    let entry = Arc::clone(ctx.module().unwrap());
    let site = ObjNewSite::default();
    let s = site_for((&ctx).funcs(), &entry, Some(&site));
    let mut holder = None;
    let r = resolve_ctor(&ctx, &entry, "Pkg.Bar", "Pkg.Bar..ctor$0", 1, false, s, &mut holder);
    assert_eq!(ctor_of(&r), None);
    // The registration mark is process-global (parallel tests bump it), so check that the
    // site recorded a proof rather than that it still hits.
    assert_ne!(site.ctorless.load(Ordering::Relaxed), 0, "proved ctorless");

    let bar = register_lazy_fn(&ctx, ctor("Pkg.Bar..ctor$0", 1));
    let mut holder = None;
    let r = resolve_ctor(&ctx, &entry, "Pkg.Bar", "Pkg.Bar..ctor$0", 1, false, s, &mut holder);
    let id = bar.id.get().unwrap().0 as usize;
    assert_eq!(ctor_of(&r), Some((Arc::as_ptr(&bar), Some(id))));
    assert_eq!(site.ctor.load(Ordering::Relaxed), id as u32);
}

#[test]
fn fallback_ctor_preparation_does_not_settle_a_later_declaration() {
    let ctx = VmContext::with_module(module("Entry", vec![ctor("Local..ctor$0", 1)], vec![]));
    ctx.loader().install_lazy_loader(None, 0);
    let entry = Arc::clone(ctx.module().unwrap());
    let site = ObjNewSite::default();
    let prepare = |td: &TypeDesc| {
        let mut holder = None;
        prepare_ctor(&ctx, &entry, td, "Local", "Local..ctor$0", 1, true, Some(&site), &mut holder)
            .unwrap().is_some()
    };
    let fallback = resolve_class(&ctx, &entry, "Local", Some(&site)).unwrap();
    assert!(prepare(&fallback));
    assert!(site.class.get().is_none());
    assert_eq!(site.plain_alloc_meta.load(Ordering::Acquire), 0);
    assert_eq!(site.init_ready.load(Ordering::Acquire), 0);

    let real = class("Local", false);
    register_lazy_type(&ctx, &real);
    let resolved = resolve_class(&ctx, &entry, "Local", Some(&site)).unwrap();
    assert!(Arc::ptr_eq(&resolved, &real));
    assert!(prepare(&resolved));
    assert_ne!(site.init_ready.load(Ordering::Acquire), 0);
    assert_eq!(
        ObjNewSite::unpack_plain_alloc_meta(site.plain_alloc_meta.load(Ordering::Acquire)),
        ctx.heap().plain_object_alloc_meta(&real),
    );
}

#[test]
fn entry_fallback_is_shared_by_workers_until_namespace_reload() {
    let ctx = VmContext::with_module(module("Entry", vec![], vec![]));
    ctx.loader().install_lazy_loader(None, 0);
    let worker = VmContext::new_with_core(Arc::clone(ctx.core()));
    let entry = ctx.module().unwrap();
    let resolve = |vm: &VmContext| resolve_class(vm, entry, "Local", None).unwrap();
    let before = ctx.types().len();
    let old = resolve(&ctx);
    assert!(Arc::ptr_eq(&old, &resolve(&worker)));
    assert_eq!(ctx.types().len(), before + 1);
    ctx.loader().install_lazy_loader(None, 0);
    let new = resolve(&worker);
    assert_ne!(old.id, new.id);
    assert!(Arc::ptr_eq(&new, &resolve(&ctx)));
    assert_eq!(ctx.types().len(), before + 2);
    assert!(ctx.types().is_current(&old));
}

/// Neither a fallback nor a descriptor whose base never merged enters the site cache.
#[test]
fn fallback_and_unmerged_descriptors_are_not_cached() {
    let ctx = VmContext::with_module(module(
        "Entry", vec![ctor("Entry.Other..ctor$0", 1)], vec![class("Entry.Half", true)],
    ));
    ctx.loader().install_lazy_loader(None, 0);
    let entry = Arc::clone(ctx.module().unwrap());

    let site = ObjNewSite::default();
    let s = site_for((&ctx).funcs(), &entry, Some(&site));
    let td = resolve_class(&ctx, &entry, "Local", s).expect("fallback for a dotless local class");
    assert_eq!(td.name, "Local");
    assert!(site.class.get().is_none(), "fallback descriptor not cached");

    let site = ObjNewSite::default();
    let s = site_for((&ctx).funcs(), &entry, Some(&site));
    assert!(resolve_class(&ctx, &entry, "Entry.Half", s).is_err(), "missing base throws");
    assert!(site.class.get().is_none());
}

/// Against a module that is not the VM's entry module the cache is bypassed: resolution
/// works by name and nothing is stored (a lazy ctor's `FnId` may equal a module index).
#[test]
fn non_entry_module_never_uses_the_cache() {
    let ctx = VmContext::new();
    ctx.loader().install_lazy_loader(None, 0);
    let td = class("Pkg.Foo", false);
    register_lazy_type(&ctx, &td);
    let f = register_lazy_fn(&ctx, ctor("Pkg.Foo..ctor$0", 1));
    let m = module("M", vec![ctor("M.Other..ctor$0", 1)], vec![]);
    let site = ObjNewSite::default();
    let s = site_for((&ctx).funcs(), &m, Some(&site));
    assert!(s.is_none());
    assert!(Arc::ptr_eq(&resolve_class(&ctx, &m, "Pkg.Foo", s).unwrap(), &td));
    let mut holder = None;
    let r = resolve_ctor(&ctx, &m, "Pkg.Foo", "Pkg.Foo..ctor$0", 1, true, s, &mut holder);
    assert_eq!(ctor_of(&r), Some((Arc::as_ptr(&f), None)));
    assert!(site.class.get().is_none());
    assert_eq!(site.ctor.load(Ordering::Relaxed), UNRESOLVED);
}

/// The resolver pre-fills an entry-module site from what is registered: the registry's
/// class and the ctor's `FnId` (lazily loaded ones included).
#[test]
fn resolver_prefills_registered_class_and_ctor() {
    let new_foo = Instruction::ObjNew(Box::new(ObjNewInsn {
        dst: 1, class_name: "Entry.Foo".into(), ctor_name: "Pkg.Foo..ctor$0".into(),
        args: Box::new([]), type_args: Box::new([]), stack_alloc: false, ctor_known: true,
    }));
    let td = class("Entry.Foo", false);
    let ctx = VmContext::with_module(module(
        "Entry", vec![func("Entry.Main", 0, vec![new_foo])], vec![Arc::clone(&td)],
    ));
    ctx.loader().install_lazy_loader(None, 0);
    let f = register_lazy_fn(&ctx, ctor("Pkg.Foo..ctor$0", 1));
    let entry = Arc::clone(ctx.module().unwrap());
    crate::metadata::resolve::resolve_function_tokens(&entry.functions[0], &entry, &ctx.resolve_services());
    let r = entry.functions[0].resolved.get().unwrap();
    assert_eq!(r.obj_new.len(), 1);
    assert!(Arc::ptr_eq(r.obj_new[0].class.get().expect("prefilled"), &td));
    assert_eq!(r.obj_new[0].ctor.load(Ordering::Relaxed), f.id.get().unwrap().0);
}

#[test]
fn allocation_and_lookup_use_the_same_completed_declaration() {
    let ctx = VmContext::with_module(module(
        "Entry", vec![ctor("Entry.Other..ctor$0", 1)], vec![class("Entry.Child", true)],
    ));
    ctx.loader().install_lazy_loader(None, 0);
    let mut completed = class("Entry.Child", false);
    Arc::make_mut(&mut completed).id = ctx.module().unwrap().type_registry["Entry.Child"].id;
    register_lazy_type(&ctx, &completed);
    ctx.types().publish(&completed);
    let resolved = ctx.loader().resolve_type("Entry.Child").unwrap();
    let allocated = resolve_class(&ctx, ctx.module().unwrap(), "Entry.Child", None).unwrap();
    assert!(Arc::ptr_eq(&resolved, &completed));
    assert!(Arc::ptr_eq(&allocated, &completed));
}

#[test]
fn unresolved_base_cannot_be_repaired_by_an_unrelated_same_name_type() {
    let ctx = VmContext::new();
    ctx.loader().install_lazy_loader(None, 0);
    let local = class("Pkg.Child", true);
    let unrelated = class("Pkg.Child", false);
    assert_ne!(local.id, unrelated.id);
    register_lazy_type(&ctx, &unrelated);
    let resolved = ctx.loader().resolve_declaration("Pkg.Child", Some(&local)).unwrap();
    assert!(Arc::ptr_eq(&resolved, &local));
}

// A module may still hold the descriptor published before its base was loaded.
fn completed_declaration_context() -> (std::pin::Pin<Box<VmContext>>, Arc<TypeDesc>) {
    let ctx = VmContext::with_module(module("Entry", vec![], vec![class("Pkg.Error", true)]));
    ctx.loader().install_lazy_loader(None, 0);
    let mut complete = class("Pkg.Error", false);
    let td = Arc::make_mut(&mut complete);
    td.id = ctx.module().unwrap().type_registry["Pkg.Error"].id;
    td.fields.push(crate::object::FieldSlot {
        name: "Message".into(), type_tag: "str".into(), visibility: 0,
    });
    td.field_index.insert("Message".to_owned(), 0);
    td.cold = Some(Box::new(TypeDescCold {
        static_fields: vec![crate::zpkg::ir::FieldDesc {
            name: "Count".into(), type_tag: "int".into(), visibility: 0, attributes: Box::new([]),
        }].into(),
        ..Default::default()
    }));
    register_lazy_type(&ctx, &complete);
    ctx.types().publish(&complete);
    (ctx, complete)
}

#[test]
fn completed_declaration_supplies_inherited_exception_slots() {
    let (ctx, complete) = completed_declaration_context();
    let value = crate::exec::exception::make_stdlib_exception(
        &ctx, ctx.module().unwrap(), "Pkg.Error", "detail".into(),
    ).unwrap();
    let crate::object::Value::Object(obj) = value else { panic!("expected an exception") };
    assert_eq!(obj.type_desc().id, complete.id);
    assert!(matches!(obj.borrow().field_value(0), crate::object::Value::Str(s) if s.as_str() == "detail"));
}

#[test]
fn completed_declaration_supplies_static_default() {
    use crate::exec::symbol_resolution::{verify_static_field, StaticNullVerdict};
    let (ctx, _) = completed_declaration_context();
    assert!(matches!(
        verify_static_field(&ctx, ctx.module().unwrap(), "Pkg.Error.Count"),
        StaticNullVerdict::Default(crate::object::Value::I64(0))
    ));
}

#[test]
fn completed_declaration_does_not_replace_an_unrelated_callers_type() {
    use crate::exec::symbol_resolution::{verify_static_field, StaticNullVerdict};
    let (ctx, complete) = completed_declaration_context();
    let local = class("Pkg.Error", true);
    assert_ne!(complete.id, local.id);
    let caller = module("Other", vec![], vec![local]);
    let error = crate::exec::exception::make_stdlib_exception(
        &ctx, &caller, "Pkg.Error", "private".into(),
    ).unwrap_err();
    assert!(error.to_string().contains("no `Message` field"));
    // The caller's base is still pending. Do not borrow the public Count field.
    assert!(matches!(verify_static_field(&ctx, &caller, "Pkg.Error.Count"), StaticNullVerdict::Ok));
}

#[test]
fn obj_new_site_caches_init_ready_epoch_and_borrows_type_desc() {
    let td = class("Entry.Plain", false);
    let ctx = VmContext::with_module(module(
        "Entry", vec![ctor("Entry.Plain..ctor$0", 1)], vec![Arc::clone(&td)],
    ));
    let entry = Arc::clone(ctx.module().unwrap());
    let site = ObjNewSite::default();
    let s = site_for((&ctx).funcs(), &entry, Some(&site));

    // First resolution caches the descriptor on `site.class`.
    let first = resolve_class_ref(&ctx, &entry, "Entry.Plain", s).unwrap();
    assert!(matches!(first, ResolvedClass::Owned(_)));
    let mut holder = None;
    let _ = prepare_ctor(&ctx, &entry, first.as_type_desc(), "Entry.Plain", "Entry.Plain..ctor$0", 1, true, s, &mut holder).unwrap();
    let epoch = ctx.core().runtime().cctors.barrier_epoch();
    assert_eq!(site.init_ready.load(Ordering::Acquire), epoch);

    // Subsequent resolution borrows `&Arc<TypeDesc>` and allocates with zero Arc refcount traffic.
    let count_before = Arc::strong_count(&td);
    let second = resolve_class_ref(&ctx, &entry, "Entry.Plain", s).unwrap();
    assert!(matches!(second, ResolvedClass::Borrowed(_)));
    assert_eq!(Arc::strong_count(&td), count_before);
    let obj = alloc_heap_instance_resolved(&ctx, &entry, "Entry.Plain", second, crate::object::TypeArgs::empty()).unwrap();
    assert!(matches!(obj, crate::object::Value::Object(_)));
    assert_eq!(Arc::strong_count(&td), count_before, "heap object borrows TypeDesc without bumping Arc strong count");

    // Registering a new cctor bumps barrier_epoch, invalidating `site.init_ready`.
    ctx.core().runtime().cctors.register("Other.Init", "Other.Init.$cctor");
    assert_ne!(ctx.core().runtime().cctors.barrier_epoch(), site.init_ready.load(Ordering::Acquire));
}

#[test]
fn obj_new_site_settles_for_a_class_without_cctor_while_another_cctor_is_pending() {
    let td = class("Entry.Plain", false);
    let ctx = VmContext::with_module(module(
        "Entry", vec![ctor("Entry.Plain..ctor$0", 1)], vec![Arc::clone(&td)],
    ));
    let entry = Arc::clone(ctx.module().unwrap());
    // A static constructor elsewhere that has not run keeps the global pending gate open.
    ctx.core().runtime().cctors.register("Other.Init", "Other.Init.$cctor");
    assert!(ctx.core().runtime().cctors.any_pending());

    let site = ObjNewSite::default();
    let s = site_for((&ctx).funcs(), &entry, Some(&site));
    let resolved = resolve_class_ref(&ctx, &entry, "Entry.Plain", s).unwrap();
    let mut holder = None;
    let _ = prepare_ctor(&ctx, &entry, resolved.as_type_desc(), "Entry.Plain", "Entry.Plain..ctor$0", 1, true, s, &mut holder).unwrap();
    let epoch = ctx.core().runtime().cctors.barrier_epoch();
    assert_ne!(epoch, 0);
    assert_eq!(site.init_ready.load(Ordering::Acquire), epoch);
}

#[test]
fn shared_new_never_uses_a_host_constructor_or_silently_drops_a_known_one() {
    use crate::metadata::{private_dispatch::shared_constructor, private_imports::SharedTarget};
    use crate::object::identity::AssemblyId;
    let name = "Pkg.Foo";
    let ctor_name = "Pkg.Foo.Foo$0";
    let host = module("Host", vec![ctor(ctor_name, 1)], vec![class(name, false)]);
    let ctx = VmContext::with_module(host);
    let td = class(name, false);
    let assembly = ctx.loader().load_reflection_fixture(module("Lib", vec![], vec![td.clone()]));
    let target = SharedTarget { assembly, module: ctx.loader().assembly_module(assembly).unwrap() };
    let mut caller = module("Caller", vec![], vec![]);
    caller.prepare_private_statics(AssemblyId(23));
    assert!(shared_constructor(&caller, name, ctor_name, 0, false).is_err());
    let imports = &mut caller.private.as_mut().unwrap().imports;
    imports.bind("lib.zpkg".into(), target, Value::Null);
    imports.fixture_symbol("lib.zpkg", name);
    let bound = shared_constructor(&caller, name, ctor_name, 0, false).unwrap();
    assert!(Arc::ptr_eq(bound.class, &td));
    assert!(bound.row.is_none());
    assert!(shared_constructor(&caller, name, ctor_name, 0, true).is_err());
    assert!(shared_constructor(&caller, name, ctor_name, 1, false).is_err());
}
