//! File system / environment / clock builtins (builtin ABI v2 — the `typed` module).
//!
//! - **Path-based file ops go through the VM's file system** (`ctx.vfs()`, a
//!   [`pal::fs::Vfs`](crate::pal::fs::Vfs)): `LocalFs` on disk, `MemoryFs` on wasm or
//!   wherever the VM's creator chose one. They return `std::io::Error`. FileStream handles,
//!   links and permission bits are OS operations and stay on `std::fs` / `pal::fs`.
//! - **Errors are .NET's** ([`fs_error`]): a missing file → `FileNotFoundException`, a
//!   missing directory (or a missing part of the path) → `DirectoryNotFoundException`,
//!   permission denied / a directory where a file is expected → `UnauthorizedAccessException`,
//!   a path too long → `PathTooLongException`, anything else → `IOException` with the OS
//!   message and the path; a null argument → `ArgumentNullException`, an empty path →
//!   `ArgumentException`. All of them are `IOException` or `Exception` subclasses, so
//!   handlers that caught `Exception` still catch them.
//! - **Every call that reads, writes, opens, creates or enumerates runs parked**
//!   (`blocking` / [`Blocking`]): a collection another thread starts does not wait for a
//!   slow disk, a network file system or a FIFO. Path strings and byte payloads are copied
//!   out before parking, results become `Value`s after unparking. The stat-only probes
//!   (`Exists`, `GetSize`, `GetLastWriteTime`, FileStream `Length` / `Position` / `Seek`)
//!   run unparked: a park retires the thread's allocation buffer (`threads::safepoint`), which
//!   costs more than the `stat` itself — a `File.Exists` loop ran 2.6× slower parked.
//! - **FileStream handles** (`__file_open` …): the slot table in `fs::FsState`
//!   holds `Arc<File>`; an operation clones the `Arc` under the table lock, drops the lock,
//!   then does the syscall — no syscall ever runs under the global lock (it used to:
//!   every FileStream read / write in the process serialized on it, and a thread blocked
//!   in a read held it while unparked, stalling every collection).
//!
//! [`Blocking`]: crate::exec::builtin_abi::Blocking

/// Application data supplied by the facade. Returning owned Rust strings releases
/// the provider's lock before the builtin allocates managed values.
pub(crate) trait ProgramArgs: Send + Sync {
    fn program_args(&self) -> Vec<String>;
}

pub(crate) struct FsState {
    slots: crate::corelib::resource_registry::ResourceRegistry<FileHandleSlot>,
    args: Arc<dyn ProgramArgs>,
}

impl FsState {
    pub(crate) fn new(args: Arc<dyn ProgramArgs>) -> Self {
        Self { slots: Default::default(), args }
    }
}

pub(super) fn state(ctx: &crate::vm::VmContext) -> Result<&FsState, crate::exec::builtin_abi::BuiltinError> {
    crate::corelib::resource_registry::state(ctx)
}

use crate::exec::builtin_abi::{Blocking, BuiltinError};
use crate::pal::fs::Vfs;
use crate::vm::VmContext;
use std::io::ErrorKind;
use std::sync::Arc;

/// What a path-based operation expected to find — decides what a missing path means.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PathRole {
    /// An existing file (read, open for reading, delete, stat, copy / move source).
    File,
    /// A file to create or write (its directory must exist).
    Create,
    /// An existing directory (enumerate, delete, `cd`).
    Dir,
}

/// Map an error on the OS path `path` to the exception .NET throws for it — [`vfs_error`]
/// on the OS file system, for the operations that bypass the VM's VFS (FileStream,
/// links, `Stdio.ToFile`).
pub(crate) fn fs_error(e: std::io::Error, path: &str, role: PathRole) -> BuiltinError {
    vfs_error(&crate::pal::fs::LocalFs, e, path, role)
}

