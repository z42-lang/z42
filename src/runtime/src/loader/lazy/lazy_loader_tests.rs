use super::*;
use super::resolve::namespace_prefix;
use crate::zpkg::ir::Instruction;
use std::path::PathBuf;

// ── namespace_prefix ──────────────────────────────────────────────────────────

#[test]
fn namespace_prefix_of_qualified_call() {
    assert_eq!(
        namespace_prefix("Std.IO.Console.WriteLine"),
        Some("Std.IO".to_string())
    );
    assert_eq!(
        namespace_prefix("Std.Text.StringBuilder.Append$1"),
        Some("Std.Text".to_string())
    );
}

#[test]
fn namespace_prefix_of_deep_call() {
    // "Std.Collections.Stack.Push" → "Std.Collections" (W1 routing key)
    assert_eq!(
        namespace_prefix("Std.Collections.Stack.Push"),
        Some("Std.Collections".to_string())
    );
}

#[test]
fn namespace_prefix_of_shallow_name() {
    assert_eq!(namespace_prefix("Assert.Equal"), Some("Assert".to_string()));
    assert_eq!(namespace_prefix("main"), None);
}

// ── candidates_for_namespace (strategy C routing) ────────────────────────────

fn fake_candidate(namespaces: &[&str]) -> ZpkgCandidate {
    ZpkgCandidate {
        file_path:  PathBuf::from("/does/not/matter"),
        namespaces: namespaces.iter().map(|s| s.to_string()).collect(),
    }
}

#[test]
fn candidates_routes_by_exact_namespace() {
    let loader = LazyLoader::new(
        Vec::new(),
        0,
        vec![
            ("a.zpkg".to_string(), fake_candidate(&["Std.IO"])),
            ("b.zpkg".to_string(), fake_candidate(&["Std.Collections"])),
        ],
        Vec::new(),
    );
    let matches = loader.candidates_for_namespace("Std.Collections");
    assert_eq!(matches, vec!["b.zpkg".to_string()]);
}

#[test]
fn candidates_routes_by_descendant_namespace() {
    // Querying `Std.Collections` should match a zpkg declaring
    // `Std.Collections.Generic` (descendant prefix match).
    let loader = LazyLoader::new(
        Vec::new(),
        0,
        vec![
            ("a.zpkg".to_string(), fake_candidate(&["Std.Collections.Generic"])),
            ("b.zpkg".to_string(), fake_candidate(&["Std.IO"])),
        ],
        Vec::new(),
    );
    let matches = loader.candidates_for_namespace("Std.Collections");
    assert_eq!(matches, vec!["a.zpkg".to_string()]);
}

/// W1 regression guard: two zpkgs legitimately share `Std.Collections`
/// (`z42.core` declares it for List/Dictionary; `z42.collections` declares
/// it for Queue/Stack). Both must be routed as candidates — no ambiguity
/// error at this layer.
#[test]
fn candidates_routes_multi_zpkg_sharing_namespace() {
    let loader = LazyLoader::new(
        Vec::new(),
        0,
        vec![
            (
                "z42.core.zpkg".to_string(),
                fake_candidate(&["Std", "Std.Collections"]),
            ),
            (
                "z42.collections.zpkg".to_string(),
                fake_candidate(&["Std.Collections"]),
            ),
        ],
        Vec::new(),
    );
    let mut matches = loader.candidates_for_namespace("Std.Collections");
    matches.sort();
    assert_eq!(
        matches,
        vec![
            "z42.collections.zpkg".to_string(),
            "z42.core.zpkg".to_string(),
        ]
    );
}

/// fix-runtime-load-order-determinism (load-order determinism rule): `candidates_for_namespace`
/// iterates an FxHashMap (non-deterministic order) and downstream consumers pick first-wins,
/// so the returned Vec must be sorted regardless of insertion order. Insert several
/// same-namespace candidates in reverse-sorted order and assert the result is sorted
/// *without* the caller sorting it.
#[test]
fn candidates_returns_sorted_order() {
    let loader = LazyLoader::new(
        Vec::new(),
        0,
        vec![
            ("z.zpkg".to_string(), fake_candidate(&["Std.Collections"])),
            ("m.zpkg".to_string(), fake_candidate(&["Std.Collections"])),
            ("a.zpkg".to_string(), fake_candidate(&["Std.Collections"])),
        ],
        Vec::new(),
    );
    let matches = loader.candidates_for_namespace("Std.Collections");
    assert_eq!(
        matches,
        vec!["a.zpkg".to_string(), "m.zpkg".to_string(), "z.zpkg".to_string()],
        "candidates must be returned in stable sorted order (no caller-side sort)",
    );
}

/// fix-runtime-load-order-determinism: `remaining_declared` likewise must return a
/// stable sorted order (drives `__static_init__` force-load enumeration).
#[test]
fn remaining_declared_returns_sorted_order() {
    let loader = LazyLoader::new(
        Vec::new(),
        0,
        vec![
            ("z.zpkg".to_string(), fake_candidate(&["Z"])),
            ("m.zpkg".to_string(), fake_candidate(&["M"])),
            ("a.zpkg".to_string(), fake_candidate(&["A"])),
        ],
        Vec::new(),
    );
    assert_eq!(
        loader.remaining_declared(),
        vec!["a.zpkg".to_string(), "m.zpkg".to_string(), "z.zpkg".to_string()],
        "remaining_declared must be returned in stable sorted order (no caller-side sort)",
    );
}

