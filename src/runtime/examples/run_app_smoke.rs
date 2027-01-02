//! Run a packed application from an application-owned set of directories.
//!
//! Z42_LIBS=<libs> cargo run -p z42 --example run_app_smoke -- <app.zbin> [args...]

use std::{path::{Path, PathBuf}, sync::Arc};

use z42::host::{FileKind, FileResolver, rust::{Host, HostConfig}};

struct AppFiles(Vec<PathBuf>);

impl FileResolver for AppFiles {
    fn resolve(&self, name: &str, _: FileKind) -> anyhow::Result<Option<Vec<u8>>> {
        for directory in &self.0 {
            match std::fs::read(directory.join(name)) {
                Ok(bytes) => return Ok(Some(bytes)),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            }
        }
        Ok(None)
    }
}

fn main() -> anyhow::Result<()> {
    register()?;
    let mut args = std::env::args().skip(1);
    let app = args.next().ok_or_else(|| anyhow::anyhow!("usage: run_app_smoke <app.zbin> [args...]"))?;
    let path = Path::new(&app);
    let name = path.file_name().and_then(std::ffi::OsStr::to_str)
        .ok_or_else(|| anyhow::anyhow!("expected a .zbin application path"))?;
    let mut roots = vec![path.parent().unwrap_or(Path::new("")).to_owned()];
    if let Some(libs) = std::env::var_os("Z42_LIBS") { roots.push(PathBuf::from(libs)); }
    let host = Host::new(HostConfig {
        file_resolver: Some(Arc::new(AppFiles(roots))),
        ..Default::default()
    })?;
    host.run_app(name, None, args.collect())?;
    Ok(())
}

fn register() -> anyhow::Result<()> {
    #[cfg(feature = "interp")]
    unsafe { z42::components::abi::register_static_component(z42::components::abi::Z42_COMPONENT_ID_INTERP, z42_interp::z42_interp_init)?; }
    #[cfg(all(feature = "jit", z42_jit_supported))]
    unsafe { z42::components::abi::register_static_component(z42::components::abi::Z42_COMPONENT_ID_JIT, z42_jit::component::z42_jit_init)?; }
    #[cfg(all(feature = "aot", z42_aot_supported))]
    unsafe { z42::components::abi::register_static_component(z42::components::abi::Z42_COMPONENT_ID_AOT, z42_aot::z42_aot_init)?; }
    Ok(())
}
