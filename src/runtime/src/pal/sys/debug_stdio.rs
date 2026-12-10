use std::fs::File;
use std::io::{self, Write};

#[cfg(unix)]
pub(crate) fn reserve_debug_stdio() -> io::Result<(File, File)> {
    use std::os::fd::{AsFd, AsRawFd};

    io::stdout().flush()?;
    let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let output = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let null = File::open("/dev/null")?;
    // Duplicating leaves the original pipes owned by the adapter. The process
    // descriptors remain valid for native libraries and the managed console.
    for (source, target) in [
        (null.as_raw_fd(), libc::STDIN_FILENO),
        (libc::STDERR_FILENO, libc::STDOUT_FILENO),
    ] {
        if unsafe { libc::dup2(source, target) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((input, output))
}

#[cfg(windows)]
pub(crate) fn reserve_debug_stdio() -> io::Result<(File, File)> {
    use std::ffi::{c_char, c_void};
    use std::os::windows::io::{AsHandle, AsRawHandle, IntoRawHandle};

    #[link(name = "kernel32")]
    extern "system" {
        fn SetStdHandle(which: u32, handle: *mut c_void) -> i32;
    }
    extern "C" {
        fn _open(path: *const c_char, flags: i32, ...) -> i32;
        fn _dup2(source: i32, target: i32) -> i32;
        fn _close(fd: i32) -> i32;
    }

    io::stdout().flush()?;
    let input = File::from(io::stdin().as_handle().try_clone_to_owned()?);
    let output = File::from(io::stdout().as_handle().try_clone_to_owned()?);
    let null = File::open("NUL")?;
    let error = io::stderr().as_handle().try_clone_to_owned()?;
    // C stdio may have cached descriptors before SetStdHandle. Redirect those
    // as well so native libraries cannot write into the protocol pipe.
    let null_fd = unsafe { _open(c"NUL".as_ptr(), 0) };
    if null_fd < 0 {
        return Err(io::Error::other("cannot open NUL for native stdin"));
    }
    let input_redirected = unsafe { _dup2(null_fd, 0) } == 0;
    if null_fd != 0 {
        unsafe { _close(null_fd) };
    }
    if !input_redirected || unsafe { _dup2(2, 1) } != 0 {
        return Err(io::Error::other("cannot redirect native debuggee I/O"));
    }
    for (which, handle) in [
        (-10i32 as u32, null.as_raw_handle()),
        (-11i32 as u32, error.as_raw_handle()),
    ] {
        if unsafe { SetStdHandle(which, handle) } == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // The process standard handle table borrows these handles through exit.
    let _ = null.into_raw_handle();
    let _ = error.into_raw_handle();
    Ok((input, output))
}
