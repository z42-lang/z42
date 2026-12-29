//! Bench clock — the native primitive behind `Std.Runtime.Clock.MonoNanos` (`Bencher.iter`).
//!
//! `__time_now_mono_ns` returns nanoseconds since the first call (an internal
//! EPOCH); used as a monotonic clock by `Bencher.iter` to time samples.
//!
//! `BenchHelpers.blackBox` needs no native: it is a plain z42 identity marked
//! `[MethodImpl(NoInlining | NoOptimization)]`, which the compiler's optimizer honours.

pub(crate) fn time_now_mono_ns() -> i64 {
    mono_ns()
}

/// Nanoseconds since an internal epoch (monotonic). fix-wasm-time-builtins: without a
/// clock (wasm32) `pal::time` counts ticks, so the test runner's timing doesn't trap.
fn mono_ns() -> i64 {
    crate::pal::time::monotonic_ns() as i64
}

#[cfg(test)]
#[path = "bench_tests.rs"]
mod bench_tests;

#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;
    use crate::exec::builtin_abi::BuiltinError;

    #[builtin(name = "__time_now_mono_ns", pure)]
    pub(crate) fn now_mono_ns() -> i64 { time_now_mono_ns() }

    #[builtin(name = "__time_process_cpu_ns")]
    pub(crate) fn process_cpu_ns() -> Result<i64, BuiltinError> {
        crate::pal::time::process_cpu_ns().map_err(|e| match e.kind() {
            std::io::ErrorKind::Unsupported => BuiltinError::NotSupported("process CPU clock unavailable".into()),
            _ => BuiltinError::Io(format!("cannot read process CPU clock: {e}")),
        })
    }
}
