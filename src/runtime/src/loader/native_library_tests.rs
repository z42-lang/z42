//! Loader-side path-policy tests. The install-transaction tests moved with
//! `interop::install` (see interop/install_tests.rs).

use super::*;
use crate::vm::VmContext;

#[test]
fn host_registers_named_paths_and_workers_share_the_service() {
    let ctx = VmContext::new();
    let worker = VmContext::new_with_core(ctx.core_arc());
    assert!(std::ptr::eq(
        ctx.ext::<SearchPaths>().unwrap(),
        worker.ext::<SearchPaths>().unwrap()
    ));
}

#[test]
fn denied_runtime_resolution_does_not_request_vm_services() {
    let policy = crate::loader::NativeLoading {
        allow_runtime: false,
        ..Default::default()
    };
    let error = resolve_symbol(
        &policy,
        "z42_native_denied_services_fixture",
        "missing",
        || panic!("denied resolution must not request the cache"),
        || panic!("denied resolution must not request search paths"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("disabled by this VM"));
}

#[test]
fn named_candidates_search_program_directories_after_the_runtime_directories() {
    let root = std::env::temp_dir().join("z42-native-candidates");
    let [native, shared, program] = ["native", "shared", "program"].map(|name| root.join(name));
    let policy = crate::loader::NativeLoading {
        search_dirs: vec![native.clone(), shared.clone()],
        ..Default::default()
    }
    .with_program_directory(&program)
    .with_program_directory(&shared)
    .with_program_directory(std::path::Path::new("relative-program"));
    let file = crate::pal::dynlib::file_name("native_fixture");
    let directories: Vec<_> = super::super::native_paths::candidates("native_fixture", &policy)
        .into_iter()
        .filter(|candidate| candidate.file_name().is_some_and(|name| *name == *file))
        .map(|candidate| candidate.parent().unwrap().to_path_buf())
        .collect();
    assert_eq!(directories, [native, shared, program, std::path::absolute("relative-program").unwrap()]);
    assert_eq!(policy.search_dirs.len(), 2, "runtime directories stay those of the runtime alone");
}