/// Map an error on `path` in the file system `fs` to the exception .NET throws for it
/// (`Interop.GetExceptionForIoErrno`).
///
/// | `io::ErrorKind` | exception | message |
/// |---|---|---|
/// | `NotFound`, role `File`, parent directory exists | `FileNotFoundException` | `Could not find file '<path>'.` |
/// | `NotFound`, otherwise | `DirectoryNotFoundException` | `Could not find a part of the path '<path>'.` |
/// | `PermissionDenied`, `IsADirectory` (role `File` / `Create`) | `UnauthorizedAccessException` | `Access to the path '<path>' is denied.` |
/// | `InvalidFilename` (`ENAMETOOLONG`) | `PathTooLongException` | `The path '<path>' is too long, or a component of the specified path is too long.` |
/// | `AlreadyExists` | `IOException` | `The file '<path>' already exists.` |
/// | `InvalidInput` (a NUL in the path …) | `ArgumentException` | the OS message |
/// | `Unsupported` (wasm: no such OS facility) | `NotSupportedException` | the OS message |
/// | anything else | `IOException` | `<OS message> : '<path>'` |
pub(crate) fn vfs_error(fs: &dyn Vfs, e: std::io::Error, path: &str, role: PathRole) -> BuiltinError {
    match e.kind() {
        ErrorKind::NotFound => {
            if role == PathRole::File && parent_exists(fs, path) {
                BuiltinError::FileNotFound(format!("Could not find file '{path}'."))
            } else {
                BuiltinError::DirectoryNotFound(format!("Could not find a part of the path '{path}'."))
            }
        }
        ErrorKind::PermissionDenied => denied(path),
        ErrorKind::IsADirectory if role != PathRole::Dir => denied(path),
        ErrorKind::InvalidFilename if crate::pal::fs::is_name_too_long(&e) => BuiltinError::PathTooLong(format!(
            "The path '{path}' is too long, or a component of the specified path is too long.")),
        ErrorKind::AlreadyExists => BuiltinError::Io(format!("The file '{path}' already exists.")),
        ErrorKind::InvalidInput => BuiltinError::Argument(e.to_string()),
        ErrorKind::Unsupported => BuiltinError::NotSupported(e.to_string()),
        _ => BuiltinError::Io(format!("{e} : '{path}'")),
    }
}

fn denied(path: &str) -> BuiltinError {
    BuiltinError::UnauthorizedAccess(format!("Access to the path '{path}' is denied."))
}


/// Whether `path`'s directory exists — a missing file in an existing directory is
/// `FileNotFound`, a missing directory `DirectoryNotFound` (.NET's distinction). A virtual
/// file system (no [`Vfs::local_path`]) has no real directories: always "exists" there.
fn parent_exists(fs: &dyn Vfs, path: &str) -> bool {
    match fs.local_path(path) {
        None => true,
        Some(local) => match local.parent() {
            None => true,
            Some(p) if p.as_os_str().is_empty() => true,
            Some(p) => p.is_dir(),
        },
    }
}

/// .NET rejects an empty path before touching the OS.
fn check_path(path: &str, param: &str) -> Result<(), BuiltinError> {
    if path.is_empty() {
        return Err(BuiltinError::Argument(format!(
            "The value cannot be an empty string. (Parameter '{param}')")));
    }
    Ok(())
}

/// A two-path op (copy / move / link) failed: blame the source when it is missing,
/// otherwise the destination (.NET `File.Copy`: missing source → `FileNotFoundException`,
/// missing destination directory → `DirectoryNotFoundException`).
fn two_path_error(fs: &dyn Vfs, e: std::io::Error, src: &str, dst: &str) -> BuiltinError {
    if fs.exists(src) { vfs_error(fs, e, dst, PathRole::Create) } else { vfs_error(fs, e, src, PathRole::File) }
}

/// Run `op` on the VM's file system with the context parked: the `Arc` is taken out
/// before parking, `op` sees only the `Vfs` and plain data.
fn on_vfs<R: Send + 'static>(
    ctx: &VmContext,
    op: impl FnOnce(&dyn Vfs) -> Result<R, BuiltinError> + Send + 'static,
) -> Blocking<R> {
    let fs = Arc::clone(ctx.vfs());
    Blocking::new(move || op(&*fs))
}

