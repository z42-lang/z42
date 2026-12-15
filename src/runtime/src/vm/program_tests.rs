use super::program::{LoadOptions, LoadedProgram};
use crate::{
    loader::program::PackageSearch,
    zpkg::{self, BasicBlock, ExecMode, Instruction, Terminator},
    object::Value,
    pal::fs::MemoryFs,
    vm::VmContext, metadata::Module,
};
use std::sync::Arc;

fn program(mode: ExecMode, throws: bool) -> LoadedProgram {
    let function = zpkg::ir::Function {
        name: "Demo.Main".into(),
        param_count: 0,
        ret_type: "long".into(),
        exec_mode: mode,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![Instruction::ConstI64 { dst: 0, val: 42 }],
            terminator: if throws {
                Terminator::Throw { reg: 0 }
            } else {
                Terminator::Ret { reg: Some(0) }
            },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xff,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: None,
    };
    let mut module = Module::from_ir(zpkg::ir::Module {
        name: "Demo".into(),
        string_pool: Vec::new(),
        classes: Vec::new(),
        functions: vec![function],
        func_index: Default::default(),
    });
    crate::loader::build_block_indices(&mut module);
    crate::loader::package::build_func_index(&mut module);
    let ctx = VmContext::with_module(module);
    crate::vm::assembly::resolve_tokens(&ctx, ctx.module().unwrap());
    LoadedProgram::new(ctx, mode, Some("Demo.Main".into())).unwrap()
}

use crate::loader::test_support::empty_zbc;
const PACKED_FIXTURE: &[u8] =
    include_bytes!("../../../compiler/z42.package/tests/fixtures/zpkg-format/packed-minimal/source.zpkg");

#[test]
fn file_and_bytes_share_preparation_and_preserve_input_errors() {
    let bytes = empty_zbc();
    let fs = Arc::new(MemoryFs::new());
    fs.mount("/app.zbc", bytes.clone());
    let options = || LoadOptions {
        mode: ExecMode::Interp,
        vfs: fs.clone(),
        ..Default::default()
    };
    let file = LoadedProgram::load_file("/app.zbc", options()).unwrap();
    let memory = LoadedProgram::load_bytes(&bytes, options()).unwrap();
    assert_eq!(file.module().name, memory.module().name);
    assert_eq!(
        file.module().functions.len(),
        memory.module().functions.len()
    );
    assert!(file
        .run_entry(None)
        .unwrap_err()
        .to_string()
        .contains("no entry point"));
    assert!(LoadedProgram::load_bytes(b"bad", options()).is_err());
    assert!(LoadedProgram::load_file("/absent.zbc", options()).is_err());
}

#[test]
fn file_loads_register_the_entry_directory_for_private_native_libraries() {
    let fs = Arc::new(MemoryFs::new());
    fs.mount("/app.zbc", empty_zbc());
    let options = || LoadOptions {
        mode: ExecMode::Interp,
        vfs: fs.clone(),
        ..Default::default()
    };
    let file = LoadedProgram::load_file("/app.zbc", options()).unwrap();
    assert_eq!(
        file.context().loader().native_loading().program_dirs,
        [std::path::absolute("/").unwrap()]
    );
    let memory = LoadedProgram::load_bytes(&empty_zbc(), options()).unwrap();
    assert!(memory.context().loader().native_loading().program_dirs.is_empty());
}

#[test]
fn repeated_invocations_preserve_static_state_and_validate_entries_and_arguments() {
    let program = program(ExecMode::Interp, false);
    assert_eq!(
        program.invoke("Demo::Main", &[]).unwrap(),
        Some(Value::I64(42))
    );
    program
        .context()
        .statics().set_named("Demo.sentinel", Value::I64(91))
        .unwrap();
    program.run_entry(None).unwrap();
    assert_eq!(
        program.context().statics().get_named("Demo.sentinel"),
        Value::I64(91)
    );
    assert!(program.invoke("missing", &[]).is_err());
    assert!(program
        .invoke("Demo.Main", &[Value::I64(1)])
        .unwrap_err()
        .to_string()
        .contains("arg-count-mismatch"));
    let other = self::program(ExecMode::Interp, false);
    assert_eq!(other.context().statics().get_named("Demo.sentinel"), Value::Null);
}

