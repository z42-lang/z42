//! FileStream handles live independently of both the path and the VM's slot lock.
use parking_lot::{Mutex, RwLock};
use std::io::{Cursor, Error, ErrorKind, Read, Result, Seek, SeekFrom, Write};
use std::sync::Arc;

/// How a FileStream opens its backing file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenMode {
    Read,
    Write,
    Append,
    ReadWrite,
}

/// Each open has an independent position. Multiple operations on one open share it.
pub trait VfsFile: Send + Sync {
    fn read(&self, dst: &mut [u8]) -> Result<usize>;
    fn write_all(&self, src: &[u8]) -> Result<()>;
    fn seek(&self, from: SeekFrom) -> Result<u64>;
    fn length(&self) -> Result<u64>;
    fn flush(&self) -> Result<()>;
}

impl VfsFile for std::fs::File {
    fn read(&self, dst: &mut [u8]) -> Result<usize> { Read::read(&mut &*self, dst) }
    fn write_all(&self, src: &[u8]) -> Result<()> { Write::write_all(&mut &*self, src) }
    fn seek(&self, from: SeekFrom) -> Result<u64> { Seek::seek(&mut &*self, from) }
    fn length(&self) -> Result<u64> { Ok(self.metadata()?.len()) }
    fn flush(&self) -> Result<()> { Write::flush(&mut &*self) }
}

pub(super) type Contents = Arc<RwLock<Vec<u8>>>;

pub(super) struct MemoryFile {
    pub(super) bytes: Contents,
    pub(super) mode: OpenMode,
    pub(super) position: Mutex<u64>,
}

// Always lock the position before the shared bytes. No operation needs the directory lock.
impl VfsFile for MemoryFile {
    fn read(&self, dst: &mut [u8]) -> Result<usize> {
        if !matches!(self.mode, OpenMode::Read | OpenMode::ReadWrite) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let mut pos = self.position.lock();
        let bytes = self.bytes.read();
        let mut cursor = Cursor::new(bytes.as_slice());
        cursor.set_position(*pos);
        let n = cursor.read(dst)?;
        *pos = cursor.position();
        Ok(n)
    }

    fn write_all(&self, src: &[u8]) -> Result<()> {
        if self.mode == OpenMode::Read { return Err(ErrorKind::PermissionDenied.into()); }
        if src.is_empty() { return Ok(()); }
        let mut pos = self.position.lock();
        let mut bytes = self.bytes.write();
        let start = if self.mode == OpenMode::Append {
            bytes.len()
        } else {
            usize::try_from(*pos).map_err(|_| ErrorKind::InvalidInput)?
        };
        let end = start.checked_add(src.len()).ok_or(ErrorKind::InvalidInput)?;
        if end > bytes.len() {
            let extra = end - bytes.len();
            bytes.try_reserve(extra).map_err(|_| Error::from(ErrorKind::OutOfMemory))?;
            bytes.resize(end, 0);
        }
        bytes[start..end].copy_from_slice(src);
        *pos = end as u64;
        Ok(())
    }

    fn seek(&self, from: SeekFrom) -> Result<u64> {
        let mut pos = self.position.lock();
        let bytes = self.bytes.read();
        let mut cursor = Cursor::new(bytes.as_slice());
        cursor.set_position(*pos);
        let next = cursor.seek(from)?;
        if next > i64::MAX as u64 { return Err(ErrorKind::InvalidInput.into()); }
        *pos = next;
        Ok(next)
    }

    fn length(&self) -> Result<u64> { Ok(self.bytes.read().len() as u64) }
    fn flush(&self) -> Result<()> { Ok(()) }
}
