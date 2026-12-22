//! Session-scoped package definitions shared across program instances.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use parking_lot::{Condvar, Mutex};
use rustc_hash::FxHashMap;

use super::DecodedProgram;
use crate::metadata::Module;
use crate::zpkg::image::PackageImage;

struct CachedProgram {
    image: Arc<PackageImage>,
    entry_hint: Option<String>,
    dependencies: Vec<crate::zpkg::format::ZpkgDep>,
    import_namespaces: Vec<String>,
    impl_pairs: Vec<(String, String)>,
    package_name: Option<String>,
    package_version: Option<String>,
    content_id: Option<String>,
    // Package registration consumes the decoded type registry before any
    // per-VM preparation. These descriptors are templates for that registry.
    type_registry: FxHashMap<String, Arc<crate::object::TypeDesc>>,
}

impl CachedProgram {
    fn from_decoded(decoded: DecodedProgram) -> Self {
        Self {
            image: decoded.module.image(),
            entry_hint: decoded.entry_hint,
            dependencies: decoded.dependencies,
            import_namespaces: decoded.import_namespaces,
            impl_pairs: decoded.impl_pairs,
            package_name: decoded.package_name,
            package_version: decoded.package_version,
            content_id: decoded.content_id,
            type_registry: decoded.module.type_registry,
        }
    }

    fn instantiate(&self) -> DecodedProgram {
        let mut module = Module::from_image(Arc::clone(&self.image));
        module.type_registry = self.type_registry.iter()
            .map(|(name, descriptor)| (name.clone(), descriptor.for_new_vm()))
            .collect();
        DecodedProgram {
            module,
            entry_hint: self.entry_hint.clone(),
            dependencies: self.dependencies.clone(),
            import_namespaces: self.import_namespaces.clone(),
            impl_pairs: self.impl_pairs.clone(),
            package_name: self.package_name.clone(),
            package_version: self.package_version.clone(),
            content_id: self.content_id.clone(),
        }
    }
}

enum Entry {
    Loading(Arc<Condvar>),
    Ready(Arc<CachedProgram>),
}

/// Programs in a session share decoded packages by content ID.
#[derive(Default)]
pub struct ImageCache {
    programs: Mutex<HashMap<String, Entry>>,
}

impl ImageCache {
    /// Reserve one decoder per content ID. Decoding runs outside the map lock,
    /// and its caller supplies a byte decoder without recursive cache access.
    pub(crate) fn program_for(
        &self,
        content_id: &str,
        decode: impl FnOnce() -> Result<DecodedProgram>,
    ) -> Result<DecodedProgram> {
        let mut programs = self.programs.lock();
        loop {
            match programs.get(content_id) {
                Some(Entry::Ready(program)) => {
                    let program = Arc::clone(program);
                    drop(programs);
                    return Ok(program.instantiate());
                }
                Some(Entry::Loading(completed)) => {
                    Arc::clone(completed).wait(&mut programs);
                }
                None => {
                    let completed = Arc::new(Condvar::new());
                    programs.insert(content_id.to_owned(), Entry::Loading(Arc::clone(&completed)));
                    drop(programs);
                    let loading = PendingDecode { cache: self, content_id, completed: Some(completed) };
                    let program = Arc::new(CachedProgram::from_decoded(decode()?));
                    loading.publish(Arc::clone(&program));
                    return Ok(program.instantiate());
                }
            }
        }
    }

    /// Number of successfully decoded packages held by the cache.
    pub fn len(&self) -> usize {
        self.programs.lock().values().filter(|entry| matches!(entry, Entry::Ready(_))).count()
    }

    pub fn is_empty(&self) -> bool {
        !self.programs.lock().values().any(|entry| matches!(entry, Entry::Ready(_)))
    }
}

/// Release the reservation and wake waiters on failure or unwind so another load can retry.
struct PendingDecode<'a> {
    cache: &'a ImageCache,
    content_id: &'a str,
    completed: Option<Arc<Condvar>>,
}

impl PendingDecode<'_> {
    fn publish(mut self, program: Arc<CachedProgram>) {
        let mut entries = self.cache.programs.lock();
        *entries.get_mut(self.content_id).expect("decode reservation") = Entry::Ready(program);
        drop(entries);
        self.completed.take().unwrap().notify_all();
    }
}

impl Drop for PendingDecode<'_> {
    fn drop(&mut self) {
        if let Some(completed) = self.completed.take() {
            self.cache.programs.lock().remove(self.content_id);
            completed.notify_all();
        }
    }
}

/// Content identity of raw decoded bytes. Equal content ⇒ equal key ⇒ one
/// shared image. (`blake3[..16]` hex, matching loader/package/decode.rs.)
pub fn content_id(bytes: &[u8]) -> String {
    let digest = blake3::hash(bytes);
    let mut hex = String::with_capacity(32);
    for byte in &digest.as_bytes()[..16] {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

#[cfg(test)]
#[path = "image_cache_tests.rs"]
mod tests;