#[test]
fn interpreted_exceptions_are_reported_by_the_program() {
    let program = program(ExecMode::Interp, true);
    assert!(program
        .invoke("Demo.Main", &[])
        .unwrap_err()
        .to_string()
        .contains("uncaught exception"));
}

#[cfg(all(feature = "interp", not(target_arch = "wasm32")))]
#[test]
fn closing_programs_retires_timer_workers_and_isolates_cancellation_callbacks() {
    use std::time::{Duration, Instant};

    let mut first_node = None;
    for generation in 1..=8 {
        let throws = generation % 2 == 0;
        let program = program(ExecMode::Interp, throws);
        let core = program.context().core();
        let rt = &core.exec().task_runtime;
        let weak_core = Arc::downgrade(core);
        let weak_rt = Arc::downgrade(rt);
        let weak_driver = Arc::downgrade(rt.timer_driver());

        // Reuse the numeric target in every VM, but tag callbacks by generation.
        let node = rt.new_cancel_node(0);
        assert_eq!(*first_node.get_or_insert(node), node);
        assert_eq!(rt.pop_fired_callback(), 0);
        assert!(rt.cancellation().register_callback(node, generation));
        rt.schedule_cancel_after(node, 60_000);
        let worker = rt.timer_driver().worker.lock().take().expect("timer worker started");
        assert!(!worker.is_finished());

        let result = program.invoke("Demo.Main", &[]);
        if throws {
            assert!(result.unwrap_err().to_string().contains("uncaught exception"));
        } else {
            assert_eq!(result.unwrap(), Some(Value::I64(42)));
        }
        assert!(!rt.cancellation().is_canceled(node));
        if generation % 4 < 2 {
            // Leave the callback queued on purpose when closing this VM.
            assert_eq!(rt.cancel_node_cascade(node), vec![generation]);
        }
        drop(program);

        let deadline = Instant::now() + Duration::from_secs(5);
        while !worker.is_finished() {
            assert!(Instant::now() < deadline, "timer worker outlived VM {generation}");
            std::thread::yield_now();
        }
        worker.join().unwrap();
        assert!(weak_core.upgrade().is_none());
        assert!(weak_rt.upgrade().is_none());
        assert!(weak_driver.upgrade().is_none());
    }
}

#[test]
fn unsupported_mode_fails_before_execution() {
    let program = program(ExecMode::Aot, false);
    assert!(program
        .run_entry(None)
        .unwrap_err()
        .to_string()
        .contains("AOT mode is not implemented"));
}

#[cfg(not(all(feature = "jit", z42_jit_supported)))]
#[test]
fn jit_request_is_rejected_without_the_feature() {
    let program = program(ExecMode::Jit, false);
    assert!(program
        .run_entry(None)
        .unwrap_err()
        .to_string()
        .contains("JIT backend unavailable"));
}

#[test]
fn file_resolver_supplies_the_prelude_by_file_name() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Resolver(AtomicUsize);
    impl crate::loader::FileResolver for Resolver {
        fn resolve(&self, name: &str, kind: crate::loader::FileKind) -> anyhow::Result<Option<Vec<u8>>> {
            assert_eq!(name, "z42.core.zpkg");
            assert_eq!(kind, crate::loader::FileKind::Zpkg);
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(Some(PACKED_FIXTURE.to_vec()))
        }
    }
    let resolver = Arc::new(Resolver(AtomicUsize::new(0)));
    let options = LoadOptions {
        mode: ExecMode::Interp,
        file_resolver: Some(resolver.clone()),
        ..Default::default()
    };
    let program = LoadedProgram::load_bytes(&empty_zbc(), options).unwrap();
    assert!(program.module().functions.is_empty());
    assert_eq!(resolver.0.load(Ordering::Relaxed), 1);
    assert!(program.context().loader().search_dirs_snapshot().is_empty());
}

#[test]
fn fatal_error_keeps_the_report_for_the_cli_adapter() {
    use crate::exec::stack_guard;
    let program = program(ExecMode::Interp, false);
    let _ = stack_guard::fatal_error(program.context(), "host fatal regression");
    let error = program.run_entry(None).unwrap_err();
    assert!(error.to_string().contains("host fatal regression"));
    assert!(stack_guard::take_report(program.context())
        .unwrap()
        .contains("host fatal regression"));
}

