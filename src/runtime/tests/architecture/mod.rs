//! The architecture ratchet: production-code counts may only go down.
//!
//! `baseline.txt` holds the current counts. A new file that makes one module name
//! another, or new by-name identity work on an execution path, fails here. Put the reference
//! behind its owner (see `docs/internals/src/runtime/module-boundaries.md`), or — when that
//! page lists the edge as open debt — remove at least as much of it elsewhere. Regenerate with
//! `Z42_ARCH_BASELINE_WRITE=1 cargo test --lib arch_scan` and review the diff like code.
mod scan;

use scan::*;
use std::collections::BTreeMap;

const BASELINE: &str = include_str!("baseline.txt");
/// When set, the ratchet rewrites the baseline instead of checking it.
const WRITE: &str = "Z42_ARCH_BASELINE_WRITE";
const HEADER: &str = "\
// Architecture ratchet baseline; regenerate with `Z42_ARCH_BASELINE_WRITE=1 cargo test --lib arch_scan`.
// cell <owner> <target> <n>: n production files of <owner> name <target>.
// byname <owner> <kind> <n>: n occurrences in <owner>'s production code of by-name identity work.
";

fn names(rel: &str, src: &str) -> Vec<String> {
    let mut named: Vec<String> = scan_source(rel, src).modules.into_keys().collect();
    named.sort();
    named
}

#[test]
fn paths_are_counted_wherever_the_syntax_tree_holds_them() {
    let src = r#"
        use crate::{exec::{Engine, ops}, gc::Heap};
        use crate::metadata::ids::tokens as tokens;
        use crate::zpkg::index::type_names;
        fn f(x: crate::object::Value, h: &crate::gc::Heap) -> crate::loader::Module { todo!() }
        pub(crate) fn g() { let _ = crate::exec::invoke(); let _ = crate::vm::VmContext::core(); }
        pub(crate) use z42::cli::run_from;
        macro_rules! m { () => { crate::corelib::x() }; }
        const K: usize = crate::config::N;
        fn h() { let _ = std::sync::Arc::new(crate::host::Z42_HOST_ABI_VERSION); }
        fn d() { /* crate::pal::fs::Vfs */ let _ = "crate::pal::fs::Vfs"; let _ = self::S; let _ = super::T; }
        #[doc = "crate::threads::x"] struct S;
    "#;
    assert_eq!(names("src/exec/ops/x.rs", src), [
        "cli", "config", "corelib", "exec", "gc", "host", "loader", "metadata", "object", "vm", "z42-zpkg",
    ]);
}

#[test]
fn interop_consumers_name_the_domain_api() {
    let offenders: Vec<_> = production().into_iter()
        .filter_map(|(path, refs)| refs.legacy_interop_exports.then_some(path))
        .collect();
    assert!(offenders.is_empty(),
        "use interop for native C entries and exec for VmGuard: {offenders:?}");
}

#[test]
fn interop_path_check_distinguishes_compatibility_imports_from_the_domain_api() {
    let file = "crates/z42-jit/src/lib.rs";
    for source in [
        "use z42::{interop::{exports as native}};",
        "fn f() { crate::interop::exports::z42_last_error(); }",
        "macro_rules! read { () => { z42::interop::exports::z42_last_error() }; }",
    ] {
        assert!(scan_source(file, source).legacy_interop_exports, "{source}");
    }
    assert!(scan_source("src/interop/install.rs", "use super::exports::VmGuard;").legacy_interop_exports);
    assert!(!scan_source("src/host/ffi.rs", "use super::exports::host;").legacy_interop_exports);
    assert!(!scan_source(file, "use z42::{interop::z42_last_error, exec::VmGuard};").legacy_interop_exports);
}

#[test]
fn test_only_items_are_not_production_code() {
    let src = r#"
        #[cfg(test)] use crate::gc::Heap;
        #[cfg(all(test, z42_test_facade))] mod t { use crate::exec::Engine; }
        #[cfg(any(test, z42_test_facade, feature = "jit-test-support"))] fn a() { crate::vm::x(); }
        #[cfg(not(test))] fn b() { crate::loader::y(); }
        #[cfg(feature = "net")] fn c() { crate::pal::z(); }
        #[cfg(z42_jit_supported)] fn d() { crate::config::w(); }
        impl S {
            #[cfg(test)] fn t(&self) { crate::gc::Heap::new(); }
            #[cfg(all(test, z42_test_facade))] const P: crate::gc::Heap = crate::gc::Heap::NONE;
            #[cfg(not(test))] fn p(&self) { crate::diagnostics::q(); }
        }
    "#;
    assert_eq!(names("src/exec/x.rs", src), ["config", "diagnostics", "loader", "pal", "vm"]);
}