#[test]
fn install_filters_already_loaded_from_declared() {
    let loader = LazyLoader::new(
        Vec::new(),
        0,
        vec![(
            "z42.collections.zpkg".to_string(),
            fake_candidate(&["Std.Collections"]),
        )],
        vec!["z42.collections.zpkg".to_string()], // already loaded
    );
    assert!(loader.declared_zpkgs.is_empty());
    assert!(loader.candidates_for_namespace("Std.Collections").is_empty());
}

#[test]
fn remaining_declared_excludes_loaded() {
    let mut loader = LazyLoader::new(
        Vec::new(),
        0,
        vec![
            ("a.zpkg".to_string(), fake_candidate(&["X"])),
            ("b.zpkg".to_string(), fake_candidate(&["Y"])),
        ],
        Vec::new(),
    );
    loader.loaded_zpkgs.insert("a.zpkg".to_string());
    let mut r = loader.remaining_declared();
    r.sort();
    assert_eq!(r, vec!["b.zpkg".to_string()]);
}

#[test]
fn candidates_excludes_subsequently_loaded() {
    let mut loader = LazyLoader::new(
        Vec::new(),
        0,
        vec![(
            "a.zpkg".to_string(),
            fake_candidate(&["Std.Collections"]),
        )],
        Vec::new(),
    );
    // Initially routed as candidate.
    assert_eq!(
        loader.candidates_for_namespace("Std.Collections"),
        vec!["a.zpkg".to_string()]
    );
    // After marking loaded, no longer a candidate (Decision 4 idempotency).
    loader.loaded_zpkgs.insert("a.zpkg".to_string());
    assert!(loader.candidates_for_namespace("Std.Collections").is_empty());
}

// ── VmContext-based install / uninstall (replaces former thread_local API) ───

#[test]
fn vm_context_install_then_uninstall_is_clean() {
    let ctx = crate::vm::VmContext::new();
    ctx.loader().install_lazy_loader(None, 0);
    assert!(ctx.loader().try_lookup_function("Std.IO.Console.WriteLine").is_none());
    ctx.loader().uninstall_lazy_loader();
    assert!(ctx.loader().try_lookup_function("Anything.Foo").is_none());
}

#[test]
fn vm_context_install_with_deps_no_libs_no_declared_returns_none() {
    let ctx = crate::vm::VmContext::new();
    ctx.loader().install_lazy_loader_with_deps(Vec::new(), 0, Vec::new(), Vec::new());
    assert!(ctx.loader().try_lookup_function("Std.Anything.F").is_none());
    assert!(ctx.loader().try_lookup_type("Std.Anything").is_none());
    ctx.loader().uninstall_lazy_loader();
}

// ── build_in_dirs: colocated dep search (support-colocated-zpkg-deps) ─────────

/// Path to a committed, valid zpkg fixture usable as a real on-disk zpkg.
fn fixture_zpkg() -> PathBuf {
    PathBuf::from(env!("Z42_RUNTIME_DIR"))
        .join("../compiler/z42.package/tests/fixtures/zpkg-format/packed-minimal/source.zpkg")
}

#[test]
fn dependency_candidates_require_the_declared_file_name() {
    use crate::loader::dependency_candidates::build_declared_candidates;
    use crate::loader::test_support::empty_zbc;
    use crate::pal::fs::LocalFs;
    use crate::zpkg::format::ZpkgDep;

    let dir = std::env::temp_dir().join(format!("z42-declared-dependency-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let other = dir.join("other.zpkg");
    let chosen = dir.join("chosen.zpkg");
    std::fs::copy(fixture_zpkg(), &other).unwrap();
    let dirs = std::slice::from_ref(&dir);

    let mut entry = crate::loader::decode_program_bytes(&empty_zbc()).unwrap();
    entry.dependencies.push(ZpkgDep {
        file: "chosen.zpkg".into(),
        symbols: vec![],
    });
    let same_namespace = crate::loader::resolve_namespace(&LocalFs, "Demo.Minimal", dirs).unwrap();
    let with_missing_file = build_declared_candidates(&LocalFs, &entry, dirs, &[]);

    std::fs::copy(&other, chosen).unwrap();
    let candidates = build_declared_candidates(&LocalFs, &entry, dirs, &[]);
    std::fs::remove_dir_all(&dir).unwrap();

    assert_eq!(same_namespace, vec![other]);
    assert!(with_missing_file.is_empty());
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].0, "chosen.zpkg");
}

