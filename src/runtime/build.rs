use std::{
    env,
    error::Error,
    path::PathBuf,
};

fn main() -> Result<(), Box<dyn Error>> { host_build() }

fn host_build() -> Result<(), Box<dyn Error>> {
    // Cargo supplies an absolute manifest directory. Taking its parents avoids
    // Windows verbatim paths, which the C fixture compiler cannot consume.
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let runtime = manifest;
    println!("cargo:rustc-env=Z42_RUNTIME_DIR={}", runtime.display());
    println!("cargo:rustc-env=Z42_COMPONENT_TARGET={}", env::var("TARGET")?);
    println!("cargo:rustc-check-cfg=cfg(z42_jit_supported)");
    println!("cargo:rustc-check-cfg=cfg(z42_aot_supported)");
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let abi = env::var("CARGO_CFG_TARGET_ABI").unwrap_or_default();
    if matches!(arch.as_str(), "x86_64" | "aarch64")
        && (matches!(os.as_str(), "linux" | "macos" | "windows" | "android") || (os == "ios" && abi == "sim")) {
        println!("cargo:rustc-cfg=z42_jit_supported");
    }
    if matches!(arch.as_str(), "x86_64" | "aarch64")
        && matches!(os.as_str(), "linux" | "macos" | "windows" | "android" | "ios") {
        println!("cargo:rustc-cfg=z42_aot_supported");
    }
    if os == "linux" {
        // Shared-std TLS can retain host error destructors after dlclose.
        println!("cargo:rustc-link-arg=-Wl,-z,nodelete");
    }
    if matches!(os.as_str(), "linux" | "android") {
        // Pure cdylib does not emit DT_SONAME automatically; ELF consumers
        // (Android JNI CMake and Linux C embedders) link against libz42.so by SONAME.
        println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libz42.so");
    }
    if os == "windows" {
        // Windows PE executables default to a 1 MiB main-thread stack (vs 8 MiB on
        // Linux/macOS); give z42vm the same 8 MiB main-thread stack budget as Unix.
        let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
        if target_env == "msvc" || abi == "msvc" {
            println!("cargo:rustc-link-arg-bin=z42vm=/STACK:8388608");
        } else {
            println!("cargo:rustc-link-arg-bin=z42vm=-Wl,--stack,8388608");
        }
    }
    // Allow rustc to recognise our custom cfg without warning.
    println!("cargo:rustc-check-cfg=cfg(z42_skip_native_poc)");
    println!("cargo:rerun-if-env-changed=Z42_SKIP_NATIVE_POC");
    // Auto-skip the C PoC when the build environment can't compile it:
    //   - explicit opt-out (Z42_SKIP_NATIVE_POC=1)
    //   - native-interop feature disabled (numz42-c is only ever consumed
    //     by tests/native_interop_e2e.rs, which is itself gated)
    //   - wasm32 target (no libc / stdlib.h in the wasm sandbox)
    //
    // add-platform-wasm Stage 0: the last two are auto-detection
    // so contributors building for wasm don't have to remember the env var.
    let native_interop_off = env::var("CARGO_FEATURE_NATIVE_INTEROP").is_err();
    let static_embedding = env::var("CARGO_FEATURE_STATIC_EMBEDDING").is_ok();
    let wasm_target = env::var("CARGO_CFG_TARGET_ARCH")
        .map(|a| a == "wasm32")
        .unwrap_or(false);
    if env::var_os("Z42_SKIP_NATIVE_POC").is_some()
        || native_interop_off
        || static_embedding
        || wasm_target
    {
        let reason = if env::var_os("Z42_SKIP_NATIVE_POC").is_some() {
            "Z42_SKIP_NATIVE_POC set"
        } else if static_embedding {
            "static-embedding library build"
        } else if wasm_target {
            "target is wasm32"
        } else {
            "native-interop feature is disabled"
        };
        println!("cargo:warning=skipping numz42-c build ({reason})");
        println!("cargo:rustc-cfg=z42_skip_native_poc");
        return Ok(());
    }

    let manifest_dir = runtime;
    let src   = manifest_dir.join("tests/data/numz42-c/numz42.c");
    let inc   = manifest_dir.join("include");

    println!("cargo:rerun-if-changed={}", src.display());
    println!("cargo:rerun-if-changed={}/z42_abi.h", inc.display());
    println!("cargo:rerun-if-changed={}/z42_native.h", inc.display());
    println!("cargo:rerun-if-changed={}/z42_host.h", inc.display());

    // `cargo_metadata(false)`: by default cc prints `cargo:rustc-link-lib=static=numz42_c`,
    // which makes the archive a native dependency of the `z42` library itself —
    // rustc then bundled numz42.o into every staticlib built from it, i.e. the
    // released libz42.a. The test that needs it links it with `#[link]` instead.
    cc::Build::new()
        .file(&src)
        .include(&inc)
        .flag_if_supported("-Wall")
        .flag_if_supported("-Wextra")
        .flag_if_supported("-Wno-unused-function")
        .cargo_metadata(false)
        .compile("numz42_c"); // emits libnumz42_c.a in OUT_DIR

    // Tests that link against this archive opt in via #[link] in source —
    // we only set the static-lib search path here.
    let out_dir = env::var("OUT_DIR")?;
    println!("cargo:rustc-link-search=native={out_dir}");

    Ok(())
}
