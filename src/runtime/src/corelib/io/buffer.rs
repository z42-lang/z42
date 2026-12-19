//! Shared managed byte buffer access for native I/O builtins.

use std::cell::RefCell;

use crate::exec::builtin_abi::BuiltinError;

pub(crate) const IO_SCRATCH_BYTES: usize = 16_384;

thread_local! {
    static IO_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// .NET `Stream.Read` / `Write` argument checks against a buffer of `len` bytes.
pub(crate) fn check_buffer_range(offset: i64, count: i64, len: usize) -> Result<(usize, usize), BuiltinError> {
    if offset < 0 {
        return Err(BuiltinError::ArgumentOutOfRange("Non-negative number required. (Parameter 'offset')".into()));
    }
    if count < 0 {
        return Err(BuiltinError::ArgumentOutOfRange("Non-negative number required. (Parameter 'count')".into()));
    }
    let (off, n) = (offset as usize, count as usize);
    if off.checked_add(n).is_none_or(|end| end > len) {
        return Err(BuiltinError::Argument(
            "Offset and length were out of bounds for the array or count is greater than the number of \
             elements from index to the end of the source collection.".into()));
    }
    Ok((off, n))
}

pub(crate) fn byte_array(v: &crate::object::Value, param: &str) -> Result<crate::object::ArrRef, BuiltinError> {
    match v {
        crate::object::Value::Array(rc) => Ok(*rc),
        crate::object::Value::Null => Err(BuiltinError::ArgumentNull(format!("Value cannot be null. (Parameter '{param}')"))),
        other => Err(BuiltinError::InvalidCast(format!(
            "argument `{param}` expects a byte[], got {}", crate::object::value_kind_name(other)))),
    }
}

/// `buf[off..off + n]` copied out (packed `byte[]`: one atomic chunked copy).
pub(crate) fn read_byte_range(arr: &crate::object::ArrayObject, off: usize, n: usize) -> Result<Vec<u8>, BuiltinError> {
    if let Some(b) = arr.byte_range(off, n) { return Ok(b); }
    (off..off + n).map(|i| match arr.get_boxed(i) {
        crate::object::Value::I64(b) if (0..=255).contains(&b) => Ok(b as u8),
        other => Err(BuiltinError::InvalidCast(format!(
            "buffer element {i} is not a byte: {}", crate::object::value_kind_name(&other)))),
    }).collect()
}

/// Borrow a thread-safe snapshot of `arr[off..off + n]` in a lazily-initialized per-thread
/// 16 KiB scratch buffer when `n <= 16_384` (touching only `n` bytes, with zero steady-state
/// heap allocation and zero per-call zeroing), falling back to `Vec<u8>` otherwise.
#[cfg_attr(not(feature = "net"), allow(dead_code))]
pub(crate) fn with_byte_range<R>(
    arr: &crate::object::ArrayObject,
    off: usize,
    n: usize,
    f: impl FnOnce(&[u8]) -> Result<R, BuiltinError>,
) -> Result<R, BuiltinError> {
    if n == 0 {
        return f(&[]);
    }
    if n <= IO_SCRATCH_BYTES {
        return IO_SCRATCH.with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                if scratch.len() < n {
                    scratch.resize(IO_SCRATCH_BYTES, 0);
                }
                if arr.copy_byte_range(off, &mut scratch[..n]) {
                    return f(&scratch[..n]);
                }
            }
            let heap_vec = read_byte_range(arr, off, n)?;
            f(&heap_vec)
        });
    }
    let heap_vec = read_byte_range(arr, off, n)?;
    f(&heap_vec)
}

/// Execute a non-blocking read of up to `n` bytes using the warm per-thread 16 KiB scratch
/// buffer when `n <= 16_384`, then store the received slice into `arr[off..off + got]`.
#[cfg_attr(not(feature = "net"), allow(dead_code))]
pub(crate) fn read_into_byte_range(
    arr: &crate::object::ArrayObject,
    off: usize,
    n: usize,
    read_fn: impl FnOnce(&mut [u8]) -> std::io::Result<usize>,
) -> std::io::Result<usize> {
    if n <= IO_SCRATCH_BYTES {
        return IO_SCRATCH.with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                if scratch.len() < n {
                    scratch.resize(IO_SCRATCH_BYTES, 0);
                }
                let got = read_fn(&mut scratch[..n])?;
                write_byte_range(arr, off, &scratch[..got]);
                return Ok(got);
            }
            let mut tmp = vec![0u8; n];
            let got = read_fn(&mut tmp)?;
            write_byte_range(arr, off, &tmp[..got]);
            Ok(got)
        });
    }
    let mut tmp = vec![0u8; n];
    let got = read_fn(&mut tmp)?;
    write_byte_range(arr, off, &tmp[..got]);
    Ok(got)
}

/// Store `bytes` into `buf` from `off` on.
pub(crate) fn write_byte_range(arr: &crate::object::ArrayObject, off: usize, bytes: &[u8]) {
    if !arr.write_byte_range(off, bytes) {
        for (i, b) in bytes.iter().enumerate() {
            arr.set_boxed(off + i, crate::object::Value::I64(*b as i64));
        }
    }
}