#[test]
fn missing_exact_symbol_owner_does_not_load_other_candidates() {
    use crate::pal::fs::MemoryFs;
    use crate::zpkg::format::ZpkgDep;

    let fs = std::sync::Arc::new(MemoryFs::new());
    let bytes = std::fs::read(fixture_zpkg()).unwrap();
    let packed = crate::loader::decode_program_bytes(&bytes).unwrap();
    let function = packed.module.functions.iter()
        .find(|function| function.name.starts_with("Demo.Minimal.Main"))
        .expect("fixture entry")
        .name.clone();
    let type_name = "Demo.Minimal.Greeter";
    let dir = PathBuf::from("/libs");
    fs.mount(dir.join("other.zpkg").to_str().unwrap(), bytes);
    let dirs = vec![dir];
    let other = ZpkgCandidate::build_in_dirs(&*fs, &dirs, "other.zpkg").unwrap();
    let mut loader = LazyLoader::new(dirs, 0, vec![("other.zpkg".into(), other)], vec![]);
    loader.vfs = fs;
    loader.note_symbol_owners(&[ZpkgDep {
        file: "chosen.zpkg".into(),
        symbols: vec![super::symbols::symbol_key(&function).to_owned(), type_name.into()],
    }]);

    assert!(loader.resolve_function(&function).is_none());
    assert!(!loader.loaded_zpkgs.contains("other.zpkg"));
    assert!(loader.resolve_type(type_name).is_none());
    assert!(!loader.loaded_zpkgs.contains("other.zpkg"));
}

#[test]
fn build_in_dirs_not_found_errors() {
    let a = std::env::temp_dir().join("z42-coloc-a-empty");
    let _ = std::fs::create_dir_all(&a);
    assert!(ZpkgCandidate::build_in_dirs(&crate::pal::fs::LocalFs, &[a], "nope.zpkg").is_err());
    assert!(ZpkgCandidate::build_in_dirs(&crate::pal::fs::LocalFs, &[], "nope.zpkg").is_err());
}

#[test]
fn build_in_dirs_finds_in_later_dir() {
    // Two dirs; the zpkg lives only in the SECOND — `build_in_dirs` must skip
    // the first and resolve from the second (colocated-dep search semantics).
    let base = std::env::temp_dir().join("z42-coloc-order");
    let dir1 = base.join("empty");
    let dir2 = base.join("has");
    let _ = std::fs::create_dir_all(&dir1);
    let _ = std::fs::create_dir_all(&dir2);
    let target = dir2.join("colo.zpkg");
    std::fs::copy(fixture_zpkg(), &target).expect("copy fixture zpkg");

    let cand = ZpkgCandidate::build_in_dirs(&crate::pal::fs::LocalFs, &[dir1.clone(), dir2.clone()], "colo.zpkg")
        .expect("resolves from the second dir");
    assert_eq!(cand.file_path, target, "resolved from the dir that actually has the file");
}

#[test]
fn build_in_dirs_first_dir_wins() {
    // When present in BOTH dirs, the FIRST listed dir wins (deterministic order).
    let base = std::env::temp_dir().join("z42-coloc-firstwins");
    let dir1 = base.join("first");
    let dir2 = base.join("second");
    let _ = std::fs::create_dir_all(&dir1);
    let _ = std::fs::create_dir_all(&dir2);
    std::fs::copy(fixture_zpkg(), dir1.join("dup.zpkg")).unwrap();
    std::fs::copy(fixture_zpkg(), dir2.join("dup.zpkg")).unwrap();

    let cand = ZpkgCandidate::build_in_dirs(&crate::pal::fs::LocalFs, &[dir1.clone(), dir2.clone()], "dup.zpkg").unwrap();
    assert_eq!(cand.file_path, dir1.join("dup.zpkg"), "first search dir wins on conflict");
}

// ── fix-repl-inmemory-dep-warn ───────────────────────────────────────────────
// REPL rounds are compiled to zpkg bytes and loaded in memory, never written to
// disk. A later round referencing an earlier round's type (R2 uses `Repl.R1.A`)
// records a dep on `repl_r1.zpkg`. The dep-resolution loop must recognise that
// package as already resident instead of probing disk (which fails → spurious
// "cannot read dep zpkg meta `repl_r1.zpkg`" WARN, even though the ref resolves
// in-process). The fix: on load, mark `<package_name>.zpkg` in `loaded_zpkgs`.

fn ll_empty_module(name: &str) -> crate::metadata::Module {
    crate::metadata::Module::new(crate::zpkg::image::ModuleData {
        name: name.to_owned(),
        string_pool: vec![],
        classes: vec![],
        func_index: rustc_hash::FxHashMap::default(),
    }, vec![], rustc_hash::FxHashMap::default())
}

fn ll_inmem_program(
    module_name: &str, pkg: Option<&str>, deps: &[&str],
) -> crate::loader::package::DecodedProgram {
    crate::loader::package::DecodedProgram {
        module: ll_empty_module(module_name),
        entry_hint: None,
        dependencies: deps
            .iter()
            .map(|f| crate::zpkg::format::ZpkgDep { file: (*f).to_string(), symbols: vec![] })
            .collect(),
        import_namespaces: vec![],
        impl_pairs: vec![],
        package_name: pkg.map(str::to_string),
        package_version: None,
        content_id: None,
    }
}

