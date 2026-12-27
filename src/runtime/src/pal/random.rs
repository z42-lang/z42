//! Entropy from the OS or the Web host.

/// The Web adapter probes its provider before registration. Raw modules have no JS imports.
pub(crate) type HostRandom = unsafe extern "C" fn(*mut u8, usize) -> i32;
pub(crate) static HOST_RANDOM: std::sync::OnceLock<HostRandom> = std::sync::OnceLock::new();

/// Fill `buf` from the OS CSPRNG. `Unsupported` where the target has no entropy source
/// wired up.
pub(crate) fn fill(buf: &mut [u8]) -> std::io::Result<()> {
    super::sys::random::fill(buf)
}

#[cfg(test)]
#[path = "random_tests.rs"]
mod tests;
