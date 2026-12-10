use std::{env, error::Error, fs, sync::Arc};
use z42::host::rust::{ExecMode, Host, HostConfig, MapResolver};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let app = args.next().ok_or("missing hello-host.zpkg path")?;
    let core = args.next().ok_or("missing z42.core.zpkg path")?;

    let files = Arc::new(MapResolver::new());
    files.insert("hello-host.zpkg", fs::read(app)?);
    files.insert("z42.core.zpkg", fs::read(core)?);
    let host = Host::new(HostConfig {
        exec_mode: ExecMode::Interp,
        file_resolver: Some(files),
        ..Default::default()
    })?;
    host.run_app("hello-host.zpkg", None, Vec::new())?;
    Ok(())
}