#[test]
fn inmemory_package_registers_zpkg_file_as_resident() {
    // Non-empty search_dirs → the dep-resolution loop runs (as in a real REPL
    // loader). The dir need not exist: R1 has no deps, and R2's single dep must
    // short-circuit on `loaded_zpkgs` before any disk probe.
    let mut loader = LazyLoader::new(
        vec![PathBuf::from("/z42-nonexistent-search-dir")], 0, Vec::new(), Vec::new(),
    );

    // R1: `class A {}` → package `repl_r1` (namespace `Repl.R1`), in memory only.
    loader
        .register_loaded_program(ll_inmem_program("Repl.R1", Some("repl_r1"), &[]))
        .expect("register R1");
    assert!(
        loader.loaded_zpkgs.contains("repl_r1.zpkg"),
        "an in-memory package must mark its canonical zpkg file name resident \
         so later dependents recognise it (regression: fix-repl-inmemory-dep-warn)",
    );

    // R2: `A a = new A()` → dep on `repl_r1.zpkg`. Registers without probing disk;
    // the dependency stays resolved via `loaded_zpkgs`, not `declared_zpkgs`.
    loader
        .register_loaded_program(ll_inmem_program("Repl.R2", Some("repl_r2"), &["repl_r1.zpkg"]))
        .expect("register R2");
    assert!(
        loader.loaded_zpkgs.contains("repl_r1.zpkg"),
        "R1 stays resident after R2 loads",
    );
    assert!(
        !loader.declared_zpkgs.contains_key("repl_r1.zpkg"),
        "the dependent short-circuits on the resident set, never building a disk candidate",
    );
}

// ── fix-repl-sdk-compiler-closure ────────────────────────────────────────────
// Loading a module by a foreign absolute path (e.g. z42.scripting's REPL injector
// loading <sdk>/programs/z42c/z42c.pipeline.zpkg) must let that zpkg's colocated
// transitive deps (z42c.semantics + siblings, sitting in the SAME dir) resolve —
// even though that dir isn't in the VM's startup search_dirs. The loader adds the
// loaded decoded's own directory to search_dirs (appended, lowest priority).

#[test]
fn load_module_from_path_adds_loaded_module_dir_to_search_dirs() {
    let base = std::env::temp_dir().join("z42-coloc-loadpath");
    let start = base.join("startup-empty"); // in startup search_dirs, has nothing
    let progdir = base.join("programs-z42c"); // where the module + its siblings live
    let _ = std::fs::create_dir_all(&start);
    let _ = std::fs::create_dir_all(&progdir);
    let modpath = progdir.join("colo_mod.zpkg");
    std::fs::copy(fixture_zpkg(), &modpath).expect("copy fixture zpkg");

    // Loader's startup search_dirs deliberately EXCLUDE progdir.
    let mut loader = LazyLoader::new(vec![start.clone()], 0, Vec::new(), Vec::new());
    assert!(
        !loader.search_dirs.iter().any(|d| d == &progdir),
        "precondition: loaded module's dir is not a startup search dir",
    );

    loader
        .load_module_from_path(modpath.to_str().unwrap())
        .expect("load colocated fixture module by path");

    assert!(
        loader.search_dirs.iter().any(|d| d == &progdir),
        "the loaded module's own directory must be added to search_dirs so its \
         colocated transitive deps resolve (fix-repl-sdk-compiler-closure)",
    );
    // Appended, not prepended: the startup dir keeps priority.
    assert_eq!(
        loader.search_dirs.first(),
        Some(&start),
        "startup search dir stays first (module dir is a lowest-priority fallback)",
    );
}

#[test]
fn load_module_from_path_dedupes_module_dir() {
    // If the module's dir is ALREADY a search dir, it isn't added twice.
    let dir = std::env::temp_dir().join("z42-coloc-dedupe");
    let _ = std::fs::create_dir_all(&dir);
    let modpath = dir.join("colo_dedupe.zpkg");
    std::fs::copy(fixture_zpkg(), &modpath).expect("copy fixture zpkg");

    let mut loader = LazyLoader::new(vec![dir.clone()], 0, Vec::new(), Vec::new());
    loader
        .load_module_from_path(modpath.to_str().unwrap())
        .expect("load fixture module by path");

    let count = loader.search_dirs.iter().filter(|d| **d == dir).count();
    assert_eq!(count, 1, "module dir already present → not duplicated in search_dirs");
}

// ── defer-class-initialization: 原生类型名守卫 ────────────────────────────────

#[test]
fn primitive_keyword_names_are_recognized() {
    // 无点号的编译器关键字 → 守卫命中（不进 Fallback-B 全量扫描）
    for n in ["int", "long", "short", "byte", "sbyte", "uint", "ulong", "ushort", "nint", "nuint",
              "float", "double", "bool", "char", "string", "object", "void"] {
        assert!(is_primitive_keyword_name(n), "`{n}` should be a primitive keyword name");
    }
}

#[test]
fn qualified_and_user_names_are_not_primitive() {
    // 带点号的一律不是（哪怕最后一段撞了关键字）
    assert!(!is_primitive_keyword_name("Std.Int32"));
    assert!(!is_primitive_keyword_name("Demo.int"));
    // 用户类名不是
    assert!(!is_primitive_keyword_name("Process"));
    assert!(!is_primitive_keyword_name("Integer"));
}