#[test]
fn startup_keeps_the_decoded_type_layout() {
    let decoded = crate::loader::decode_program_bytes(PACKED_FIXTURE).unwrap();
    let (name, descriptor) = decoded.module.type_registry.iter().next().unwrap();
    let name = name.clone();
    let descriptor = Arc::clone(descriptor);

    let prepared = crate::loader::prepare_startup(
        decoded, None, Some("demo.minimal.zpkg"), &MemoryFs::new(),
        PackageSearch::default(), None, false, None, crate::loader::FUSION_INPUTS,
    ).unwrap();

    assert!(Arc::ptr_eq(&prepared.module.type_registry[&name], &descriptor));
}

#[test]
fn malformed_selected_eager_dependency_fails_during_load() {
    let fs = Arc::new(MemoryFs::new());
    fs.mount(std::path::Path::new("/libs").join("broken.zpkg").to_str().unwrap(), b"broken dependency".to_vec());
    let mut decoded = crate::loader::decode_program_bytes(&empty_zbc()).unwrap();
    decoded.dependencies.push(zpkg::format::ZpkgDep {
        file: "broken.zpkg".into(), symbols: Vec::new(),
    });
    let error = crate::loader::prepare_startup(
        decoded, None, None, &*fs,
        PackageSearch { dirs: vec!["/libs".into()], ..Default::default() }, None, true, None,
        crate::loader::FUSION_INPUTS,
    )
    .err()
    .expect("must reject a corrupt dependency");
    assert!(format!("{error:#}").contains("broken.zpkg"));
}

/// The session image cache shares decoded definitions across programs (the
/// C# ALC "already loaded ⇒ shared" rule): identical decoded content loaded
/// twice through one cache decodes exactly once and hands every program a
/// shallow view whose function-definition `Arc`s are pointer-equal.
#[test]
fn session_cache_shares_definitions_between_programs() {
    use crate::zpkg::ir::{self, Instruction};
    fn decoded() -> crate::loader::DecodedProgram {
        let module = crate::metadata::Module::from_ir(ir::Module {
            name: "Shared".into(),
            string_pool: vec!["constant".into()],
            classes: Vec::new(),
            functions: vec![ir::Function {
                name: "Shared.Main".into(),
                param_count: 0,
                ret_type: "void".into(),
                exec_mode: ir::ExecMode::Interp,
                blocks: vec![ir::BasicBlock {
                    label: "entry".into(),
                    instructions: vec![Instruction::ConstI64 { dst: 0, val: 7 }],
                    terminator: ir::Terminator::Ret { reg: Some(0) },
                }],
                is_static: true,
                visibility: 0,
                method_flags: 0,
                min_arg: 0,
                params_from: 0xff,
                max_reg: 0,
                cold: None,
                reg_types: Box::new([]),
                block_index: Default::default(),
                branch_targets: Vec::new(),
                frame_meta: None,
            }],
            func_index: Default::default(),
        });
        crate::loader::DecodedProgram {
            module,
            entry_hint: None,
            dependencies: Vec::new(),
            import_namespaces: vec!["Shared".into()],
            impl_pairs: Vec::new(),
            package_name: Some("shared_fixture".into()),
            content_id: None,
        }
    }
    let cache = crate::loader::ImageCache::default();
    let id = crate::loader::content_id(b"identical-bytes");
    let decode = || Ok::<_, anyhow::Error>(decoded());
    let first = cache.program_for(&id, decode).expect("first decode");
    let second = cache.program_for(&id, decode).expect("second load shares the decode");
    assert_eq!(cache.len(), 1, "identical content decodes exactly once per session");
    assert_eq!(first.module.functions.len(), second.module.functions.len());
    for (fa, fb) in first.module.functions.iter().zip(second.module.functions.iter()) {
        assert!(
            std::sync::Arc::ptr_eq(&fa.shared_definition(), &fb.shared_definition()),
            "definitions must be Arc-shared between programs of one session"
        );
    }
    // Metadata survives the hit path intact (resolver/dep loops depend on it).
    assert_eq!(second.import_namespaces, vec!["Shared".to_string()]);
    assert_eq!(second.package_name.as_deref(), Some("shared_fixture"));
}

