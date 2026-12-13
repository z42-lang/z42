#[path = "../build_support/fixture_vm.rs"]
mod fixture_vm;

#[test]
fn fixture_compiler_needs_a_loadable_core_next_to_the_launcher_or_an_override() {
    use std::env::consts::{DLL_PREFIX, DLL_SUFFIX, EXE_SUFFIX};
    use std::fs;

    let root = std::env::temp_dir().join(format!("z42-fixture-vm-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let runtime = root.join("artifacts/build/runtime");
    let launcher = format!("z42vm{EXE_SUFFIX}");
    let library = format!("{DLL_PREFIX}z42{DLL_SUFFIX}");
    let release = runtime.join("release").join(&launcher);
    let dynamic = runtime.join("release-dynamic").join(&launcher);
    let debug = runtime.join("debug").join(&launcher);
    for exe in [&release, &dynamic, &debug] {
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(exe, []).unwrap();
    }
    let select = |path| fixture_vm::find_z42vm(&root, path);
    assert_eq!(select(None), None);
    let core = debug.with_file_name(&library);
    fs::write(&core, []).unwrap();
    assert_eq!(select(None), Some(debug));
    fs::write(dynamic.with_file_name(&library), []).unwrap();
    assert_eq!(select(None), Some(dynamic.clone()));
    let missing = release.with_file_name(&library);
    assert_eq!(select(Some(&missing)), None);
    assert_eq!(select(Some(&core)), Some(dynamic));
    fs::remove_dir_all(root).unwrap();
}