// ── cache-failed-name-resolution: negative resolve cache ─────────────────────

/// A minimal `Function` usable as an in-memory module member.
fn ll_stub_function(name: &str) -> crate::metadata::Function {
    use crate::metadata::Function;
    use crate::zpkg::ir::{BasicBlock, Terminator};
    use crate::zpkg::ir::ExecMode;
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: 0,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: Vec::new(),
            terminator: Terminator::Ret { reg: None },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

#[test]
fn failed_function_resolve_is_remembered() {
    let mut loader = LazyLoader::new(
        Vec::new(), 0,
        vec![("a.zpkg".to_string(), fake_candidate(&["X"]))],
        Vec::new(),
    );
    // `a.zpkg` doesn't exist on disk, so the walk finds nothing and gives up.
    assert!(loader.resolve_function("Foo.Bar.Baz$0").is_none());
    assert!(
        loader.negative.as_ref().unwrap().functions.contains("Foo.Bar.Baz$0"),
        "a full failed walk must be recorded so the next identical lookup is a hash probe",
    );
    // Second call answers from the cache — same result.
    assert!(loader.resolve_function("Foo.Bar.Baz$0").is_none());
}

#[test]
fn failed_type_resolve_is_remembered() {
    let mut loader = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    assert!(loader.resolve_type("Some.Missing.Class").is_none());
    assert!(loader.negative.as_ref().unwrap().types.contains("Some.Missing.Class"));
    assert!(loader.resolve_type("Some.Missing.Class").is_none());
}

#[test]
fn negative_cache_is_dropped_when_a_package_registers() {
    let mut loader = LazyLoader::new(
        vec![PathBuf::from("/z42-nonexistent-search-dir")], 0, Vec::new(), Vec::new(),
    );
    // Miss recorded while `Late.Pkg.F$0` genuinely isn't loadable.
    assert!(loader.resolve_function("Late.Pkg.F$0").is_none());
    assert!(loader.negative.as_ref().unwrap().functions.contains("Late.Pkg.F$0"));

    // Registering a package that *does* declare it must not be masked by the
    // stale negative entry — the length fingerprint moves, so the cache drops.
    let mut decoded = ll_inmem_program("Late.Pkg", Some("late_pkg"), &[]);
    decoded.module.functions.push(ll_stub_function("Late.Pkg.F$0"));
    loader.register_loaded_program(decoded).expect("register late pkg");

    assert!(
        loader.resolve_function("Late.Pkg.F$0").is_some(),
        "a name registered after its miss must resolve — the negative cache is \
         only valid while the append-only registries are unchanged",
    );
    // The stale entry may still sit in the set — `resolve_function` answered from
    // the function registry before ever probing it. Harmless by construction: the
    // positive table is checked first, and the next *miss* sees the moved
    // fingerprint and drops the whole set.
    assert!(loader.resolve_function("Still.Missing$0").is_none());
    assert!(
        !loader.negative.as_ref().unwrap().functions.contains("Late.Pkg.F$0"),
        "the first miss after a registration drops every stale negative entry",
    );
}

#[test]
fn negative_cache_survives_a_repeat_miss_without_growing_stale() {
    let mut loader = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    for _ in 0..3 {
        assert!(loader.resolve_function("A.B.C$0").is_none());
        assert!(loader.resolve_type("A.B").is_none());
    }
    assert_eq!(loader.negative.as_ref().unwrap().functions.len(), 1);
    assert_eq!(loader.negative.as_ref().unwrap().types.len(), 1);
}

// ── runtime-ambiguous-use-site ────────────────────────────────────────────────
//
// 「两个已加载 zpkg 各自声明同一个 FQ 名」被记下来，供**使用位**判定。
// 🔴 这里刻意断言 **registration 一侧不变**：first-wins 仍然照常注册。让歧义名解析失败
// 会把「歧义」变成「静默跳过构造函数」（`obj_new` 把 `None` 读作「这个类没有 ctor」），
// 比现状更坏 —— 判定必须挂在派发位，不能挂在解析位。

#[test]
fn ambiguity_is_not_recorded_until_a_collision_happens() {
    let loader = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    assert!(!loader.is_ambiguous_function("A.B.f$0"));
    assert!(!loader.is_ambiguous_type("A.B"));
    assert!(!loader.funcs.has_symbol_ambiguity());
    // 没碰撞过 ⇒ 集合根本没分配（同 `negative` 的惯例：不付代价）
    assert!(loader.ambiguous.is_none(), "no collision ⇒ nothing allocated");
}

#[test]
fn noting_a_collision_marks_that_name_and_only_that_name() {
    let mut loader = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    loader.note_ambiguous_function("Demo.Shared.W.Who$0");
    loader.note_ambiguous_type("Demo.Shared.W");

    assert!(loader.is_ambiguous_function("Demo.Shared.W.Who$0"));
    assert!(loader.is_ambiguous_type("Demo.Shared.W"));
    // 邻近的名字不受牵连（判据是精确 FQ 名，不是前缀/短名）
    assert!(!loader.is_ambiguous_function("Demo.Shared.W.Other$0"));
    assert!(!loader.is_ambiguous_type("Demo.Shared.Widget"));
    // 两侧互不串（函数集与类型集分开）
    assert!(!loader.is_ambiguous_type("Demo.Shared.W.Who$0"));
    assert!(!loader.is_ambiguous_function("Demo.Shared.W"));

    assert!(loader.funcs.has_symbol_ambiguity());
    let other = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    assert!(!other.funcs.has_symbol_ambiguity());
}

#[test]
fn recording_ambiguity_is_append_only_and_idempotent() {
    // 注册表是 append-only（`registry_fingerprint` 的负缓存指纹依赖这一点），
    // 歧义集同样只增不减；重复记同一个名字不改变可见行为。
    let mut loader = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    for _ in 0..3 {
        loader.note_ambiguous_function("X.Y.f$0");
    }
    assert!(loader.is_ambiguous_function("X.Y.f$0"));
    assert_eq!(loader.ambiguous.as_ref().unwrap().functions.len(), 1);
}

// ── fix-crosspkg-static-call-cctor：类型入表即登记静态构造器 ──────────────────

fn type_desc_with_cctor(name: &str, cctor: Option<&str>) -> Arc<TypeDesc> {
    let cold = cctor.map(|f| {
        Box::new(crate::object::TypeDescCold {
            cctor_func: Some(f.into()),
            ..Default::default()
        })
    });
    Arc::new(TypeDesc {
        class_flags: 0,
        visibility: 0,
        name: name.to_string(),
        base_name: None,
        fields: Vec::new(),
        field_index: crate::zpkg::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    })
}

#[test]
fn inserting_a_loaded_type_registers_its_static_ctor() {
    // 修前惰性类型只在 `try_lookup_type` 登记；跨包静态方法调用只查函数 ⇒ 门读到 0、屏障被跳过。
    let reg = Arc::new(crate::metadata::statics::CctorRegistry::default());
    let mut loader = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    loader.set_cctor_registry(Arc::clone(&reg));
    assert!(!reg.any_pending());

    loader.insert_type("Demo.Plain".into(), type_desc_with_cctor("Demo.Plain", None));
    assert_eq!(reg.registered_count(), 0, "没有静态 ctor 的类型不进登记表");
    assert!(!reg.any_pending());

    loader.insert_type("Demo.Cfg".into(), type_desc_with_cctor("Demo.Cfg", Some("Demo.Cfg.$cctor")));
    assert_eq!(reg.registered_count(), 1);
    assert!(reg.any_pending(), "入表后门必须打开，否则首次使用会跳过屏障");
    assert!(!reg.is_done("Demo.Cfg"), "登记不等于执行");
}

#[test]
fn seeding_entry_types_only_arms_module_initializers_and_preserves_ownership() {
    let reg = Arc::new(crate::metadata::statics::CctorRegistry::default());
    let mut loader = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    loader.set_cctor_registry(Arc::clone(&reg));
    let module = "Demo.$Module";
    let types = [
        type_desc_with_cctor("Demo.Cfg", Some("Demo.Cfg.$cctor")),
        type_desc_with_cctor(module, Some("Demo.$Module.$init")),
        type_desc_with_cctor("Empty.$Module", None),
    ].into_iter().map(|td| (td.name.clone(), td)).collect();
    let functions = ["Other.Ping$0".to_owned()];

    loader.seed_types_for_lookup(&types, &functions);
    assert_eq!(reg.registered_count(), 1);
    assert!(reg.any_pending());
    assert!(reg.pending_module_owns(module, "Demo.Cfg"));
    assert!(reg.pending_module_owns(module, &functions[0]));
    assert_eq!(reg.module_init_snapshot().len(), 1);

    let epoch = reg.barrier_epoch();
    reg.register_type(&types[module]);
    loader.seed_types_for_lookup(&types, &functions);
    assert_eq!(reg.barrier_epoch(), epoch);
}

// ── D4-fix：合成实例化产物的重复到达不是歧义 ──────────────────────────────────
//
// complete-generic-instantiation：每个用到 `Std.ValueTuple2<Int32,String>` 的包都会**各合成
// 一份**它的描述符与成员。两份是 `(定义, 类型实参)` 的确定性函数，第二份到达不是「两个包
// 声明了同一个名字」。不区分的话，歧义函数**一调用就抛**（`exec_call` 的 use-site 判定），
// 而「库内部用了元组、主程序也用了」就已经撞上 —— 这是常态形状，不是边角。

use super::registry::{is_generic_instantiation, same_function_shape, same_type_shape};
use crate::zpkg::{BasicBlock, ExecMode, Terminator};

fn td_shape(name: &str, class_flags: u8, field_count: usize) -> TypeDesc {
    TypeDesc {
        name: name.to_string(),
        base_name: None,
        class_flags,
        visibility: 0,
        fields: (0..field_count)
            .map(|i| crate::object::FieldSlot {
                name: format!("f{i}").into(),
                type_tag: "i64".into(),
                visibility: 0,
            })
            .collect(),
        field_index: crate::zpkg::index::name::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::index::name::NameIndex::new(),
        cold: None,
        id: crate::object::tokens::TypeId::UNRESOLVED,
    }
}

fn fn_shape(name: &str, param_count: usize, instr_count: usize) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: (0..instr_count)
                .map(|_| Instruction::ConstI64 { dst: 0, val: 1 })
                .collect(),
            terminator: Terminator::Ret { reg: None },
        }],
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