/// A VM built for a host session writes `Console` output to the session's sinks from every
/// thread that runs it — the thread that invoked it and the threads it spawned — and a slot
/// replaced after loading takes effect for that VM.
#[test]
fn every_thread_of_a_vm_writes_the_host_sinks() {
    use crate::corelib::io::typed::{eprintln, println};
    use crate::pal::console::{HostSinks, OutputSink};
    let received = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorder = || {
        let received = std::sync::Arc::clone(&received);
        OutputSink::rust(move |bytes: &[u8]| received.lock().unwrap().extend_from_slice(bytes))
    };
    let sinks = HostSinks::new(Some(recorder()), Some(recorder()));
    let bytes = crate::loader::test_support::empty_zbc();
    let cache = crate::loader::ImageCache::default();
    let program = LoadedProgram::load_named_bytes_with_cache(&bytes, None, LoadOptions { mode: ExecMode::Interp, ..Default::default() }, &cache, &sinks)
        .expect("load");
    let ctx = program.context();
    let _ = println(ctx, &Value::I64(17)).unwrap();
    let _ = eprintln(ctx, &Value::I64(23)).unwrap();
    assert_eq!(&*received.lock().unwrap(), b"17\n23\n", "the invoking thread");

    let core = ctx.core_arc();
    std::thread::spawn(move || {
        let worker = VmContext::new_with_core(core);
        let _ = println(&worker, &Value::I64(29)).unwrap();
    })
    .join()
    .unwrap();
    assert_eq!(&*received.lock().unwrap(), b"17\n23\n29\n", "a thread the VM spawned");

    sinks.replace(false, None);
    let _ = println(ctx, &Value::I64(31)).unwrap();
    let _ = eprintln(ctx, &Value::I64(37)).unwrap();
    assert_eq!(&*received.lock().unwrap(), b"17\n23\n29\n37\n", "a replaced slot reaches a loaded VM");
}

/// A program decoded through the session cache carries its superinstruction tails on every
/// handout: the image shares the function definitions, and the per-VM side tables the decode
/// computed (the fused tails) do not travel with it. Without them a dependency package
/// registered straight from a cache handout runs unfused.
#[test]
fn cached_decodes_hand_out_functions_with_their_fused_tails() {
    let bytes = PACKED_FIXTURE;
    let cache = crate::loader::ImageCache::default();
    for round in 0..2 {
        let decoded = crate::loader::decode_program_bytes_cached(bytes, Some(&cache), crate::loader::FUSION_INPUTS)
            .expect("decode through the cache");
        assert!(!decoded.module.functions.is_empty(), "fixture carries functions");
        for f in &decoded.module.functions {
            assert_eq!(f.fused_tails.len(), f.blocks.len(), "round {round}: one tail slot per block");
        }
    }
    assert_eq!(cache.len(), 1, "the second round is a cache hit");
}

/// merge-retirement M1 (design §4): the no-eager-merge track registers the
/// decoded dependency packages per-package through the lazy loader instead of
/// merging them into the entry module — and the program still runs. The
/// fixture carries real stdlib dependencies (embedding hello), exercised on
/// the interp tier.
#[test]
#[cfg(feature = "z42-test-fixtures")]
fn no_eager_merge_track_registers_packages_and_runs() {
    let path = std::path::Path::new(env!("Z42_TEST_FIXTURE_DIR")).join("embedding_hello.zbc");
    let libs = std::path::PathBuf::from(env!("Z42_EMBEDDING_TEST_LIBS"));
    let program = LoadedProgram::load_file_with_package_search(
        path.to_str().unwrap(),
        PackageSearch { dirs: vec![libs], ..Default::default() },
        None,
        LoadOptions { mode: ExecMode::Interp, ..Default::default() },
    ).expect("no-eager-merge track loads");
    // The stdlib must NOT be merged into the entry module on this track: the
    // entry's own functions stay, cross-package calls resolve through the
    // global FuncTable on first dispatch.
    let module = program.module();
    assert!(
        !module.functions.iter().any(|f| f.name.starts_with("Std.")),
        "stdlib functions must live in their own packages, not the entry module"
    );
    let outcome = program.invoke("Embedding.Hello.Main", &[]);
    let value = outcome.expect("entry runs on the per-package track");
    // The fixture's Main is void: a clean Ok(None) IS the success proof here.
    assert!(value.is_none(), "embedding hello Main is void; got {value:?}");
}

