//! Pure C ABI Cranelift JIT optimizing engine and SDK-host offline AOT compiler component (`z42-jit`).
//!
//! Owns the Cranelift IR translation pipeline (`translate/`), IC descriptors (`ic`),
//! helper import/trampoline builders (`imports`), `.rodata` pool (`rodata`), online
//! `JITModule` compiler (`compiler`), W^X code slabs (`code_slab`), tier/OSR runtime
//! (`runtime`), and — when built with `feature = "aot-compiler"` on SDK hosts — the
//! stateless cross-target offline AOT object compiler (`aot_compiler`, exposed via
//! `AotCompilerApi`). Does not link Core or `z42-zpkg`.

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
pub(crate) use z42_rs::engine::native::ic;
#[cfg(test)]
pub(crate) use z42_rs::engine::native::{engine, helpers, services};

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
pub(crate) mod imports;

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
pub(crate) mod rodata;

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
pub(crate) mod translate;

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
    feature = "aot-compiler",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        target_os = "android",
        all(target_os = "ios", target_abi = "sim")
    )
))]
pub mod aot_compiler;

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