#[test]
fn generic_instantiations_are_recognised_by_their_angle_brackets() {
    // 合成实例化：类型与其成员（owner 前缀就是实例化名）
    assert!(is_generic_instantiation("Std.ValueTuple2<Int32,String>"));
    assert!(is_generic_instantiation("Std.ValueTuple2<Int32,String>.ValueTuple2$2"));
    assert!(is_generic_instantiation("Demo.Pair<Demo.P2, Int64>"));

    // 用户源码写不出带尖括号的类型名 —— 泛型**定义**按裸名发、arity mangle 走 `Name$N`。
    assert!(!is_generic_instantiation("Demo.GBox"));
    assert!(!is_generic_instantiation("Demo.GBox$1"));
    assert!(!is_generic_instantiation("Demo.Shared.Widget"));
    assert!(!is_generic_instantiation("Demo.Shared.W.Who$0"));
}

#[test]
fn identical_instantiation_descriptors_are_the_same_thing_twice() {
    let a = td_shape("Std.ValueTuple2<Int32,String>", 4, 2);
    let b = td_shape("Std.ValueTuple2<Int32,String>", 4, 2);
    assert!(same_type_shape(&a, &b));

    let f = fn_shape("Std.ValueTuple2<Int32,String>.ValueTuple2$2", 3, 2);
    let g = fn_shape("Std.ValueTuple2<Int32,String>.ValueTuple2$2", 3, 2);
    assert!(same_function_shape(&f, &g));
}

