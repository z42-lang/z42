use std::{ffi::{CStr, c_void}, io, path::{Path, PathBuf}};
use z42::host::{FileKind, Z42FileRequest, Z42FileWriter, error::Z42HostStatus};

pub struct TestFileResolver {
    pub directory: PathBuf,
    pub write: unsafe extern "C" fn(*mut Z42FileWriter, *const u8, usize) -> Z42HostStatus,
}

pub fn read_file(directory: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(directory.join(name)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub unsafe extern "C" fn resolve(
    request: *const Z42FileRequest, writer: *mut Z42FileWriter, user_data: *mut c_void,
) -> i32 {
    let request = unsafe { &*request };
    if request.kind != FileKind::Zpkg as u32 && request.kind != FileKind::Zbc as u32 {
        return 0;
    }
    let resolver = unsafe { &*user_data.cast::<TestFileResolver>() };
    let Ok(name) = unsafe { CStr::from_ptr(request.file_name) }.to_str() else { return -1; };
    match read_file(&resolver.directory, name) {
        Ok(Some(bytes)) => {
            let status = unsafe { (resolver.write)(writer, bytes.as_ptr(), bytes.len()) };
            if status == Z42HostStatus::Ok { 1 } else { -1 }
        }
        Ok(None) => 0,
        Err(_) => -1,
    }
}
