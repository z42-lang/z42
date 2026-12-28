//! `MemoryFs` — an instance-owned `path → bytes` map. The default VFS where the target has
//! no OS file system (wasm); an embedder [`mount`](MemoryFs::mount)s the stdlib / compiler
//! zpkgs into one and hands it to the VMs it creates, after which `DepScan` / z42c /
//! scripting run unchanged.
//!
//! Read / glob / exists are the compile-critical ops (DepScan). Write ops mutate the map;
//! `write_atomic` swaps the file under the store lock. Directory semantics are
//! derived from complete path components. Web stores also retain explicitly created
//! directories, including empty ones, under the same lock as file contents.
use parking_lot::RwLock;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::io::{Error, ErrorKind, Result};

use std::sync::Arc;
use super::stream::{Contents, FileData, MemoryFile};
use super::{glob_match, OpenMode, Vfs, VfsFile};

/// In-memory file system. Each instance is its own store: two VMs handed two instances
/// never see each other's files; VMs sharing one `Arc<MemoryFs>` share it.
#[derive(Debug, Default)]
pub struct MemoryFs {
    store: RwLock<Store>,
}

#[derive(Debug, Default)]
struct Store {
    files: HashMap<String, Contents>,
    // Slash-terminated prefixes. Mount-only stores keep their implicit directory semantics.
    directories: Option<BTreeSet<String>>,
}

impl Store {
    fn writable(&mut self, key: String) -> &Contents {
        let track = self.directories.is_some();
        self.files.entry(key).or_insert_with(|| FileData::shared(Vec::new(), track))
    }

    fn mount(&mut self, key: String, bytes: Vec<u8>) {
        self.files.insert(key, FileData::shared(bytes, self.directories.is_some()));
    }

    fn paths(&self) -> impl Iterator<Item = &String> {
        self.files.keys().chain(self.directories.iter().flatten())
    }

    fn parent_exists(&self, key: &str) -> bool {
        let Some(dirs) = &self.directories else { return true };
        let Some(end) = key.rfind('/') else { return true };
        let parent = &key[..=end];
        parent == "/" || dirs.contains(parent)
            || self.files.keys().any(|p| descendant(p, parent).is_some())
    }

    fn check_file(&self, key: &str) -> Result<()> {
        if let Some(dirs) = &self.directories {
            let prefix = directory_prefix(key);
            if dirs.contains(&prefix) || self.files.keys().any(|p| descendant(p, &prefix).is_some()) {
                return Err(Error::new(ErrorKind::IsADirectory, key.to_owned()));
            }
            self.check_parents(key)?;
        }
        Ok(())
    }

    fn check_destination(&self, key: &str) -> Result<()> {
        self.check_file(key)?;
        if !self.parent_exists(key) { return Err(not_mounted(key)); }
        Ok(())
    }

    fn check_parents(&self, path: &str) -> Result<()> {
        for (end, _) in path.match_indices('/') {
            if end > 0 && self.files.contains_key(&path[..end]) {
                return Err(Error::new(ErrorKind::NotADirectory, path[..end].to_owned()));
            }
        }
        Ok(())
    }
}

impl MemoryFs {
    pub fn new() -> Self {
        Self::default()
    }

    /// Writable Web VM store, including empty directories created by the program.
    pub(crate) fn with_directories() -> Self {
        // Web has a temp root even before the first CreateTempDir call.
        let directories = Some(BTreeSet::from(["/tmp/".to_owned()]));
        Self { store: RwLock::new(Store { directories, ..Store::default() }) }
    }

    /// Host assets may introduce implicit prefixes without a preceding mkdir.
    #[cfg(any(test, all(target_arch = "wasm32", feature = "static-embedding")))]
    pub(crate) fn write_asset(&self, path: &str, bytes: &[u8]) -> Result<()> {
        let key = file_key(path);
        let mut store = self.store.write();
        store.check_file(&key)?;
        store.mount(key.into_owned(), bytes.to_vec());
        Ok(())
    }

