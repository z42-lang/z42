//! Host ABI status codes returned to C callers.

/// Status code returned from every `z42_host_*` entry point.
///
/// Layout: `i32` to match a plain C enum.
#[repr(i32)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Z42HostStatus {
    Ok = 0,

    AlreadyInit = 1,
    NotInit = 2,
    BadConfig = 3,
    FeatureOff = 4,

    BadZbc = 10,

    EntryNotFound = 20,
    ArgMismatch = 21,

    VmException = 30,
    /// Fatal VM error (stack overflow): not catchable by z42 code; the VM must
    /// be shut down. Message = the fatal report with the z42 call stack.
    Fatal = 31,

    Internal = 99,
}

impl Z42HostStatus {
    /// Numeric code surfaced through `Z42Error.code`.
    pub fn as_code(self) -> u32 {
        self as i32 as u32
    }
}
