use super::*;

#[test]
fn lookup_and_queue_drain_need_no_vm_heap_or_execution_engine() {
    static CATALOG: crate::metadata::builtin_catalog::BuiltinCatalog = crate::metadata::builtin_catalog::BuiltinCatalog::new(&[]);
    let metadata = crate::metadata::MetadataState::new(None, &CATALOG);
    let cache = crate::metadata::ThreadMetadataState::new();
    let state = crate::loader::LoaderState::new(Arc::new(crate::pal::fs::MemoryFs::new()));
    let loader = RuntimeLoader::new(&state, &metadata, &cache, &NoopLoadObserver);
    let seed = |id| {
        cache.cache_fn_lookup("Pkg.Run", Arc::new(function("Pkg.Run")));
        assert!(cache.queries().cached_inst_isa(3, id, 7, || Some(true)));
    };
    let check_reset = |id| {
        assert!(cache.cached_fn_lookup("Pkg.Run").is_none());
        assert_eq!(cache.query_cache_usage().inst_isa, Some((0, 0)));
        assert!(!cache.queries().cached_inst_isa(3, id, 7, || Some(false)));
    };
    seed(1);
    loader.install_lazy_loader(None, 0);
    check_reset(1);
    seed(2);
    assert!(loader.load_module_bytes_into_vm(b"invalid bytecode").is_err());
    check_reset(2);
    assert!(loader.try_lookup_function("Missing.Run").is_none());
    assert!(loader.try_lookup_type("Missing.Type").is_none());
    loader.enqueue_type_load("Missing.Type");
    assert!(!loader.type_load_drain_is_noop(&[]));
    loader.drain_pending_type_loads();
    assert!(loader.type_load_drain_is_noop(&[]));
    assert!(!metadata.cctors.any_pending());
    seed(3);
    loader.uninstall_lazy_loader();
    check_reset(3);
    assert!(state.lazy_loader.read().is_none());
}

#[test]
fn context_load_registers_a_private_assembly_and_rejects_inactive_contexts() {
    use crate::loader::contexts::{ContextLoadError, UnloadOutcome};

    static CATALOG: crate::metadata::builtin_catalog::BuiltinCatalog =
        crate::metadata::builtin_catalog::BuiltinCatalog::new(&[]);
    let fs = Arc::new(crate::pal::fs::MemoryFs::new());
    let decoded = include_bytes!(concat!(
        env!("Z42_RUNTIME_DIR"),
        "/../compiler/z42.package/tests/fixtures/zpkg-format/indexed-minimal/source.zbc"
    ));
    fs.mount("/fixtures/plugin.zbc", decoded.to_vec());
    let state = crate::loader::LoaderState::new(fs);
    let metadata = crate::metadata::MetadataState::new(None, &CATALOG);
    let cache = crate::metadata::ThreadMetadataState::new();
    let loader = RuntimeLoader::new(&state, &metadata, &cache, &NoopLoadObserver);
    loader.install_lazy_loader(None, 0);
    let context = loader.create_collectible_context("plugins");

    assert!(matches!(
        loader.load_context_program(context, "/missing.zbc", false, false, |_, _| Ok(None)),
        Err(ContextLoadError::Decode(_))
    ));
    let assembly = loader
        .load_context_program(context, "/fixtures/plugin.zbc", false, false, |_, _| Ok(None))
        .unwrap();
    assert_eq!(loader.assembly_name(assembly).as_deref(), Some("plugin"));
    assert_eq!(loader.context_assemblies(context), [assembly]);
    let functions = loader.assembly_function_names(assembly);
    assert!(!functions.is_empty());
    assert!(functions.iter().all(|name| loader.try_lookup_function(name).is_none()));

    let second = loader.load_context_program(context, "/fixtures/plugin.zbc", true, false, |_, _| Ok(None)).unwrap();
    let first_module = loader.active_plugin_module(assembly).unwrap();
    let second_module = loader.active_plugin_module(second).unwrap();
    assert!(!Arc::ptr_eq(&first_module, &second_module));
    assert!(Arc::ptr_eq(&second_module, &loader.assembly_module(second).unwrap()));
    let root = loader.load_context_program(crate::loader::contexts::ContextId::ROOT, "/fixtures/plugin.zbc", false, false, |_, _| Ok(None)).unwrap();
    assert!(loader.active_plugin_module(root).is_none());
    assert_eq!(loader.unload_context(context), UnloadOutcome::Marked);
    assert!(loader.active_plugin_module(assembly).is_none());
    assert!(loader.active_plugin_module(second).is_none());
    assert!(matches!(
        loader.load_context_program(context, "/missing.zbc", false, false, |_, _| Ok(None)),
        Err(ContextLoadError::Inactive)
    ));
    assert_eq!(loader.context_assemblies(context), [assembly, second]);
}

