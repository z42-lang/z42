//! `z42-host` — Tier 2 ergonomic Rust wrapper for the embedding API.
//!
//! Rust and C use the same session operations. This adapter provides typed errors,
//! `Drop`-based cleanup, and owned Rust output callbacks.
//!
//! Spec: docs/internals/src/runtime/embedding.md (§5 Tier 2 Rust API).
//!
//! ```no_run
//! use std::sync::Arc;
//! use z42::host::rust::{Host, HostConfig, HostExecMode, MapResolver};
//!
//! # fn run() -> anyhow::Result<()> {
//! let files = Arc::new(MapResolver::new());
//! files.insert("hello.zbin", std::fs::read("hello.zbin")?);
//! files.insert("z42.core.zbin", std::fs::read("libs/z42.core.zbin")?);
//! let host = Host::new(HostConfig {
//!     exec_mode: HostExecMode::Interp,
//!     file_resolver: Some(files),
//!     ..Default::default()
//! })?;
//! host.run_app("hello.zbin", None, Vec::new())?;
//! # Ok(())
//! # }
//! ```
//!
//! The `Host` is a process singleton in v0.1; constructing two
//! concurrently returns `HostError::AlreadyInit`. Multi-instance lands
//! in a future iteration (see embedding.md §12 Deferred).

use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::Arc;

use z42_abi::{
    Z42_VALUE_TAG_BOOL, Z42_VALUE_TAG_F64, Z42_VALUE_TAG_I64, Z42_VALUE_TAG_NULL, Z42Value,
};

use super::{c_marshal, session, Z42HostStatus};
use crate::pal::console::{HostSinks, OutputSink};

pub use super::{FileKind, FileResolver};
pub use z42::pal::fs::Vfs;

// ── Public types ────────────────────────────────────────────────────────

/// Execution backend. `Default` lets the runtime / `.zbc` metadata
/// decide; explicit modes fail with `HostError::FeatureOff` if the
/// runtime was built without that feature (see
/// `docs/internals/src/runtime/cross-platform.md`).
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum HostExecMode {
    #[default]
    Default,
    Interp,
    Jit,
    Aot,
    AotJit,
    AotInterp,
}

impl HostExecMode {
    fn session_mode(self) -> Option<super::ExecMode> {
        match self {
            Self::Default => None,
            Self::Interp => Some(super::ExecMode::Interp),
            Self::Jit => Some(super::ExecMode::Jit),
            Self::Aot => Some(super::ExecMode::Aot),
            Self::AotJit => Some(super::ExecMode::AotJit),
            Self::AotInterp => Some(super::ExecMode::AotInterp),
        }
    }
}

/// Configuration handed to [`Host::new`].
pub struct HostConfig {
    pub exec_mode: HostExecMode,
    pub stdout: Option<Box<dyn Fn(&[u8]) + Send + Sync + 'static>>,
    pub stderr: Option<Box<dyn Fn(&[u8]) + Send + Sync + 'static>>,
    pub file_resolver: Option<Arc<dyn FileResolver>>,
    /// Files available to managed application code. Named dependencies use file_resolver.
    pub vfs: Option<Arc<dyn Vfs>>,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            exec_mode: HostExecMode::Default,
            stdout: None,
            stderr: None,
            file_resolver: None,
            vfs: None,
        }
    }
}

/// A resolver for startup files already read into application memory.
///
/// ```no_run
/// # use z42::host::rust::MapResolver;
/// let r = MapResolver::new();
/// r.insert("z42.core.zbin", std::fs::read("z42.core.zbin").unwrap());
/// ```
pub struct MapResolver {
    map: std::sync::RwLock<std::collections::HashMap<String, Vec<u8>>>,
}

impl MapResolver {
    pub fn new() -> Self {
        Self {
            map: std::sync::RwLock::new(std::collections::HashMap::new()),
        }
    }