#[test]
fn a_differing_shape_is_still_treated_as_ambiguity() {
    // 两个消费方对着**不同版本**的生产方编出来的布局会真的不同 —— 那种情况必须响，
    // 不能静默取第一份，否则后来者按错布局读写。
    let a = td_shape("Std.ValueTuple2<Int32,String>", 4, 2);
    assert!(!same_type_shape(&a, &td_shape("Std.ValueTuple2<Int32,String>", 4, 3)),
            "字段数不同 ⇒ 不是同一件东西");
    assert!(!same_type_shape(&a, &td_shape("Std.ValueTuple2<Int32,String>", 8, 2)),
            "class_flags 不同 ⇒ 不是同一件东西");

    let f = fn_shape("Std.ValueTuple2<Int32,String>.ValueTuple2$2", 3, 2);
    assert!(!same_function_shape(&f, &fn_shape("x", 2, 2)), "形参个数不同");
    assert!(!same_function_shape(&f, &fn_shape("x", 3, 5)), "指令总数不同");
}

// ── FuncTable registration (P1-2 PR 1) ───────────────────────────────────────

fn ll_zpkg_with_functions(
    module_name: &str, pkg: &str, fns: &[&str],
) -> crate::loader::package::DecodedProgram {
    let mut decoded = ll_inmem_program(module_name, Some(pkg), &[]);
    decoded.module.functions.extend(fns.iter().map(|n| ll_stub_function(n)));
    decoded
}