/// Depth-first listing relative to `root` on `fs` (`read_dir` + `is_dir`). `rel` = the
/// current directory relative to `root` (`""` = root itself).
fn walk_dir(fs: &dyn Vfs, root: &str, rel: &str, out: &mut Vec<String>) -> Result<(), BuiltinError> {
    let cur = if rel.is_empty() {
        root.to_string()
    } else {
        format!("{}/{}", root.trim_end_matches(std::path::is_separator), rel)
    };
    let names = fs.read_dir(&cur).map_err(|e| vfs_error(fs, e, &cur, PathRole::Dir))?;
    for name in names {
        let child_rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        out.push(child_rel.clone());
        let child_path = format!("{}/{name}", cur.trim_end_matches(std::path::is_separator));
        if fs.is_dir(&child_path) {
            walk_dir(fs, root, &child_rel, out)?;
        }
    }
    Ok(())
}

fn unique_temp_path(prefix: &str, suffix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    // The COUNTER + pid already give uniqueness; nanos is extra entropy (0 without a
    // clock). On wasm32 pid is 0 and the temp dir is the in-memory VFS's "/tmp".
    let nanos = crate::pal::time::wall_unix_ns();
    let pid = crate::pal::system::pid();
    let bump  = COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut p = crate::pal::system::temp_dir();
    p.push(format!("{prefix}.{nanos:x}.{pid}.{bump:x}{suffix}"));
    p.to_string_lossy().into_owned()
}

// fix-wasm-time-builtins: `wasm32-unknown-unknown` has no `std::time`; `pal::time` reports
// epoch 0 there so `Std.Time` doesn't trap in the browser (real wall-clock via JS
// `Date.now` is Deferred — it would need js-sys in this crate).
fn wall_now_ms() -> i64 {
    crate::pal::time::wall_unix_ms()
}

// ── FileStream slot table ─────────────────────────────────────────────────────
//
// add-z42-io-filestream : each opened OS handle lands in
// `VmCore.file_handles` keyed by a monotonic id; z42-side `Std.IO.FileStream` holds the
// id. P1-8 PR 2: the slot holds an `Arc<File>` — operations clone it out under the table
// lock and do the syscall after dropping the lock (`&File` implements Read / Write /
// Seek). `__file_close` takes the `Arc` out and leaves the slot present, so a later call
// on the id reports "closed"; a read still running on another thread keeps its clone, so
// the descriptor is closed only after that read returns (no fd reuse under it).

/// 0 = Read (open existing, read-only)
/// 1 = Write (create-or-truncate, write-only)
/// 2 = Append (create-if-missing / append, write-only; O_APPEND on POSIX
///     so writes always go to EOF and `seek` is a no-op on the write
///     side — z42 facade reports CanSeek() == false in this mode)
pub(crate) struct FileHandleSlot {
    pub(crate) file: Option<Arc<std::fs::File>>,
    #[allow(dead_code)] // reserved for future stricter mode-aware error messages
    pub(crate) mode: i64,
}

/// The open file behind `slot` (a clone of its `Arc`; the table lock is released on return).
/// An unknown or closed slot is .NET's `ObjectDisposedException` ("Cannot access a closed
/// file.", `ObjectName` null).
fn open_file(ctx: &crate::vm::VmContext, slot: i64) -> Result<Arc<std::fs::File>, BuiltinError> {
    state(ctx)?.slots.with_mut(slot as u64, |s| s.file.clone()).flatten()
        .ok_or_else(|| BuiltinError::object_disposed(None, "Cannot access a closed file."))
}

#[z42_rs::builtins]
pub(crate) mod typed {
    use crate::corelib::io::buffer::{byte_array, check_buffer_range, read_byte_range, write_byte_range};
    use super::{check_path, fs_error, on_vfs, open_file, two_path_error, vfs_error, FileHandleSlot, PathRole};
    use crate::exec::builtin_abi::{Blocking, BuiltinError, Then};
    use crate::object::Value;
    use crate::vm::VmContext;
    use std::io::{Read, Seek, SeekFrom, Write};