    /// Add (or replace) a virtual file. The embedder's way to populate the store before
    /// any VM runs on it.
    pub fn mount(&self, path: &str, bytes: Vec<u8>) {
        self.store.write().mount(file_key(path).into_owned(), bytes);
    }
}

fn file_key(path: &str) -> Cow<'_, str> {
    // Mount paths use `/`. Windows Path::join may produce `\` for the same path.
    if cfg!(windows) && path.contains('\\') {
        return Cow::Owned(path.replace('\\', "/"));
    }
    Cow::Borrowed(path)
}

fn directory_prefix(dir: &str) -> String {
    let mut prefix = file_key(dir).into_owned();
    if !prefix.is_empty() {
        prefix.truncate(prefix.trim_end_matches('/').len());
        prefix.push('/');
    }
    prefix
}

fn descendant<'a>(file: &'a str, prefix: &str) -> Option<&'a str> {
    let path = file.strip_prefix(prefix)?;
    // Keep the empty (relative) directory separate from the absolute root `/`.
    if cfg!(windows) && prefix.is_empty() && std::path::Path::new(path).has_root() {
        return None;
    }
    (!path.is_empty() && !path.starts_with('/')).then_some(path)
}

fn child_names<'a>(store: &'a Store, prefix: &str) -> BTreeSet<&'a str> {
    store.paths()
        .filter_map(|path| descendant(path, prefix))
        .map(|path| path.split_once('/').map_or(path, |(name, _)| name))
        .collect()
}

fn not_mounted(path: &str) -> Error {
    Error::new(ErrorKind::NotFound, format!("vfs: `{path}` not mounted"))
}