/// Unit-level repro: drive `register_decoded_program` directly against a
/// fresh VM (bypassing prepare's VFS-driven collection) and assert the
/// dependency's function lands in the global FuncTable.
#[test]
fn no_eager_merge_unit_registration_lands_in_func_table() {
    use crate::zpkg::ir::{self, Instruction, Terminator};
    let dep = crate::loader::DecodedProgram {
        module: crate::metadata::Module::from_ir(ir::Module {
            name: "Dep".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            functions: vec![ir::Function {
                name: "Dep.Work".into(),
                param_count: 0,
                ret_type: "void".into(),
                exec_mode: ir::ExecMode::Interp,
                blocks: vec![ir::BasicBlock {
                    label: "entry".into(),
                    instructions: vec![Instruction::ConstI64 { dst: 0, val: 1 }],
                    terminator: Terminator::Ret { reg: Some(0) },
                }],
                is_static: true,
                visibility: 0,
                method_flags: 0,
                min_arg: 0,
                params_from: 0xff,
                max_reg: 0,
                cold: None,
                reg_types: Box::new([]),
                block_index: Default::default(),
                branch_targets: Vec::new(),
                frame_meta: None,
            }],
            func_index: Default::default(),
        }),
        entry_hint: None,
        dependencies: Vec::new(),
        import_namespaces: Vec::new(),
        impl_pairs: Vec::new(),
        package_name: Some("dep_pkg".into()),
        content_id: None,
    };
    let options = LoadOptions {
        mode: ExecMode::Interp,
        ..Default::default()
    };
    let program = LoadedProgram::load_bytes(&empty_zbc(), options).expect("loads");
    let ctx = program.context();
    ctx.loader().register_eager_program(dep).expect("registration runs");
    assert!(
        ctx.funcs().id_of("Dep.Work").is_some(),
        "registered dep function must be resolvable by name after explicit registration"
    );
}

#[test]
fn file_app_probes_directories_only_when_the_startup_adapter_supplies_them() {
    let vfs = Arc::new(MemoryFs::new());
    vfs.mount("/virtual/app.zbc", empty_zbc());
    let prelude = std::path::Path::new("/virtual").join("z42.core.zpkg");
    let mut mismatched = PACKED_FIXTURE.to_vec();
    mismatched[4..6].copy_from_slice(&zpkg::format::ZPKG_VERSION_MAJOR.wrapping_add(1).to_le_bytes());
    vfs.mount(prelude.to_str().unwrap(), mismatched);
    let options = || LoadOptions { mode: ExecMode::Interp, vfs: vfs.clone(), ..Default::default() };
    let program = LoadedProgram::load_file("/virtual/app.zbc", options()).unwrap();
    assert!(program.context().loader().search_dirs_snapshot().is_empty());
    let error = program.run_with_exit_report(|| program.run_entry(Some("Missing.Main"))).unwrap_err();
    assert!(error.to_string().contains("function `Missing.Main` not found"), "{error:#}");

    let error = LoadedProgram::load_file_with_package_search(
        "/virtual/app.zbc",
        PackageSearch { dirs: vec!["/virtual".into()], ..Default::default() },
        None,
        options(),
    ).err().expect("the desktop startup must load the prelude from the explicit directory");
    assert!(format!("{error:#}").contains("z42.core.zpkg"), "{error:#}");
}

