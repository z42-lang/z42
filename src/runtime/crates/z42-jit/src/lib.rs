//! Pure C ABI Cranelift JIT optimizing engine component (`z42-jit`).
//!
//! Owns the full JIT runtime (`JitRuntime`, tier/OSR slot tables, `JitFrame`,
//! direct-bind `jit_*` runtime helpers) plus Cranelift code generation.
//! Implements `OptimizingEngineApi` from `z42-abi`. Service tables, layout and
//! flat IR come from `z42_rs::engine`. The component does not link Core or `z42-zpkg`.

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "windows"
    )
))]
mod code_slab;

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        all(target_os = "ios", target_abi = "sim")
    )
))]
mod baseline;

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "windows"
    )
))]
mod x86_align;

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        all(target_os = "ios", target_abi = "sim")
    )
))]
mod compiler;

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        all(target_os = "ios", target_abi = "sim")
    )
))]
mod helpers;

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        all(target_os = "ios", target_abi = "sim")
    )
))]
mod imports;

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        all(target_os = "ios", target_abi = "sim")
    )
))]
mod runtime;

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        all(target_os = "ios", target_abi = "sim")
    )
))]
mod translate;

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        all(target_os = "ios", target_abi = "sim")
    )
))]
pub mod component;

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        all(target_os = "ios", target_abi = "sim")
    )
))]
pub use component::z42_jit_init;

#[cfg(all(
    feature = "jit",
    feature = "test-hooks",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        all(target_os = "ios", target_abi = "sim")
    )
))]
pub mod test_hooks;
