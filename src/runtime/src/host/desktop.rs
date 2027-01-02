//! Pinned directories for the self-contained desktop apphost.
use super::{ExecMode, FileKind, FileResolver, session};
use anyhow::{Context, Result, bail, ensure};
use std::{path::PathBuf, sync::Arc};

struct Desktop(PathBuf);

impl FileResolver for Desktop {
    fn local_package_path(&self, name: &str) -> Option<PathBuf> {
        if !name.ends_with(".zbin") || name.contains(['/', '\\', ':', '\0']) {
            return None;
        }
        Some(if name == "app.zbin" { self.0.join(name) } else { self.0.join("libs").join(name) })
    }

    fn resolve(&self, name: &str, kind: FileKind) -> Result<Option<Vec<u8>>> {
        let path = match kind {
            FileKind::RuntimeConfig if name == "app.runtimeconfig.toml" => self.0.join(name),
            FileKind::Zpkg => self.local_package_path(name).context("invalid desktop package name")?,
            _ => bail!("unexpected desktop file: {name}"),
        };
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if kind == FileKind::RuntimeConfig && e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }
}

fn execution_mode(text: &str) -> Result<Option<ExecMode>> {
    let (runtime, _) = crate::config::parse_config_tables(text, "app.runtimeconfig.toml")
        .map_err(anyhow::Error::msg)?;
    let Some(mode) = runtime.as_ref().and_then(|t| t.get("mode")) else { return Ok(None) };
    Ok(Some(match mode.as_str() {
        Some("full-interp" | "interp") => ExecMode::Interp,
        Some("full-jit" | "jit") => ExecMode::Jit,
        Some("full-aot" | "aot") => ExecMode::Aot,
        Some("aot-jit") => ExecMode::AotJit,
        Some("aot-interp") => ExecMode::AotInterp,
        _ => bail!("invalid desktop [runtime].mode"),
    }))
}

pub(super) fn configuration() -> Result<session::SessionConfig> {
    let exe = std::env::current_exe()?;
    let files = Desktop(exe.parent().context("missing executable directory")?.to_owned());
    let exec_mode = match files.resolve("app.runtimeconfig.toml", FileKind::RuntimeConfig)? {
        Some(bytes) => execution_mode(std::str::from_utf8(&bytes)?)?,
        None => None,
    };
    ensure!(session::mode_supported(exec_mode), "unsupported desktop execution mode {exec_mode:?}");
    Ok(session::SessionConfig {
        exec_mode,
        file_resolver: Some(Arc::new(files)),
        vfs: crate::pal::fs::default_vfs(),
    })
}

#[test]
fn desktop_packages_and_execution_are_explicit() {
    let root = PathBuf::from("bundle");
    let files = Desktop(root.clone());
    assert_eq!(files.local_package_path("app.zbin"), Some(root.join("app.zbin")));
    assert_eq!(files.local_package_path("z42.core.zbin"), Some(root.join("libs/z42.core.zbin")));
    assert!(files.local_package_path("../external.zbin").is_none());
    assert!(matches!(execution_mode("[runtime]\nmode='full-aot'"), Ok(Some(ExecMode::Aot))));
    assert!(execution_mode("[runtime]\nmode='unknown'").is_err());
}