    pub fn insert(&self, file_name: &str, bytes: Vec<u8>) {
        if let Ok(mut g) = self.map.write() {
            g.insert(file_name.to_owned(), bytes);
        }
    }

    pub fn with(file_name: &str, bytes: Vec<u8>) -> Arc<Self> {
        let r = Self::new();
        r.insert(file_name, bytes);
        Arc::new(r)
    }
}

impl Default for MapResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl FileResolver for MapResolver {
    fn resolve(&self, file_name: &str, _: FileKind) -> anyhow::Result<Option<Vec<u8>>> {
        let files = self.map.read().map_err(|_| anyhow::anyhow!("file resolver map is poisoned"))?;
        Ok(files.get(file_name).cloned())
    }
}

/// Errors surfaced by the Rust host API, with the runtime diagnostic.
#[derive(Debug, Clone)]
pub enum HostError {
    AlreadyInit(String),
    NotInit(String),
    BadConfig(String),
    FeatureOff(String),
    BadZbc(String),
    EntryNotFound(String),
    ArgMismatch(String),
    VmException(String),
    /// Fatal VM error (stack overflow); the VM must be shut down.
    Fatal(String),
    Internal(String),
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (tag, msg) = match self {
            Self::AlreadyInit(m) => ("AlreadyInit", m),
            Self::NotInit(m) => ("NotInit", m),
            Self::BadConfig(m) => ("BadConfig", m),
            Self::FeatureOff(m) => ("FeatureOff", m),
            Self::BadZbc(m) => ("BadZbc", m),
            Self::EntryNotFound(m) => ("EntryNotFound", m),
            Self::ArgMismatch(m) => ("ArgMismatch", m),
            Self::VmException(m) => ("VmException", m),
            Self::Fatal(m) => ("Fatal", m),
            Self::Internal(m) => ("Internal", m),
        };
        write!(f, "{tag}: {msg}")
    }
}

impl std::error::Error for HostError {}

/// A primitive value crossing the host ABI. H2 only supports null + i64
/// + f64 + bool; strings / objects / arrays land in H3.
#[derive(Debug, Copy, Clone)]
pub struct HostValue(Z42Value);

impl HostValue {
    pub fn null() -> Self {
        Self(super::c_marshal::raw_value(Z42_VALUE_TAG_NULL, 0))
    }
    pub fn i64(v: i64) -> Self {
        Self(super::c_marshal::raw_value(Z42_VALUE_TAG_I64, v as u64))
    }
    pub fn f64(v: f64) -> Self {
        Self(super::c_marshal::raw_value(Z42_VALUE_TAG_F64, v.to_bits()))
    }
    pub fn bool(v: bool) -> Self {
        Self(super::c_marshal::raw_value(
            Z42_VALUE_TAG_BOOL,
            if v { 1 } else { 0 },
        ))
    }

    pub fn is_null(self) -> bool {
        self.0.tag == Z42_VALUE_TAG_NULL
    }
    pub fn as_i64(self) -> Option<i64> {
        if self.0.tag == Z42_VALUE_TAG_I64 {
            Some(self.0.payload as i64)
        } else {
            None
        }
    }
    pub fn as_f64(self) -> Option<f64> {
        if self.0.tag == Z42_VALUE_TAG_F64 {
            Some(f64::from_bits(self.0.payload))
        } else {
            None
        }
    }
    pub fn as_bool(self) -> Option<bool> {
        if self.0.tag == Z42_VALUE_TAG_BOOL {
            Some(self.0.payload != 0)
        } else {
            None
        }
    }

    pub fn raw(self) -> Z42Value {
        self.0
    }
}

/// Handle for the process-wide embedding session. Dropping it closes that session.
pub struct Host {
    token: usize,
    // A Host can move between threads; clients drive it from one thread at a time.
    _not_sync: PhantomData<Cell<()>>,
}

/// Loaded program in the embedding session.
pub struct HostModule {
    token: usize,
    _not_sync: PhantomData<Cell<()>>,
}