#[test]
fn backends_and_the_launcher_name_the_core_by_their_own_rules() {
    let src = "use crate::jit::compile::state::JitRuntime; use crate::exec::ops::scalar;
               fn f() { crate::metadata::Function::new(); z42::object::Value::Null; crate::jit::helpers::call::jit_call(); }";
    assert_eq!(names("crates/z42-jit/src/jit/x.rs", src), ["exec", "metadata", "object"]);
    let debugger = "use z42::components::bridge; use crate::debugger::x;";
    assert_eq!(owner_of("crates/z42-debugger/src/component.rs"), "z42-debugger");
    assert_eq!(names("crates/z42-debugger/src/component.rs", debugger), ["components"]);
    let launcher = "fn f() { crate::vm::x(); z42::gc::Heap::new(); }";
    assert!(names("src/main.rs", launcher).is_empty());
}

#[test]
fn runtime_source_root_contains_only_entry_files() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files: Vec<_> = src.read_dir().unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "rs"))
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    files.sort();
    assert_eq!(files, ["cli.rs", "lib.rs", "main.rs"]);
    assert_eq!(owner_of("src/cli.rs"), "cli");
    assert_eq!(owner_of("src/cli/command.rs"), "cli");
}

#[test]
fn by_name_identity_is_counted() {
    let src = r#"
        use crate::zpkg::index::type_names;
        fn f(ctx: &Ctx, a: &T, b: &T) -> bool {
            let td = ctx.loader().try_lookup_type(a.name);
            let fun = ctx.loader().try_lookup_function(&n);
            let same = a.type_desc.name == b.type_desc.name;
            let other = *a.type_desc().name != *b.name.as_str();
            let plain = a.value == b.value;
            let erased = type_names::erased(&a.name);
            let markers = crate::zpkg::index::type_param_markers::has_markers(&a.name);
            same || other || plain || erased.is_empty() || markers
        }
    "#;
    assert_eq!(scan_source("src/exec/x.rs", src).by_name,
               ByName { lookups: 2, name_cmps: 2, name_utils: 2 });
}

/// `"<owner> <target> <n>"` records of the tree, with the files behind each count.
type Records = BTreeMap<String, (usize, Vec<String>)>;

fn production() -> Vec<(String, FileRefs)> {
    scan_tree(std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
}

fn cells(files: &[(String, FileRefs)]) -> Records {
    let mut out = Records::new();
    for (rel, refs) in files {
        let owner = owner_of(rel);
        for target in refs.modules.keys().filter(|t| **t != owner) {
            out.entry(format!("cell {owner} {target}")).or_default().1.push(rel.clone());
        }
    }
    for (_, (n, who)) in &mut out {
        *n = who.len();
    }
    out
}

fn by_name(files: &[(String, FileRefs)]) -> Records {
    let mut out = Records::new();
    for (rel, refs) in files {
        let owner = owner_of(rel);
        for (kind, n) in [("lookups", refs.by_name.lookups), ("name_cmps", refs.by_name.name_cmps),
                          ("name_utils", refs.by_name.name_utils)] {
            if n > 0 {
                let entry = out.entry(format!("byname {owner} {kind}")).or_default();
                entry.0 += n;
                entry.1.push(format!("{rel} ({n})"));
            }
        }
    }
    out
}

fn baseline_text(files: &[(String, FileRefs)]) -> String {
    let mut out = HEADER.to_owned();
    for records in [cells(files), by_name(files)] {
        for (key, (n, _)) in records {
            out.push_str(&format!("{key} {n}\n"));
        }
    }
    out
}

/// The records of one kind (`cell` / `byname`) may not exceed the baseline.
fn ratchet(kind: &str, actual: Records, files: &[(String, FileRefs)]) {
    if std::env::var_os(WRITE).is_some() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/architecture/baseline.txt");
        std::fs::write(&path, baseline_text(files)).unwrap();
        return;
    }
    let allowed: BTreeMap<String, usize> = BASELINE.lines().filter_map(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        (words.len() == 4 && words[0] == kind)
            .then(|| (format!("{} {}", words[0], words[1..3].join(" ")), words[3].parse().unwrap()))
    }).collect();
    let (mut grew, mut shrank) = (Vec::new(), Vec::new());
    for (key, (n, who)) in actual {
        let limit = allowed.get(&key).copied().unwrap_or(0);
        if n > limit {
            grew.push(format!("{key}: {n} (baseline {limit})\n{}",
                who.iter().map(|file| format!("    {file}\n")).collect::<String>()));
        } else if n < limit {
            shrank.push(format!("{key}: {n} < {limit}"));
        }
    }
    if !shrank.is_empty() {
        eprintln!("below the baseline — lower it:\n  {}", shrank.join("\n  "));
    }
    assert!(grew.is_empty(),
        "records above the baseline (docs/internals/src/runtime/module-boundaries.md):\n  {}",
        grew.join("\n  "));
}

#[test]
fn production_files_naming_another_module_do_not_exceed_the_baseline() {
    let files = production();
    ratchet("cell", cells(&files), &files);
}

#[test]
fn by_name_identity_work_does_not_exceed_the_baseline() {
    let files = production();
    ratchet("byname", by_name(&files), &files);
}