fn function(name: &str) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: 0,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: crate::zpkg::ir::ExecMode::Interp,
        blocks: vec![crate::zpkg::ir::BasicBlock {
            label: "entry".into(),
            instructions: Vec::new(),
            terminator: crate::zpkg::ir::Terminator::Ret { reg: None },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

#[test]
fn detached_bindings_cannot_shadow_or_release_the_next_generation() {
    let cache = crate::metadata::ThreadMetadataState::new();
    let old = Arc::new(function("Pkg.Run"));
    let witness = Arc::downgrade(&old);
    cache.cache_fn_lookup("Pkg.Run", old);
    let retired = NoopLoadObserver.invalidate_lookups(&cache);
    assert!(cache.cached_fn_lookup("Pkg.Run").is_none());
    assert!(witness.upgrade().is_some());
    let current = Arc::new(function("Pkg.Run"));
    cache.cache_fn_lookup("Pkg.Run", Arc::clone(&current));
    drop(retired);
    assert!(witness.upgrade().is_none());
    assert!(Arc::ptr_eq(&cache.cached_fn_lookup("Pkg.Run").unwrap(), &current));
}

/// A name the entry module defines resolves to that definition; one only a package has
/// registered resolves to the loaded handle; anything else resolves to nothing.
#[test]
fn named_function_prefers_the_entry_module_then_packages() {
    let entry = function("Entry.Run");
    let func_index = [("Entry.Run".to_string(), 0usize)].into_iter().collect();
    let module = crate::metadata::Module::new(
        crate::zpkg::image::ModuleData {
            name: "Entry".to_string(), string_pool: vec![], classes: vec![], func_index,
        },
        vec![entry],
        rustc_hash::FxHashMap::default(),
    );
    let ctx = crate::vm::VmContext::with_module(module);
    ctx.loader().install_lazy_loader(None, 0);
    let loaded = Arc::new(function("Pkg.Run"));
    ctx.core().loader().lazy_loader.write().as_mut().unwrap()
        .insert_function("Pkg.Run".to_string(), Arc::clone(&loaded));

    let NamedFunction::Entry(f) = ctx.loader().resolve_function("Entry.Run").unwrap() else {
        panic!("the entry module's own definition")
    };
    assert!(std::ptr::eq(f, &ctx.module().unwrap().functions[0]));
    let NamedFunction::Loaded(f) = ctx.loader().resolve_function("Pkg.Run").unwrap() else {
        panic!("the package's definition")
    };
    assert!(std::ptr::eq(&*f, &*loaded));
    assert!(ctx.loader().resolve_function("Missing.Run").is_none());
}

/// Race a namespace reader against repeated in-memory loads. Synchronize only
/// after the writer acquired the namespace so the probe excludes setup time.
#[test]
#[ignore = "namespace contention probe; run alone with --ignored --nocapture"]
fn namespace_read_wait_during_module_reload() {
    use crate::metadata::ThreadMetadataState;
    use std::{sync::Barrier, time::Instant};

    struct Probe(Barrier);
    impl LoaderHooks for Probe {
        fn loaded(&self, _: String, _: Option<u64>) {}
        fn invalidate_lookups(&self, local: &ThreadMetadataState) -> Vec<crate::metadata::RetiredLookups> {
            self.0.wait();
            vec![local.invalidate_all()]
        }
    }
    static CATALOG: crate::metadata::builtin_catalog::BuiltinCatalog =
        crate::metadata::builtin_catalog::BuiltinCatalog::new(&[]);
    let metadata = crate::metadata::MetadataState::new(None, &CATALOG);
    let cache = ThreadMetadataState::new();
    let state = crate::loader::LoaderState::new(
        Arc::new(crate::pal::fs::MemoryFs::new()),
    );
    let bytes = include_bytes!(concat!(
        env!("Z42_RUNTIME_DIR"),
        "/../compiler/z42.package/tests/fixtures/zpkg-format/indexed-minimal/source.zbc"
    ));
    RuntimeLoader::new(&state, &metadata, &cache, &NoopLoadObserver).install_lazy_loader(None, 0);
    let probe = Probe(Barrier::new(2));
    let loader = RuntimeLoader::new(&state, &metadata, &cache, &probe);
    let mut waits = Vec::new();
    let mut loads = Vec::new();
    for _ in 0..32 {
        let q = cache.queries();
        for id in 1..=16_384 {
            q.cached_type_param_elem(3, id, Some("Lib.Vector"), 0, || (None, None));
            q.cached_subclass(id, 7, || Some(false));
            q.cached_inst_isa(3, id, 7, || Some(false));
        }
        assert_eq!(cache.query_cache_usage().type_param_elem.unwrap().0, 16_384);
        let result = std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                probe.0.wait();
                let start = Instant::now();
                let guard = state.lazy_loader.read();
                let wait = start.elapsed();
                assert!(guard.is_some());
                assert_eq!(cache.query_cache_usage().type_param_elem, Some((0, 0)));
                wait
            });
            let start = Instant::now();
            let result = loader.load_module_bytes_into_vm(bytes);
            loads.push(start.elapsed());
            waits.push(reader.join().unwrap());
            result
        });
        result.unwrap();
    }
    waits.sort_unstable();
    loads.sort_unstable();
    println!("read wait p50={:?} p95={:?}, reload p50={:?} p95={:?}",
        waits[15], waits[30], loads[15], loads[30]);
}
