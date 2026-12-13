//! Host-side VM selection for compiling test fixtures. A Cargo test build can
//! leave a launcher without its shared Core in the ordinary release directory.
use std::env::consts::{DLL_PREFIX, DLL_SUFFIX, EXE_SUFFIX};
use std::path::{Path, PathBuf};

pub fn find_z42vm(root: &Path, configured: Option<&Path>) -> Option<PathBuf> {
    let runtime = root.join("artifacts/build/runtime");
    let library = format!("{DLL_PREFIX}z42{DLL_SUFFIX}");
    let launcher = format!("z42vm{EXE_SUFFIX}");
    let configured = configured.filter(|p| !p.as_os_str().is_empty());
    for profile in ["release-dynamic", "release", "debug"] {
        let dir = runtime.join(profile);
        let vm = dir.join(&launcher);
        if vm.is_file() && configured.map_or_else(
            || dir.join(&library).is_file() || runtime.join("native").join(&library).is_file(),
            Path::is_file,
        ) {
            return Some(vm);
        }
    }
    None
}