#[test]
fn sdk_probing_diagnostics_belong_to_the_vm_and_its_workers() {
    use crate::exec::builtins::{exec_builtin, invoke_builtin};

    let vfs = Arc::new(MemoryFs::new());
    vfs.mount("/app.zbc", empty_zbc());
    let options = || LoadOptions { mode: ExecMode::Interp, vfs: vfs.clone(), ..Default::default() };
    let load = |probing_paths| {
        let config = crate::config::RuntimeConfig { probing_paths, ..Default::default() };
        let search = super::composition::resolve_package_search("/app.zbc", None, &*vfs, &config);
        LoadedProgram::load_file_with_package_search("/app.zbc", search, None, options()).unwrap()
    };
    let probe = |name| format!("${{Z42_HOME}}/__z42_test_missing_sdk_{}_{name}", std::process::id());
    let first_pattern = probe("first");
    let second_pattern = probe("second");
    let no_probe = load(Vec::new());
    let first = load(vec![first_pattern.clone().into()]);
    let second = load(vec![second_pattern.clone().into()]);
    let embedded = LoadedProgram::load_file("/app.zbc", options()).unwrap();

    fn check(ctx: &VmContext, pattern: Option<&str>) {
        let Value::Str(exception) = crate::exec::exception::make_missing_symbol_exception(
            ctx, ctx.module().unwrap(), "missing function".into(),
        ) else { panic!("fixture has no managed exception types") };
        let builtin = "__test_missing_sdk_builtin";
        let slice_error = exec_builtin(ctx, builtin, &[]).unwrap_err().to_string();
        let register_error = invoke_builtin(
            ctx, crate::object::tokens::UNRESOLVED, builtin, None, &[], &[],
        ).unwrap_err().to_string();
        let builtin_message = format!("Std.MissingSymbolException: unknown builtin `{builtin}`");
        for (message, base) in [
            (exception.to_string(), "missing function"),
            (slice_error, builtin_message.as_str()),
            (register_error, builtin_message.as_str()),
        ] {
            match pattern {
                Some(pattern) => {
                    assert_eq!(message.lines().next(), Some(base));
                    assert!(message.contains(&format!("\n  probing 路径 {pattern} 无法解析")), "{message}");
                    assert_eq!(message.lines().count(), 2, "{message}");
                }
                None => assert_eq!(message, base),
            }
        }
    }

    check(no_probe.context(), None);
    check(first.context(), Some(&first_pattern));
    check(second.context(), Some(&second_pattern));
    check(embedded.context(), None);
    let core = first.context().core_arc();
    std::thread::spawn(move || {
        let worker = VmContext::new_with_core(core);
        check(&worker, Some(&first_pattern));
    }).join().unwrap();
}

