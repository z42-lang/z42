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
    use std::ffi::c_void;
    use std::os::windows::io::{AsHandle, AsRawHandle, IntoRawHandle};

    #[link(name = "kernel32")]
    extern "system" {
        fn SetStdHandle(which: u32, handle: *mut c_void) -> i32;
    }

    io::stdout().flush()?;
    let input = File::from(io::stdin().as_handle().try_clone_to_owned()?);
    let output = File::from(io::stdout().as_handle().try_clone_to_owned()?);
    let null = File::open("NUL")?;
    let error = io::stderr().as_handle().try_clone_to_owned()?;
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