impl Vfs for MemoryFs {
    fn open(&self, path: &str, mode: OpenMode) -> Result<Arc<dyn VfsFile>> {
        let key = file_key(path);
        let mut store = self.store.write();
        store.check_file(&key)?;
        let data = if mode == OpenMode::Read {
            store.files.get(key.as_ref()).cloned().ok_or_else(|| not_mounted(path))?
        } else {
            if !store.parent_exists(&key) { return Err(not_mounted(path)); }
            let new_file = !store.files.contains_key(key.as_ref());
            let data = store.writable(key.into_owned()).clone();
            if new_file || mode == OpenMode::Write { data.write().replace(Vec::new()); }
            data
        };
        Ok(Arc::new(MemoryFile { data, mode, position: Default::default() }))
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let key = file_key(path);
        let store = self.store.read();
        if let Some(data) = store.files.get(key.as_ref()) { return Ok(data.read().bytes.clone()); }
        store.check_file(&key)?;
        Err(not_mounted(path))
    }
    fn read_to_string(&self, path: &str) -> Result<String> {
        let bytes = self.read(path)?;
        String::from_utf8(bytes).map_err(|e| Error::new(ErrorKind::InvalidData, format!("vfs: `{path}` not utf8: {e}")))
    }
    fn write(&self, path: &str, bytes: &[u8]) -> Result<()> {
        let key = file_key(path);
        let mut store = self.store.write();
        store.check_destination(&key)?;
        store.writable(key.into_owned()).write().replace(bytes.to_vec());
        Ok(())
    }
    fn append(&self, path: &str, bytes: &[u8]) -> Result<()> {
        let key = file_key(path);
        let mut store = self.store.write();
        store.check_destination(&key)?;
        let mut data = store.writable(key.into_owned()).write();
        data.bytes.extend_from_slice(bytes);
        data.touch();
        Ok(())
    }
    fn exists(&self, path: &str) -> bool {
        self.store.read().files.contains_key(file_key(path).as_ref())
    }
    fn is_dir(&self, dir: &str) -> bool {
        let prefix = directory_prefix(dir);
        let store = self.store.read();
        store.directories.as_ref().is_some_and(|dirs| dirs.contains(&prefix))
            || store.paths().any(|path| descendant(path, &prefix).is_some())
    }
    fn remove_file(&self, path: &str) -> Result<()> {
        let key = file_key(path);
        let mut store = self.store.write();
        if store.files.remove(key.as_ref()).is_none() && store.directories.is_some() {
            store.check_file(&key)?;
            return Err(not_mounted(path));
        }
        Ok(())
    }
    fn remove_dir(&self, dir: &str, recursive: bool) -> Result<()> {
        let prefix = directory_prefix(dir);
        let mut store = self.store.write();
        let children = store.paths().any(|path| descendant(path, &prefix).is_some());
        if !recursive && children {
            return Err(Error::new(ErrorKind::DirectoryNotEmpty, format!("vfs: `{dir}` is not empty")));
        }
        if let Some(dirs) = &mut store.directories {
            if !dirs.remove(&prefix) && !children {
                return Err(not_mounted(dir));
            }
            if recursive {
                dirs.retain(|path| descendant(path, &prefix).is_none());
            }
        }
        if recursive {
            store.files.retain(|path, _| descendant(path, &prefix).is_none());
        }
        Ok(())
    }
    fn copy(&self, src: &str, dst: &str) -> Result<()> {
        let data = self.read(src)?;
        let key = file_key(dst);
        let mut store = self.store.write();
        store.check_destination(&key)?;
        store.writable(key.into_owned()).write().replace(data);
        Ok(())
    }
    fn rename(&self, src: &str, dst: &str) -> Result<()> {
        let mut store = self.store.write();
        let key = file_key(dst);
        store.check_destination(&key)?;
        let bytes = store.files.remove(file_key(src).as_ref()).ok_or_else(|| not_mounted(src))?;
        store.files.insert(key.into_owned(), bytes);
        Ok(())
    }
    fn create_dir_all(&self, path: &str) -> Result<()> {
        let mut store = self.store.write();
        if store.directories.is_none() {
            return Ok(());
        }
        let prefix = directory_prefix(path);
        store.check_parents(&prefix)?;
        if let Some(dirs) = &mut store.directories {
            for (end, _) in prefix.match_indices('/') {
                dirs.insert(prefix[..=end].to_owned());
            }
        }
        Ok(())
    }
    fn modified_ms(&self, path: &str) -> Result<i64> {
        let store = self.store.read();
        if store.directories.is_none() { return Ok(0); }
        store.files.get(file_key(path).as_ref())
            .map(|data| data.read().modified_ms.unwrap_or(0))
            .ok_or_else(|| not_mounted(path))
    }
    fn file_len(&self, path: &str) -> Result<u64> {
        self.store
            .read()
            .files
            .get(file_key(path).as_ref())
            .map(|data| data.read().bytes.len() as u64)
            .ok_or_else(|| not_mounted(path))
    }
    fn read_dir(&self, dir: &str) -> Result<Vec<String>> {
        let prefix = directory_prefix(dir);
        let store = self.store.read();
        let children = child_names(&store, &prefix);
        if let Some(dirs) = &store.directories {
            if children.is_empty() && !prefix.is_empty() && prefix != "/" && !dirs.contains(&prefix) {
                if store.files.contains_key(prefix.trim_end_matches('/')) {
                    return Err(ErrorKind::NotADirectory.into());
                }
                return Err(not_mounted(dir));
            }
        }
        Ok(children.into_iter().map(str::to_owned).collect())
    }
    fn glob(&self, dir: &str, pattern: &str) -> Result<Vec<String>> {
        let prefix = directory_prefix(dir);
        Ok(child_names(&self.store.read(), &prefix).into_iter()
            .filter(|name| glob_match(pattern, name))
            .map(|name| format!("{prefix}{name}"))
            .collect())
    }
    /// No fsync in memory — a plain write is already all-or-nothing under the map lock.
    fn parent_exists(&self, path: &str) -> bool {
        self.store.read().parent_exists(&file_key(path))
    }
    fn write_atomic(&self, path: &str, bytes: &[u8]) -> Result<()> {
        // Replacement detaches old handles from the new contents.
        let key = file_key(path);
        let mut store = self.store.write();
        store.check_destination(&key)?;
        let data = FileData::shared(bytes.to_vec(), store.directories.is_some());
        data.write().touch();
        store.files.insert(key.into_owned(), data);
        Ok(())
    }
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod memory_tests;
