//! Process-lifetime native module entries supplied by statically or shared-linked hosts.
use anyhow::{Result, bail};
use parking_lot::RwLock;
use std::{collections::HashMap, sync::OnceLock};
pub use z42_abi::module::Z42NativeModuleEntryFn as NativeModuleEntry;

#[derive(Default)]
struct Providers(RwLock<HashMap<String, (NativeModuleEntry, super::NativeOrigin)>>);
impl Providers {
    #[cfg(test)]
    fn register(&self, name: &str, entry: NativeModuleEntry) -> Result<()> {
        self.register_source(name, entry, super::NativeOrigin::StaticLink)
    }
    fn register_source(
        &self,
        name: &str,
        entry: NativeModuleEntry,
        origin: super::NativeOrigin,
    ) -> Result<()> {
        validate_name(name)?;
        let mut providers = self.0.write();
        if let Some(previous) = providers.get(name) {
            if !std::ptr::fn_addr_eq(previous.0, entry) || previous.1 != origin {
                bail!("native library `{name}` already has a different linked module entry");
            }
        } else {
            providers.insert(name.to_owned(), (entry, origin));
        }
        Ok(())
    }

    fn resolve_with_policy(
        &self,
        library: &str,
        policy: &super::NativeLoading,
    ) -> Option<Result<NativeModuleEntry>> {
        let (entry, origin) = self.0.read().get(library).copied()?;
        Some(policy.check(origin).map(|()| entry))
    }

    #[cfg(test)]
    fn resolve(&self, library: &str) -> Option<Result<NativeModuleEntry>> {
        self.resolve_with_policy(library, &Default::default())
    }
}

fn providers() -> &'static Providers {
    static PROVIDERS: OnceLock<Providers> = OnceLock::new();
    PROVIDERS.get_or_init(Providers::default)
}

/// Supply a statically linked native module entry without calling it during registration.
///
/// # Safety
/// Register before creating hosts or invoking code. The entry and its returned descriptor
/// and callbacks must remain valid for the process lifetime and support concurrent calls.
pub(crate) unsafe fn register_static_module(name: &str, entry: NativeModuleEntry) -> Result<()> {
    providers().register_source(name, entry, super::NativeOrigin::StaticLink)
}

/// Register a module entry supplied by a shared-library link dependency.
///
/// # Safety
/// The entry and library must remain valid through process exit.
pub(crate) unsafe fn register_shared_module(name: &str, entry: NativeModuleEntry) -> Result<()> {
    providers().register_source(name, entry, super::NativeOrigin::SharedLink)
}

/// Unified C entry symbol name for dynamic library discovery (`z42_<short>_module`).
pub(crate) fn module_entry_symbol(library: &str) -> String {
    let short = library.strip_prefix("z42_").unwrap_or(library);
    format!("z42_{short}_module")
}

pub(crate) fn resolve_module_entry(
    library: &str,
    policy: &super::NativeLoading,
) -> Option<Result<NativeModuleEntry>> {
    if let Some(result) = providers().resolve_with_policy(library, policy) {
        return Some(result);
    }
    if let Some((_, entry)) = crate::LINKED_NATIVE_MODULES
        .iter()
        .find(|(name, _)| *name == library)
    {
        return Some(policy.check(super::NativeOrigin::StaticLink).map(|()| *entry));
    }
    None
}

#[cfg(test)]
#[path = "linked_modules_tests.rs"]
mod tests;

pub(crate) fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() || name.bytes().any(|byte| matches!(byte, 0 | b'/' | b'\\')) {
        bail!("invalid logical native library name");
    }
    Ok(())
}