    // ── File (path-based) ─────────────────────────────────────────────────────
    //
    // Everything below that touches a path goes through the VM's file system (`on_vfs`
    // runs it parked; the stat-only probes run unparked on `ctx.vfs()` directly).

    #[builtin(name = "__file_read_text")]
    pub(crate) fn file_read_text(ctx: &VmContext, path: String) -> Result<Blocking<String>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| fs.read_to_string(&path).map_err(|e| vfs_error(fs, e, &path, PathRole::File))))
    }

    #[builtin(name = "__file_write_text")]
    pub(crate) fn file_write_text(ctx: &VmContext, path: String, contents: String) -> Result<Blocking<()>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| fs.write(&path, contents.as_bytes()).map_err(|e| vfs_error(fs, e, &path, PathRole::Create))))
    }

    #[builtin(name = "__file_append_text")]
    pub(crate) fn file_append_text(ctx: &VmContext, path: String, contents: String) -> Result<Blocking<()>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| fs.append(&path, contents.as_bytes()).map_err(|e| vfs_error(fs, e, &path, PathRole::Create))))
    }

    /// .NET `File.Exists`: false for a null / empty path, never throws.
    #[builtin(name = "__file_exists")]
    pub(crate) fn file_exists(ctx: &VmContext, path: Option<&str>) -> bool {
        path.is_some_and(|p| !p.is_empty() && ctx.vfs().exists(p))
    }

    /// Deleting a missing file throws `FileNotFoundException` (z42 keeps throwing where
    /// .NET's `File.Delete` is silent — a script that deletes the wrong path should hear
    /// about it); a missing directory `DirectoryNotFoundException` as in .NET.
    #[builtin(name = "__file_delete")]
    pub(crate) fn file_delete(ctx: &VmContext, path: String) -> Result<Blocking<()>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| fs.remove_file(&path).map_err(|e| vfs_error(fs, e, &path, PathRole::File))))
    }

    /// Overwrites an existing destination (z42 semantics; .NET's two-argument `Copy` refuses).
    #[builtin(name = "__file_copy")]
    pub(crate) fn file_copy(ctx: &VmContext, src: String, dst: String) -> Result<Blocking<()>, BuiltinError> {
        check_path(&src, "src")?;
        check_path(&dst, "dst")?;
        Ok(on_vfs(ctx, move |fs| fs.copy(&src, &dst).map_err(|e| two_path_error(fs, e, &src, &dst))))
    }

    #[builtin(name = "__file_move")]
    pub(crate) fn file_move(ctx: &VmContext, src: String, dst: String) -> Result<Blocking<()>, BuiltinError> {
        check_path(&src, "src")?;
        check_path(&dst, "dst")?;
        Ok(on_vfs(ctx, move |fs| fs.rename(&src, &dst).map_err(|e| two_path_error(fs, e, &src, &dst))))
    }

    /// add-file-last-write-time : mtime as unix epoch milliseconds (same unit as
    /// `__time_now_ms`; `File.GetLastWriteTime` wraps it into a `DateTime`).
    #[builtin(name = "__file_last_write_time_ms")]
    pub(crate) fn file_last_write_time_ms(ctx: &VmContext, path: &str) -> Result<i64, BuiltinError> {
        check_path(path, "path")?;
        let fs = &**ctx.vfs();
        fs.modified_ms(path).map_err(|e| vfs_error(fs, e, path, PathRole::File))
    }

    /// add-z42-io-ergonomics-bytes-glob : one-shot binary read → packed `byte[]`.
    #[builtin(name = "__file_read_bytes")]
    pub(crate) fn file_read_bytes(ctx: &VmContext, path: String) -> Result<Blocking<Vec<u8>>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| fs.read(&path).map_err(|e| vfs_error(fs, e, &path, PathRole::File))))
    }

    #[builtin(name = "__file_write_bytes")]
    pub(crate) fn file_write_bytes(ctx: &VmContext, path: String, bytes: Vec<u8>) -> Result<Blocking<()>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| fs.write(&path, &bytes).map_err(|e| vfs_error(fs, e, &path, PathRole::Create))))
    }

    /// add-file-atomic-write : on disk, tmp sibling + ordered sync
    /// (`F_BARRIERFSYNC` / `fdatasync`) + rename — the whole sequence runs parked.
    #[builtin(name = "__file_write_text_atomic")]
    pub(crate) fn file_write_text_atomic(ctx: &VmContext, path: String, contents: String) -> Result<Blocking<()>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| fs.write_atomic(&path, contents.as_bytes()).map_err(|e| vfs_error(fs, e, &path, PathRole::Create))))
    }

    #[builtin(name = "__file_write_bytes_atomic")]
    pub(crate) fn file_write_bytes_atomic(ctx: &VmContext, path: String, bytes: Vec<u8>) -> Result<Blocking<()>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| fs.write_atomic(&path, &bytes).map_err(|e| vfs_error(fs, e, &path, PathRole::Create))))
    }

    /// extend-z42-io-glob-temp : a unique directory under the system temp root.
    #[builtin(name = "__file_create_temp_dir")]
    pub(crate) fn file_create_temp_dir(ctx: &VmContext, prefix: String) -> Blocking<String> {
        on_vfs(ctx, move |fs| {
            let path = super::unique_temp_path(&prefix, "");
            fs.create_dir_all(&path).map_err(|e| vfs_error(fs, e, &path, PathRole::Create))?;
            // A mount-only VFS may accept mkdir without retaining an empty directory.
            if fs.local_path(&path).is_none() && !fs.is_dir(&path) {
                let e = std::io::Error::new(std::io::ErrorKind::Unsupported, "VFS cannot retain empty directories");
                return Err(vfs_error(fs, e, &path, PathRole::Create));
            }
            Ok(path)
        })
    }

    /// A unique empty file under the system temp root (`suffix` may be "").
    #[builtin(name = "__file_create_temp_file")]
    pub(crate) fn file_create_temp_file(ctx: &VmContext, prefix: String, suffix: String) -> Blocking<String> {
        on_vfs(ctx, move |fs| {
            let path = super::unique_temp_path(&prefix, &suffix);
            fs.write(&path, &[]).map_err(|e| vfs_error(fs, e, &path, PathRole::Create))?;
            Ok(path)
        })
    }

    /// Unix: `chmod u+x,g+x,o+x`; Windows: no-op (NTFS decides by extension).
    #[builtin(name = "__file_make_executable", blocking)]
    pub(crate) fn file_make_executable(path: String) -> Result<(), BuiltinError> {
        check_path(&path, "path")?;
        crate::pal::fs::make_executable(&path).map_err(|e| fs_error(e, &path, PathRole::File))
    }

    /// Hard link `dst → src`.
    #[builtin(name = "__file_link", blocking)]
    pub(crate) fn file_link(src: String, dst: String) -> Result<(), BuiltinError> {
        check_path(&src, "src")?;
        check_path(&dst, "dst")?;
        std::fs::hard_link(&src, &dst).map_err(|e| two_path_error(&crate::pal::fs::LocalFs, e, &src, &dst))
    }

    /// Symbolic link `dst → src` (the target need not exist).
    #[builtin(name = "__file_symlink", blocking)]
    pub(crate) fn file_symlink(src: String, dst: String) -> Result<(), BuiltinError> {
        check_path(&src, "src")?;
        check_path(&dst, "dst")?;
        crate::pal::fs::symlink(&src, &dst).map_err(|e| fs_error(e, &dst, PathRole::Create))
    }

    /// File size in bytes; a directory is `FileNotFoundException` (.NET `FileInfo.Length`).
    #[builtin(name = "__file_get_size")]
    pub(crate) fn file_get_size(ctx: &VmContext, path: &str) -> Result<i64, BuiltinError> {
        check_path(path, "path")?;
        let fs = &**ctx.vfs();
        fs.file_len(path).map(|n| n as i64).map_err(|e| vfs_error(fs, e, path, PathRole::File))
    }

    /// Glob `dir/pattern` direct children (`*` / `?`; no `/` in the pattern) — sorted full paths.
    #[builtin(name = "__path_glob")]
    pub(crate) fn path_glob(ctx: &VmContext, dir: String, pattern: String) -> Blocking<Vec<String>> {
        on_vfs(ctx, move |fs| fs.glob(&dir, &pattern).map_err(|e| vfs_error(fs, e, &dir, PathRole::Dir)))
    }

    // ── Directory ─────────────────────────────────────────────────────────────

    /// .NET `Directory.Exists`: false for a null / empty path, never throws.
    #[builtin(name = "__dir_exists")]
    pub(crate) fn dir_exists(ctx: &VmContext, path: Option<&str>) -> bool {
        path.is_some_and(|p| !p.is_empty() && ctx.vfs().is_dir(p))
    }

    /// `mkdir -p`; an existing file at `path` is `IOException` (.NET `CreateDirectory`).
    #[builtin(name = "__dir_create")]
    pub(crate) fn dir_create(ctx: &VmContext, path: String) -> Result<Blocking<()>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| fs.create_dir_all(&path).map_err(|e| vfs_error(fs, e, &path, PathRole::Create))))
    }

    /// Missing → `DirectoryNotFoundException`; not empty (non-recursive) → `IOException`.
    #[builtin(name = "__dir_delete")]
    pub(crate) fn dir_delete(ctx: &VmContext, path: String, recursive: bool) -> Result<Blocking<()>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| fs.remove_dir(&path, recursive).map_err(|e| vfs_error(fs, e, &path, PathRole::Dir))))
    }

    /// Direct children (basenames), sorted.
    #[builtin(name = "__dir_enumerate")]
    pub(crate) fn dir_enumerate(ctx: &VmContext, path: String) -> Result<Blocking<Vec<String>>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| {
            let mut names = fs.read_dir(&path).map_err(|e| vfs_error(fs, e, &path, PathRole::Dir))?;
            names.sort();
            Ok(names)
        }))
    }

    /// Every descendant, as paths relative to `path`, sorted.
    #[builtin(name = "__dir_enumerate_recursive")]
    pub(crate) fn dir_enumerate_recursive(ctx: &VmContext, path: String) -> Result<Blocking<Vec<String>>, BuiltinError> {
        check_path(&path, "path")?;
        Ok(on_vfs(ctx, move |fs| {
            let mut out = Vec::new();
            super::walk_dir(fs, &path, "", &mut out)?;
            out.sort();
            Ok(out)
        }))
    }

    // ── FileStream handles ────────────────────────────────────────────────────

    /// `__file_open(path, mode) -> long`. The open runs parked; the handle is registered
    /// after unparking. Reading a directory is `UnauthorizedAccessException` (.NET).
    #[builtin(name = "__file_open")]
    pub(crate) fn file_open(path: String, mode: i64) -> Result<Then<i64>, BuiltinError> {
        check_path(&path, "path")?;
        if !(0..=3).contains(&mode) {
            return Err(BuiltinError::ArgumentOutOfRange(format!(
                "Enum value {mode} was out of legal range (0 = Read, 1 = Write, 2 = Append, 3 = ReadWrite). (Parameter 'mode')")));
        }
        Ok(Blocking::new(move || {
            let mut o = std::fs::OpenOptions::new();
            match mode {
                0 => o.read(true),
                1 => o.write(true).create(true).truncate(true),
                2 => o.append(true).create(true),
                _ => o.read(true).write(true).create(true),
            };
            let role = if mode == 0 { PathRole::File } else { PathRole::Create };
            let file = o.open(&path).map_err(|e| fs_error(e, &path, role))?;
            // Opening a directory for writing fails in the OS already; for reading it succeeds.
            if mode == 0 && file.metadata().is_ok_and(|m| m.is_dir()) {
                return Err(super::denied(&path));
            }
            Ok(file)
        }).then(move |ctx: &VmContext, file| {
            let id = super::state(ctx)?.slots.insert_new(FileHandleSlot { file: Some(std::sync::Arc::new(file)), mode });
            Ok(id as i64)
        }))
    }

    /// `__file_read(slot, buf, offset, count) -> int` — up to `count` bytes into
    /// `buf[offset..]`; 0 = EOF. Reads parked into a scratch buffer, copies into the
    /// `byte[]` after unparking.
    #[builtin(name = "__file_read")]
    pub(crate) fn file_read(ctx: &VmContext, slot: i64, buffer: Value, offset: i64, count: i64) -> Result<Then<i64>, BuiltinError> {
        let arr = byte_array(&buffer, "buffer")?;
        let (off, n) = check_buffer_range(offset, count, arr.borrow().len())?;
        let file = open_file(ctx, slot)?;
        let read = if n == 0 {
            Blocking::ready(Vec::new())
        } else {
            Blocking::new(move || {
                let mut tmp = vec![0u8; n];
                let got = (&*file).read(&mut tmp).map_err(BuiltinError::from)?;
                tmp.truncate(got);
                Ok(tmp)
            })
        };
        Ok(read.then(move |_ctx: &VmContext, bytes: Vec<u8>| {
            write_byte_range(&arr.borrow(), off, &bytes);
            Ok(bytes.len() as i64)
        }))
    }

    /// `__file_write(slot, buf, offset, count)` — the range is copied out, written parked.
    #[builtin(name = "__file_write")]
    pub(crate) fn file_write(ctx: &VmContext, slot: i64, buffer: &Value, offset: i64, count: i64) -> Result<Blocking<()>, BuiltinError> {
        let arr = byte_array(buffer, "buffer")?;
        let bytes = {
            let a = arr.borrow();
            let (off, n) = check_buffer_range(offset, count, a.len())?;
            read_byte_range(&a, off, n)?
        };
        let file = open_file(ctx, slot)?;
        if bytes.is_empty() {
            return Ok(Blocking::ready(()));
        }
        Ok(Blocking::new(move || (&*file).write_all(&bytes).map_err(BuiltinError::from)))
    }

    /// `__file_seek(slot, offset, origin) -> long` (new absolute position). `lseek` does not
    /// block: runs unparked, outside the table lock.
    #[builtin(name = "__file_seek")]
    pub(crate) fn file_seek(ctx: &VmContext, slot: i64, offset: i64, origin: i64) -> Result<i64, BuiltinError> {
        let from = match origin {
            0 => SeekFrom::Start(offset.max(0) as u64),
            1 => SeekFrom::Current(offset),
            2 => SeekFrom::End(offset),
            n => return Err(BuiltinError::ArgumentOutOfRange(format!(
                "Enum value {n} was out of legal range (0 = Begin, 1 = Current, 2 = End). (Parameter 'origin')"))),
        };
        let file = open_file(ctx, slot)?;
        (&*file).seek(from).map(|p| p as i64).map_err(BuiltinError::from)
    }

    #[builtin(name = "__file_length")]
    pub(crate) fn file_length(ctx: &VmContext, slot: i64) -> Result<i64, BuiltinError> {
        let file = open_file(ctx, slot)?;
        file.metadata().map(|m| m.len() as i64).map_err(BuiltinError::from)
    }

    #[builtin(name = "__file_position")]
    pub(crate) fn file_position(ctx: &VmContext, slot: i64) -> Result<i64, BuiltinError> {
        let file = open_file(ctx, slot)?;
        (&*file).stream_position().map(|p| p as i64).map_err(BuiltinError::from)
    }

    /// `std::fs::File` has no user-space buffer (`flush` is a no-op today); parked anyway,
    /// so a buffered backend later cannot block a collection.
    #[builtin(name = "__file_flush")]
    pub(crate) fn file_flush(ctx: &VmContext, slot: i64) -> Result<Blocking<()>, BuiltinError> {
        let file = open_file(ctx, slot)?;
        Ok(Blocking::new(move || (&*file).flush().map_err(BuiltinError::from)))
    }

    /// `__file_close(slot)` — idempotent; an unknown id is a no-op. The `Arc` is taken out
    /// under the lock and dropped after it (closing the descriptor never runs under it).
    #[builtin(name = "__file_close")]
    pub(crate) fn file_close(ctx: &VmContext, slot: i64) -> Result<(), BuiltinError> {
        let entry = super::state(ctx)?.slots.take(slot as u64);
        drop(entry);
        Ok(())
    }

    // ── Console ───────────────────────────────────────────────────────────────

    /// Whether stdout is a terminal (colour / progress decisions).
    #[builtin(name = "__console_is_terminal")]
    pub(crate) fn console_is_terminal() -> bool {
        use std::io::IsTerminal;
        std::io::stdout().is_terminal()
    }

    #[builtin(name = "__console_error_is_terminal")]
    pub(crate) fn console_error_is_terminal() -> bool {
        use std::io::IsTerminal;
        std::io::stderr().is_terminal()
    }

    // ── Environment / process / clock ─────────────────────────────────────────

    /// `pwd`. A browser (wasm32) has no working directory: the VFS root.
    #[builtin(name = "__env_get_cwd")]
    pub(crate) fn env_get_cwd() -> Result<String, BuiltinError> {
        crate::pal::system::current_dir().map(|p| p.to_string_lossy().into_owned()).map_err(BuiltinError::from)
    }

    /// `cd path` — missing → `DirectoryNotFoundException` (.NET `SetCurrentDirectory`).
    #[builtin(name = "__env_set_cwd")]
    pub(crate) fn env_set_cwd(path: &str) -> Result<(), BuiltinError> {
        check_path(path, "path")?;
        // wasm has no working directory — `cd` is a no-op there (see env_get_cwd).
        crate::pal::system::set_current_dir(path).map_err(|e| fs_error(e, path, PathRole::Dir))
    }

    #[builtin(name = "__env_get")]
    pub(crate) fn env_get(name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    /// A null value removes the variable (.NET `SetEnvironmentVariable(name, null)`).
    /// A browser (wasm32) has no OS environment — no-op there.
    #[builtin(name = "__env_set")]
    pub(crate) fn env_set(name: &str, value: Option<&str>) {
        crate::pal::system::set_env(name, value);
    }

    #[builtin(name = "__env_unset")]
    pub(crate) fn env_unset(name: &str) {
        crate::pal::system::set_env(name, None);
    }

    /// `KEY=VALUE` entries.
    #[builtin(name = "__env_vars")]
    pub(crate) fn env_vars() -> Vec<String> {
        std::env::vars().map(|(k, v)| format!("{k}={v}")).collect()
    }

    /// add-z42-launcher : the program arguments forwarded after `--` on the
    /// z42vm command line, read from the facade-supplied application service.
    #[builtin(name = "__env_args")]
    pub(crate) fn env_args(ctx: &VmContext) -> Result<Vec<String>, BuiltinError> {
        Ok(super::state(ctx)?.args.program_args())
    }

    /// `process::exit` runs no destructors: report through the installed application service first.
    #[builtin(name = "__process_exit")]
    pub(crate) fn process_exit(ctx: &VmContext, code: i64) -> Result<(), BuiltinError> {
        crate::corelib::application::state(ctx)?.exit(ctx, code as i32)
    }

    #[builtin(name = "__time_now_ms")]
    pub(crate) fn time_now_ms() -> i64 {
        super::wall_now_ms()
    }
}

#[cfg(test)]
#[path = "fs_tests.rs"]
mod fs_tests;