#[test]
fn exit_diagnostics_are_scoped_to_the_application_vm() {
    use std::{process::Command, sync::Arc};

    const CHILD: &str = "Z42_EXIT_DIAGNOSTICS_TEST_CHILD";
    let run = |vfs, search_dirs, file: &str, entry: Option<&str>, print_stats| {
        let program = LoadedProgram::load_file_with_package_search(
            file,
            PackageSearch { dirs: search_dirs, ..Default::default() },
            None,
            LoadOptions { mode: ExecMode::Interp, vfs, ..Default::default() },
        )?;
        program.configure_exit_report(print_stats, true);
        program.run_with_exit_report(|| program.run_entry(entry))
    };
    if let Ok(case) = std::env::var(CHILD) {
        if case == "exit" {
            let ctx = crate::vm::VmContext::new();
            crate::diagnostics::configure_exit_report(&ctx, true, true);
            crate::corelib::io::fs::typed::process_exit(&ctx, 37).unwrap();
            panic!("the managed exit builtin returned");
        }

        let vfs = Arc::new(crate::pal::fs::MemoryFs::new());
        vfs.mount("/empty.zbc", crate::loader::test_support::empty_zbc());
        let live_vms = crate::vm::vm_cores_snapshot().len();
        if case == "nested" {
            let outer = crate::vm::VmContext::new();
            crate::diagnostics::configure_exit_report(&outer, true, true);
            let _ = run(vfs, Vec::new(), "/empty.zbc", Some("Missing.Main"), false);
            super::composition::report_on_exit(&outer);
            super::composition::report_on_exit(&outer);
            return;
        }
        #[cfg(feature = "z42-test-fixtures")]
        if case == "return" {
            let fixture = include_bytes!(concat!(env!("Z42_TEST_FIXTURE_DIR"), "/embedding_hello.zbc"));
            let path =
                std::env::temp_dir().join(format!("z42-exit-report-{}.zbc", std::process::id()));
            std::fs::write(&path, fixture).unwrap();
            let result = run(
                crate::pal::fs::default_vfs(),
                vec![env!("Z42_EMBEDDING_TEST_LIBS").into()],
                path.to_str().unwrap(),
                Some("Embedding.Hello.Main"),
                true,
            );
            std::fs::remove_file(path).unwrap();
            result.unwrap();
        }
        if case == "error" {
            let _ = run(vfs.clone(), Vec::new(), "/empty.zbc", Some("Missing.Main"), false);
            let error = run(vfs.clone(), Vec::new(), "/empty.zbc", Some("Missing.Main"), true)
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("function `Missing.Main` not found"));
        }
        let _ = run(vfs, Vec::new(), "/empty.zbc", Some("Missing.Main"), true);
        assert_eq!(crate::vm::vm_cores_snapshot().len(), live_vms);
        return;
    }

    let cases = [
        ("error", 0, 2),
        ("exit", 37, 1),
        ("nested", 0, 1),
        #[cfg(feature = "z42-test-fixtures")]
        ("return", 0, 2),
    ];
    for (case, code, expected_reports) in cases {
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "vm::program_tests::exit_diagnostics_are_scoped_to_the_application_vm",
                "--nocapture",
            ])
            .env(CHILD, case)
            .env_remove("Z42_SAMPLE_HZ")
            .output()
            .unwrap();
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert_eq!(result.status.code(), Some(code), "{case}: {stderr}");
        assert!(
            !String::from_utf8_lossy(&result.stdout).contains("\"allocations\""),
            "{case}"
        );
        let reports: Vec<_> = stderr
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|report| report.get("allocations").is_some())
            .collect();
        assert_eq!(reports.len(), expected_reports, "{case}: {stderr}");
    }
}

// Place the compiled scenario beside its dependency packages, then run
// CALL_PROBE_FILE=... CALL_PROBE_ENTRY=... cargo test -p z42 --lib profile_interp_calls -- --ignored --nocapture
#[cfg(feature = "interp")]
#[test]
#[ignore = "requires a compiled interpreter scenario and entry name"]
fn profile_interp_calls() {
    let path = std::env::var("CALL_PROBE_FILE").unwrap();
    let entry = std::env::var("CALL_PROBE_ENTRY").unwrap();
    let options = LoadOptions { mode: ExecMode::Interp, ..Default::default() };
    let search = crate::vm::resolve_package_search(
        &path, std::path::Path::new(&path).parent(), &*options.vfs, crate::config::runtime_config(),
    );
    let program = LoadedProgram::load_file_with_package_search(&path, search, None, options).unwrap();
    let counts = crate::exec::interp::call_probe::measure(|| program.run_entry(Some(&entry)).unwrap());
    println!("{entry} {counts:?}");
}

#[test]
fn fatal_reports_follow_vm_identity_across_workers_and_entries() {
    use crate::exec::stack_guard;
    let first = program(ExecMode::Interp, false);
    let second = program(ExecMode::Interp, false);
    let worker = crate::vm::VmContext::new_with_core(std::sync::Arc::clone(&first.context().core));
    let _ = stack_guard::fatal_error(&worker, "first worker failure");
    let _ = stack_guard::fatal_error(second.context(), "second entry failure");
    let _ = stack_guard::fatal_error(first.context(), "later failure");
    let error = first.run_entry(None).unwrap_err().to_string();
    assert!(error.contains("first worker failure"), "{error}");
    assert!(!error.contains("second entry failure"));
    assert!(second.run_entry(None).unwrap_err().to_string().contains("second entry failure"));
    assert!(stack_guard::take_report(&worker).unwrap().contains("first worker failure"));
    assert!(stack_guard::take_report(first.context()).is_none());
    assert!(stack_guard::is_fatal(&worker));
    let _ = stack_guard::fatal_error(&worker, "after consumption");
    assert!(stack_guard::report(first.context()).is_none());
    assert!(stack_guard::take_report(second.context()).unwrap().contains("second entry failure"));
}