/// Resolved entry (function or static method).
pub struct Entry {
    token: usize,
    _not_sync: PhantomData<Cell<()>>,
}

impl Host {
    pub fn new(cfg: HostConfig) -> Result<Self, HostError> {
        let mode = cfg.exec_mode.session_mode();
        if !session::mode_supported(mode) {
            return Err(HostError::FeatureOff(format!(
                "z42_host_initialize: exec_mode {:?} requires a feature disabled at compile time", cfg.exec_mode
            )));
        }
        let config = session::SessionConfig {
            exec_mode: mode,
            file_resolver: cfg.file_resolver,
            vfs: cfg.vfs.unwrap_or_else(crate::pal::fs::default_vfs),
        };
        let sinks = HostSinks::new(
            cfg.stdout.map(OutputSink::rust),
            cfg.stderr.map(OutputSink::rust),
        );
        let token = session_call("z42_host_initialize", || session::initialize(config, sinks))?;
        Ok(Self {
            token,
            _not_sync: PhantomData,
        })
    }

    /// Run a packed application by its resolver name, using the package entry by default.
    pub fn run_app(&self, name: &str, entry: Option<&str>, args: Vec<String>) -> Result<(), HostError> {
        session_call("z42_host_run_app", || session::run_app(self.token, name, entry, args))
    }

    pub fn load_zbc(&self, bytes: &[u8]) -> Result<HostModule, HostError> {
        self.load_bytes(None, bytes)
    }

    pub fn load_bytes(&self, name: Option<&str>, bytes: &[u8]) -> Result<HostModule, HostError> {
        session_call("z42_host_load_bytes", || session::load(self.token, name, bytes)).map(|token| HostModule {
            token,
            _not_sync: PhantomData,
        })
    }

    pub fn resolve_entry(&self, module: &HostModule, fqn: &str) -> Result<Entry, HostError> {
        if fqn.as_bytes().contains(&0) {
            return Err(HostError::BadConfig("fqn contains NUL".into()));
        }
        session_call("z42_host_resolve_entry", || {
            session::resolve(self.token, module.token, fqn)
        })
        .map(|token| Entry {
            token,
            _not_sync: PhantomData,
        })
    }

    pub fn invoke(&self, entry: &Entry, args: &[HostValue]) -> Result<HostValue, HostError> {
        session_call("z42_host_invoke", || {
            c_marshal::invoke(self.token, entry.token, args.iter().map(|value| &value.0))
        })
        .map(HostValue)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = session_call("z42_host_shutdown", || session::shutdown(self.token));
    }
}

fn session_call<T>(
    operation: &'static str,
    f: impl FnOnce() -> Result<T, session::Failure>,
) -> Result<T, HostError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .map_err(|_| HostError::Internal(format!("{operation}: internal panic")))?
        .map_err(|error| translate_failure(error, operation))
}

fn translate_failure(failure: session::Failure, ctx: &'static str) -> HostError {
    let detail = format!("{ctx}: {}", failure.message);
    match failure.status {
        Z42HostStatus::Ok => {
            HostError::Internal(format!("{ctx} returned OK but caller raised it as error"))
        }
        Z42HostStatus::AlreadyInit => HostError::AlreadyInit(detail),
        Z42HostStatus::NotInit => HostError::NotInit(detail),
        Z42HostStatus::BadConfig => HostError::BadConfig(detail),
        Z42HostStatus::FeatureOff => HostError::FeatureOff(detail),
        Z42HostStatus::BadZbc => HostError::BadZbc(detail),
        Z42HostStatus::EntryNotFound => HostError::EntryNotFound(detail),
        Z42HostStatus::ArgMismatch => HostError::ArgMismatch(detail),
        Z42HostStatus::VmException => HostError::VmException(detail),
        Z42HostStatus::Fatal => HostError::Fatal(detail),
        Z42HostStatus::Internal => HostError::Internal(detail),
    }
}
