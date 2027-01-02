//! Read-only source for a program's dependencies and startup configuration.

use std::path::Path;

use crate::zpkg::format::{ZBC_MAGIC, ZPKG_MAGIC};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum FileKind {
    Zpkg = 1,
    Zbc = 2,
    RuntimeConfig = 3,
}

impl FileKind {
    pub(crate) fn for_dependency(name: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !name.contains(['\\', ':', '\0', '\n', '\r'])
                && !name.split('/').any(|part| matches!(part, "" | "." | "..")),
            "invalid dependency file name `{name}`",
        );
        match Path::new(name).extension().and_then(|suffix| suffix.to_str()) {
            Some("zbin") => Ok(Self::Zpkg),
            Some("zbc") => Ok(Self::Zbc),
            _ => anyhow::bail!("unsupported dependency file name `{name}`"),
        }
    }

    pub(crate) fn validate_code(self, bytes: &[u8]) -> bool {
        match self {
            Self::Zpkg => bytes.starts_with(&ZPKG_MAGIC),
            Self::Zbc => bytes.starts_with(&ZBC_MAGIC),
            Self::RuntimeConfig => false,
        }
    }
}

/// Supply bytes for the given exact logical name. A miss leaves the file unresolved.
pub trait FileResolver: Send + Sync {
    fn resolve(&self, name: &str, kind: FileKind) -> anyhow::Result<Option<Vec<u8>>>;

    /// Opt in to native sidecar discovery only for trusted local packages.
    /// A byte resolver's logical names never imply filesystem access.
    fn local_package_path(&self, _name: &str) -> Option<std::path::PathBuf> { None }
}