#[test]
fn seeding_without_a_new_initializer_never_reads_function_names() {
    let mut loader = LazyLoader::new(vec![], 0, vec![], vec![]);
    loader.set_cctor_registry(Arc::new(crate::metadata::statics::CctorRegistry::default()));
    let mut types = FxHashMap::default();
    types.insert("Demo.T".into(), type_desc_with_cctor("Demo.T", Some("Demo.T.Init")));
    types.insert("Empty.$Module".into(), type_desc_with_cctor("Empty.$Module", None));
    let unexpected = || std::iter::once_with(|| -> &'static str { panic!("unneeded ownership scan") });
    loader.seed_types_with_names(&types, unexpected());
    let name = "New.$Module";
    types.insert(name.into(), type_desc_with_cctor(name, Some("New.Init")));
    loader.seed_types_with_names(&types, std::iter::once("Free.Call$0"));
    loader.seed_types_with_names(&types, unexpected());
    assert!(loader.cctors.as_ref().unwrap().pending_module_owns(name, "Free.Call$0"));
}

#[test]
fn dependency_ownership_includes_definitions_before_collision_filtering() {
    let reg = Arc::new(crate::metadata::statics::CctorRegistry::default());
    let mut loader = LazyLoader::new(vec![], 0, vec![], vec![]);
    loader.set_cctor_registry(Arc::clone(&reg));
    loader.register_decoded_program(ll_zpkg_with_functions("First", "first", &["Shared.F$0"])).unwrap();
    let mut decoded = ll_zpkg_with_functions("Second", "second", &["Shared.F$0", "Elsewhere.Free$0"]);
    let init = "Second.$Module";
    decoded.module.type_registry.insert(init.into(), type_desc_with_cctor(init, Some("Second.Init")));
    decoded.module.type_registry.insert("Peer.Box".into(), type_desc_with_cctor("Peer.Box", None));
    loader.register_decoded_program(decoded).unwrap();
    for name in ["Shared.F$0", "Elsewhere.Free$0", "Peer.Box.Value"] {
        assert!(reg.pending_module_owns(init, name), "{name}");
    }
    assert!(!reg.pending_module_owns(init, "Second.Unrelated$0"));
    assert_eq!(reg.module_init_snapshot().len(), 1);
}

#[test]
fn package_registration_appends_fn_ids_first_wins() {
    use crate::metadata::ids::func_table::FuncTable;
    use crate::object::tokens::FnId;
    let table = Arc::new(FuncTable::new(None));
    let mut loader = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    loader.set_func_table(Arc::clone(&table));

    loader
        .register_loaded_program(ll_zpkg_with_functions("P1", "p1", &["P1.A$0", "P1.B$0"]))
        .expect("register p1");
    // `P1.A$0` again (a REPL-style redefinition) plus one new name.
    loader
        .register_loaded_program(ll_zpkg_with_functions("P2", "p2", &["P1.A$0", "P2.C$0"]))
        .expect("register p2");

    assert_eq!(table.len(), 3, "the duplicate name allocated no id");
    assert_eq!(table.id_of("P1.A$0"), Some(FnId(0)));
    assert_eq!(table.id_of("P1.B$0"), Some(FnId(1)));
    assert_eq!(table.id_of("P2.C$0"), Some(FnId(2)));
    // The loader's table and the FuncTable agree on which function won.
    let a = loader.probe_function("P1.A$0").expect("registered");
    assert_eq!(a.id.get(), Some(FnId(0)));
    assert!(std::ptr::eq(table.get(FnId(0)).unwrap(), Arc::as_ptr(&a)));
}

#[test]
fn vm_core_registers_entry_functions_and_the_loader_appends() {
    use crate::object::tokens::FnId;
    let mut module = ll_empty_module("Entry");
    for (i, n) in ["Entry.Main$0", "Entry.Helper$0"].iter().enumerate() {
        module.functions.push(ll_stub_function(n));
        module.func_index.insert(n.to_string(), i);
    }
    let ctx = crate::vm::VmContext::with_module(module);
    let funcs = Arc::clone(&ctx.core().runtime().funcs);
    assert_eq!(funcs.entry_len(), 2);
    assert_eq!(funcs.id_of("Entry.Helper$0"), Some(FnId(1)));
    assert_eq!(ctx.module().unwrap().functions[1].id.get(), Some(FnId(1)));

    ctx.loader().install_lazy_loader(None, 0);
    ctx.core().loader().lazy_loader.write().as_mut().unwrap()
        .register_loaded_program(ll_zpkg_with_functions("Lazy", "lazy", &["Lazy.F$0"]))
        .expect("register lazy pkg");
    assert_eq!(funcs.len(), 3);
    assert_eq!(funcs.id_of("Lazy.F$0"), Some(FnId(2)));
    assert_eq!(funcs.get(FnId(2)).unwrap().name, "Lazy.F$0");
}

#[test]
fn namespace_swap_retires_warm_function_names_in_every_view_but_keeps_ids() {
    let ctx = crate::vm::VmContext::with_module(ll_empty_module("Entry"));
    let sibling = crate::vm::VmContext::new_with_core(Arc::clone(ctx.core()));
    ctx.loader().install_lazy_loader(None, 0);
    let register = || ctx.core().loader().lazy_loader.write().as_mut().unwrap()
        .register_loaded_program(ll_zpkg_with_functions("Lazy", "lazy", &["Lazy.F$0"])).unwrap();
    register();
    let old = ctx.loader().try_lookup_function("Lazy.F$0").unwrap();
    let id = old.id.get().unwrap();
    assert!(Arc::ptr_eq(&old, &sibling.loader().try_lookup_function("Lazy.F$0").unwrap()));
    ctx.loader().install_lazy_loader(None, 0);
    register();
    let new = sibling.loader().try_lookup_function("Lazy.F$0").unwrap();
    assert_ne!(new.id.get(), Some(id));
    assert!(Arc::ptr_eq(&new, &ctx.loader().try_lookup_function("Lazy.F$0").unwrap()));
    assert!(std::ptr::eq(ctx.core().runtime().funcs.get(id).unwrap(), Arc::as_ptr(&old)));
    sibling.loader().uninstall_lazy_loader();
    assert!(ctx.loader().try_lookup_function("Lazy.F$0").is_none());
}

#[test]
fn zbin_registration_uses_declared_package_name_and_only_one_file_suffix() {
    let mut loader = LazyLoader::new(Vec::new(), 0, Vec::new(), Vec::new());
    let mut image = ll_inmem_program("Demo", Some("demo"), &[]);
    image.content_id = Some("hash".to_owned());
    loader.register_named_program(image.into(), Some("/libs/renamed.zbin")).unwrap();
    assert!(loader.loaded_zpkgs.contains("demo.zbin"));
    assert!(!loader.loaded_zpkgs.contains("demo.zpkg"));
    assert_eq!(loader.package_identities["demo.zbin"].file, "demo.zbin");
}
