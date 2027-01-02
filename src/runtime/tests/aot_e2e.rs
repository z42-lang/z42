//! End-to-end tests for offline AOT compilation (`--compile-aot` / `compile_aot_package`)
//! and runtime AOT execution across `full-aot`, `aot-jit`, and `aot-interp`,
//! covering dynamic `.aot.{so,dylib,dll}` sidecars, static `Z42AotImageDescriptor`
//! registration, strict BLAKE3 package hash verification, strict `full-aot` enforcement,
//! and the hybrid fallback matrix.

#![cfg(all(feature = "aot-compiler", z42_aot_supported))]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

use z42::components::abi::{
    clear_static_aot_images, register_static_aot_image, register_static_component, ComponentStatus,
    Z42AotImageDescriptor, Z42_AOT_IMAGE_ABI_VERSION, Z42_AOT_IMAGE_MAGIC, Z42_COMPONENT_ID_AOT,
    Z42_COMPONENT_ID_INTERP,
};
#[cfg(any(feature = "shared-core", feature = "jit-test-support"))]
use z42::components::bridge::verification_context;
use z42::components::{z42_aot_clear_static, z42_aot_register_static};
use z42::host::{
    compile_aot_package, AotCompileOptions, AotEmitKind, ExecMode, LoadOptions, LoadedProgram,
    Value,
};

static STATIC_LOCK: Mutex<()> = Mutex::new(());

fn static_guard() -> std::sync::MutexGuard<'static, ()> {
    STATIC_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("z42_aot_e2e_{tag}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Relocate a compiled AOT sidecar to a non-sidecar path, map it for the process
/// lifetime, and return the exported descriptor pointer. Renaming before
/// `Library::open` avoids unlinking an open DLL (which fails with `EACCES` on Windows).
fn detach_and_map_static_image(sidecar: &Path, sym: &str) -> *const Z42AotImageDescriptor {
    let ext = sidecar.extension().and_then(|e| e.to_str()).unwrap_or("bin");
    let detached = sidecar.with_extension(format!("static_mapped.{ext}"));
    fs::rename(sidecar, &detached).expect("relocate sidecar for static mapping");
    let mapped = std::mem::ManuallyDrop::new(
        unsafe { z42::pal::dynlib::Library::open(&detached) }.expect("map AOT image"),
    );
    unsafe { mapped.symbol::<*const Z42AotImageDescriptor>(sym) }.expect("resolve AOT symbol")
}

fn project_root() -> PathBuf {
    PathBuf::from(env!("Z42_RUNTIME_DIR"))
        .parent()
        .expect("src/")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn committed_zbc(name: &str) -> PathBuf {
    project_root()
        .join("src/compiler/z42.binary/tests/fixtures/zbc-format")
        .join(name)
        .join("source.zbc")
}

fn sidecar_ext() -> &'static str {
    if cfg!(target_os = "windows") {
        "dll"
    } else if cfg!(any(target_os = "macos", target_os = "ios")) {
        "dylib"
    } else {
        "so"
    }
}

fn register_in_process_backends() {
    #[cfg(feature = "interp")]
    unsafe {
        register_static_component(Z42_COMPONENT_ID_INTERP, z42_interp::z42_interp_init)
            .expect("register static z42-interp");
    }
    #[cfg(all(feature = "jit", z42_jit_supported))]
    unsafe {
        register_static_component(
            z42::components::abi::Z42_COMPONENT_ID_JIT,
            z42_jit::component::z42_jit_init,
        )
        .expect("register static z42-jit");
    }
    unsafe {
        register_static_component(Z42_COMPONENT_ID_AOT, z42_aot::z42_aot_init)
            .expect("register static z42-aot");
    }
}

fn find_main_entry(program: &LoadedProgram) -> String {
    program
        .module()
        .functions
        .iter()
        .find(|f| f.name == "Main" || f.name.ends_with(".Main"))
        .map(|f| f.name.clone())
        .expect("fixture module contains Main entry")
}

#[test]
fn offline_compile_aot_emits_obj_staticlib_shared_and_cross_targets() {
    register_in_process_backends();
    let dir = TempDir::new("offline_emit");
    let zbc = dir.path().join("calc.zbc");
    fs::copy(committed_zbc("multi-method"), &zbc).expect("copy multi-method zbc");

    // 1. Host relocatable object (.o / .obj)
    let obj_out = compile_aot_package(&AotCompileOptions {
        input: zbc.clone(),
        output: None,
        target: None,
        emit: AotEmitKind::Obj,
    })
    .expect("compile host AOT object");
    assert!(obj_out.is_file(), "expected object at {}", obj_out.display());
    assert!(fs::metadata(&obj_out).expect("stat obj").len() > 128);

    // 2. Cross-target relocatable objects (Mach-O arm64 iOS, ELF arm64 Linux, COFF x64 Windows)
    let ios_obj = dir.path().join("calc_ios.o");
    compile_aot_package(&AotCompileOptions {
        input: zbc.clone(),
        output: Some(ios_obj.clone()),
        target: Some("ios-arm64".into()),
        emit: AotEmitKind::Obj,
    })
    .expect("compile cross-target ios-arm64 AOT object");
    let ios_bytes = fs::read(&ios_obj).expect("read ios-arm64 object");
    assert_eq!(
        u32::from_le_bytes([ios_bytes[0], ios_bytes[1], ios_bytes[2], ios_bytes[3]]),
        0xFEED_FACF,
        "ios-arm64 object must carry 64-bit Mach-O magic"
    );

    let linux_arm_obj = dir.path().join("calc_linux_arm64.o");
    compile_aot_package(&AotCompileOptions {
        input: zbc.clone(),
        output: Some(linux_arm_obj.clone()),
        target: Some("linux-arm64".into()),
        emit: AotEmitKind::Obj,
    })
    .expect("compile cross-target linux-arm64 AOT object");
    let elf_bytes = fs::read(&linux_arm_obj).expect("read linux-arm64 object");
    assert_eq!(&elf_bytes[..4], b"\x7FELF", "linux-arm64 object must carry ELF magic");

    let win_obj = dir.path().join("calc_win_x64.obj");
    compile_aot_package(&AotCompileOptions {
        input: zbc.clone(),
        output: Some(win_obj.clone()),
        target: Some("windows-x64".into()),
        emit: AotEmitKind::Obj,
    })
    .expect("compile cross-target windows-x64 AOT object");
    let coff_bytes = fs::read(&win_obj).expect("read windows-x64 object");
    assert_eq!(
        u16::from_le_bytes([coff_bytes[0], coff_bytes[1]]),
        0x8664,
        "windows-x64 object must carry IMAGE_FILE_MACHINE_AMD64"
    );

    // 3. Static archive (.a / .lib)
    let static_out = compile_aot_package(&AotCompileOptions {
        input: zbc.clone(),
        output: None,
        target: None,
        emit: AotEmitKind::StaticLib,
    })
    .expect("compile host AOT static archive");
    assert!(static_out.is_file(), "expected archive at {}", static_out.display());
    assert!(fs::metadata(&static_out).expect("stat staticlib").len() > 128);

    // 4. Dynamic sidecar shared library (<stem>.aot.{so,dylib,dll})
    let shared_out = compile_aot_package(&AotCompileOptions {
        input: zbc.clone(),
        output: None,
        target: None,
        emit: AotEmitKind::Shared,
    })
    .expect("compile host AOT shared sidecar");
    assert_eq!(
        shared_out,
        dir.path().join(format!("calc.aot.{}", sidecar_ext())),
        "default shared output must sit alongside input with .aot.<ext>"
    );
    let lib = unsafe { z42::pal::dynlib::Library::open(&shared_out) }.expect("dlopen AOT sidecar");
    let generic_sym = unsafe { lib.symbol::<*const Z42AotImageDescriptor>("z42_aot_image_v1") }
        .expect("sidecar exports z42_aot_image_v1");
    let slug_sym = unsafe { lib.symbol::<*const Z42AotImageDescriptor>("z42_aot_image_calc_v1") }
        .expect("sidecar exports z42_aot_image_calc_v1");
    let desc = unsafe { &*generic_sym };
    let slug_desc = unsafe { &*slug_sym };
    assert_eq!(desc.magic, Z42_AOT_IMAGE_MAGIC);
    assert_eq!(desc.abi_version, Z42_AOT_IMAGE_ABI_VERSION);
    assert_eq!(desc.pkg_hash, slug_desc.pkg_hash);
    assert_eq!(desc.funcs_ptr, slug_desc.funcs_ptr);
    assert_eq!(desc.funcs_len, slug_desc.funcs_len);
    assert_eq!(desc.helpers_ptr, slug_desc.helpers_ptr);
    assert_eq!(desc.helpers_state_ptr, slug_desc.helpers_state_ptr);
    assert!(desc.funcs_len >= 4, "Calculator methods + Main should be AOT-compiled");
}

#[test]
fn standalone_zbc_executes_natively_via_dynamic_sidecar_and_static_registration() {
    let _lock = static_guard();
    clear_static_aot_images();
    register_in_process_backends();

    let dir = TempDir::new("standalone_exec");
    // `with-frcs` is a stdlib-free module (`Demo.Square` + `Demo.Main` delegate invocation via FRCS).
    let zbc = dir.path().join("with-frcs.zbc");
    fs::copy(committed_zbc("with-frcs"), &zbc).expect("copy zbc fixture");
    let sidecar = compile_aot_package(&AotCompileOptions {
        input: zbc.clone(),
        output: None,
        target: None,
        emit: AotEmitKind::Shared,
    })
    .expect("compile AOT sidecar");
    assert!(sidecar.is_file());

    // Dynamic sidecar load (`ExecMode::Aot`) executes AOT code directly without JIT compilation.
    let prog = LoadedProgram::load_file(
        zbc.to_str().expect("utf8 path"),
        LoadOptions {
            mode: ExecMode::Aot,
            ..Default::default()
        },
    )
    .expect("load zbc in ExecMode::Aot with sidecar");
    assert_eq!(
        prog.invoke("Demo.Square", &[Value::I64(7)]).expect("invoke Demo.Square via AOT"),
        Some(Value::I64(49))
    );
    let main = find_main_entry(&prog);
    prog.invoke(&main, &[]).expect("invoke Demo.Main via AOT sidecar");
    #[cfg(any(feature = "shared-core", feature = "jit-test-support"))]
    {
        let core = verification_context(&prog).core();
        assert_eq!(
            core.diagnostics().snapshot(core.threads()).jit_methods_compiled,
            0,
            "AOT execution of fully compiled module must not trigger JIT compilation"
        );
    }

    // Disallowing runtime native loads (`allow_runtime = false`) rejects dynamic sidecar loading.
    let mut no_runtime = z42::loader::NativeLoading::default();
    no_runtime.allow_runtime = false;
    let denied = LoadedProgram::load_file(
        zbc.to_str().expect("utf8 path"),
        LoadOptions {
            mode: ExecMode::Aot,
            native: no_runtime,
            ..Default::default()
        },
    )
    .err()
    .expect("allow_runtime=false must reject dynamic AOT sidecar")
    .to_string();
    assert!(denied.contains("disabled"), "unexpected error: {denied}");

    // Static AOT image registration (`z42_aot_register_static` / iOS static-link model):
    // map the compiled library into memory, remove the file sidecar, register the static
    // descriptor pointer via C ABI, and load raw bytecode bytes with `ExecMode::Aot`.
    let desc_ptr = detach_and_map_static_image(&sidecar, "z42_aot_image_v1");

    assert_eq!(
        unsafe { z42_aot_register_static(desc_ptr) },
        ComponentStatus::OK
    );
    // Idempotent re-registration of the exact same pointer succeeds.
    assert_eq!(
        unsafe { z42_aot_register_static(desc_ptr) },
        ComponentStatus::OK
    );

    let raw_bytes = fs::read(&zbc).expect("read zbc bytes");
    let prog = LoadedProgram::load_bytes(
        &raw_bytes,
        LoadOptions {
            mode: ExecMode::Aot,
            ..Default::default()
        },
    )
    .expect("load bytes via statically registered AOT image");
    assert_eq!(
        prog.invoke("Demo.Square", &[Value::I64(9)]).expect("invoke Demo.Square via static AOT"),
        Some(Value::I64(81))
    );
    let main = find_main_entry(&prog);
    prog.invoke(&main, &[]).expect("invoke Demo.Main via static AOT image");

    // Disallowing static native providers (`allow_static = false`) blocks static AOT execution.
    let mut no_static = z42::loader::NativeLoading::default();
    no_static.allow_static = false;
    let denied = LoadedProgram::load_bytes(
        &raw_bytes,
        LoadOptions {
            mode: ExecMode::Aot,
            native: no_static,
            ..Default::default()
        },
    )
    .err()
    .expect("allow_static=false must reject static AOT execution")
    .to_string();
    assert!(
        denied.contains("disabled") || denied.contains("AOT backend unavailable"),
        "unexpected error: {denied}"
    );

    z42_aot_clear_static();
}

#[test]
fn stale_and_corrupt_aot_images_fail_explicitly_in_aot_mode_and_are_ignored_otherwise() {
    let _lock = static_guard();
    clear_static_aot_images();
    register_in_process_backends();

    let dir = TempDir::new("stale_and_corrupt");
    let app_zbc = dir.path().join("app.zbc");
    fs::copy(committed_zbc("multi-method"), &app_zbc).expect("copy multi-method");
    let sidecar = compile_aot_package(&AotCompileOptions {
        input: app_zbc.clone(),
        output: None,
        target: None,
        emit: AotEmitKind::Shared,
    })
    .expect("compile sidecar for v1 app.zbc");

    // Replace `app.zbc` with a different valid stdlib-free module (`with-frcs`) while keeping
    // the stale `app.aot.<ext>` sidecar on disk.
    fs::copy(committed_zbc("with-frcs"), &app_zbc).expect("overwrite app.zbc with v2");

    // 1. `ExecMode::Aot` MUST fail explicitly with a BLAKE3 content hash mismatch (no silent fallback!).
    let stale_err = LoadedProgram::load_file(
        app_zbc.to_str().expect("utf8"),
        LoadOptions {
            mode: ExecMode::Aot,
            ..Default::default()
        },
    )
    .err()
    .expect("stale AOT sidecar must be rejected")
    .to_string();
    assert!(
        stale_err.contains("content hash mismatch"),
        "expected BLAKE3 content hash mismatch diagnostic, got: {stale_err}"
    );

    // 2. `ExecMode::Interp` and `ExecMode::Jit` MUST NOT probe or load sidecar `.aot` files.
    let interp_prog = LoadedProgram::load_file(
        app_zbc.to_str().expect("utf8"),
        LoadOptions {
            mode: ExecMode::Interp,
            ..Default::default()
        },
    )
    .expect("Interp mode must ignore stale AOT sidecar");
    assert_eq!(
        interp_prog.invoke("Demo.Square", &[Value::I64(6)]).expect("Interp Demo.Square"),
        Some(Value::I64(36))
    );

    #[cfg(all(feature = "jit", z42_jit_supported))]
    {
        let jit_prog = LoadedProgram::load_file(
            app_zbc.to_str().expect("utf8"),
            LoadOptions {
                mode: ExecMode::Jit,
                ..Default::default()
            },
        )
        .expect("Jit mode must ignore stale AOT sidecar");
        assert_eq!(
            jit_prog.invoke("Demo.Square", &[Value::I64(6)]).expect("Jit Demo.Square"),
            Some(Value::I64(36))
        );
    }

    // 3. Stale STATICally registered AOT image for package/stem `app` must also fail explicitly.
    let desc_ptr = detach_and_map_static_image(&sidecar, "z42_aot_image_v1");
    unsafe { register_static_aot_image(desc_ptr) }.expect("register static v1 image");

    let static_stale_err = LoadedProgram::load_file(
        app_zbc.to_str().expect("utf8"),
        LoadOptions {
            mode: ExecMode::Aot,
            ..Default::default()
        },
    )
    .err()
    .expect("stale static AOT image must be rejected")
    .to_string();
    assert!(
        static_stale_err.contains("content hash mismatch"),
        "expected content hash mismatch for stale static AOT image, got: {static_stale_err}"
    );
    clear_static_aot_images();

    // 4. Corrupt garbage bytes in `<stem>.aot.<ext>` (fresh filename not previously cached):
    //    - `ExecMode::Aot` fails explicitly;
    //    - `ExecMode::Interp` & `ExecMode::Jit` ignore the corrupt file completely.
    let corrupt_zbc = dir.path().join("corrupt_app.zbc");
    let corrupt_sidecar = dir
        .path()
        .join(format!("corrupt_app.aot.{}", sidecar_ext()));
    fs::copy(committed_zbc("with-frcs"), &corrupt_zbc).expect("copy corrupt_app.zbc");
    fs::write(&corrupt_sidecar, b"corrupt-non-elf-aot-payload").expect("write corrupt sidecar");
    let corrupt_err = LoadedProgram::load_file(
        corrupt_zbc.to_str().expect("utf8"),
        LoadOptions {
            mode: ExecMode::Aot,
            ..Default::default()
        },
    )
    .err()
    .expect("corrupt AOT sidecar must fail in Aot mode")
    .to_string();
    assert!(
        corrupt_err.contains("failed to load AOT sidecar"),
        "unexpected corrupt sidecar diagnostic: {corrupt_err}"
    );

    let interp_ok = LoadedProgram::load_file(
        corrupt_zbc.to_str().expect("utf8"),
        LoadOptions {
            mode: ExecMode::Interp,
            ..Default::default()
        },
    )
    .expect("Interp mode must ignore corrupt AOT sidecar");
    assert_eq!(
        interp_ok.invoke("Demo.Square", &[Value::I64(8)]).expect("Interp beside corrupt sidecar"),
        Some(Value::I64(64))
    );
}

#[cfg(feature = "z42-test-fixtures")]
mod full_fixtures {
    use super::*;
    use std::ffi::{c_char, CString};
    use std::process::{Command, Output};
    use std::ptr;
    use std::sync::Arc;
    use z42::host::{
        z42_host_file_write, z42_host_initialize, z42_host_invoke, z42_host_load_bytes,
        z42_host_resolve_entry, z42_host_shutdown, FileKind, FileResolver, Z42Entry,
        Z42ExecMode, Z42FileRequest, Z42FileWriter, Z42Host, Z42HostConfig, Z42HostStatus,
        Z42Module, Z42Value, Z42_FILE_KIND_ZBC, Z42_FILE_KIND_ZPKG, Z42_FILE_STATUS_ERROR,
        Z42_FILE_STATUS_FOUND, Z42_FILE_STATUS_NOT_FOUND, Z42_HOST_ABI_VERSION,
        Z42_VALUE_TAG_I64,
    };

    const EXPECTED_APP_STDOUT: &str = "aot-check:42:dep[v1:42]\n";

    fn stdlib_dir() -> PathBuf {
        PathBuf::from(env!("Z42_EMBEDDING_TEST_LIBS"))
    }

    fn aot_stdlib_dir() -> &'static Path {
        static DIR: std::sync::OnceLock<TempDir> = std::sync::OnceLock::new();
        DIR.get_or_init(|| {
            let dir = TempDir::new("aot_stdlib");
            let core_src = stdlib_dir().join("z42.core.zbin");
            assert!(core_src.is_file(), "missing stdlib {}", core_src.display());
            let core_dst = dir.path().join("z42.core.zbin");
            fs::copy(&core_src, &core_dst).expect("stage z42.core.zbin");
            assert_vm_ok(
                &run_vm_with_libs(&["--compile-aot", core_dst.to_str().expect("utf8")], dir.path()),
                "z42vm --compile-aot z42.core.zbin",
            );
            dir
        })
        .path()
    }

    fn fixture_v1_dir() -> PathBuf {
        PathBuf::from(env!("Z42_TEST_FIXTURE_DIR")).join("aot_e2e/v1")
    }

    fn fixture_v2_dir() -> PathBuf {
        PathBuf::from(env!("Z42_TEST_FIXTURE_DIR")).join("aot_e2e/v2")
    }

    fn stage_v1_packages(dst: &Path) -> (PathBuf, PathBuf) {
        let v1 = fixture_v1_dir();
        let dep_src = v1.join("aot.dep.zbin");
        let app_src = v1.join("aot.app.zbin");
        assert!(dep_src.is_file(), "missing prebuilt fixture {}", dep_src.display());
        assert!(app_src.is_file(), "missing prebuilt fixture {}", app_src.display());
        let dep_dst = dst.join("aot.dep.zbin");
        let app_dst = dst.join("aot.app.zbin");
        fs::copy(&dep_src, &dep_dst).expect("stage aot.dep.zbin");
        fs::copy(&app_src, &app_dst).expect("stage aot.app.zbin");
        (dep_dst, app_dst)
    }

    fn run_vm_with_libs(args: &[&str], libs: &Path) -> Output {
        Command::new(env!("CARGO_BIN_EXE_z42vm"))
            .args(args)
            .env("Z42_LIBS", libs)
            .env_remove("Z42_MODE")
            .output()
            .expect("spawn z42vm")
    }

    fn run_vm(args: &[&str]) -> Output {
        run_vm_with_libs(args, aot_stdlib_dir())
    }

    fn assert_vm_ok(out: &Output, context: &str) -> String {
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "{context} failed ({:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            out.status.code()
        );
        stdout
    }

    struct MultiDirResolver(Vec<PathBuf>);

    impl FileResolver for MultiDirResolver {
        fn resolve(&self, name: &str, kind: FileKind) -> anyhow::Result<Option<Vec<u8>>> {
            if !matches!(kind, FileKind::Zpkg | FileKind::Zbc) {
                return Ok(None);
            }
            for root in &self.0 {
                let candidate = root.join(name);
                if candidate.is_file() {
                    return Ok(Some(fs::read(candidate)?));
                }
            }
            Ok(None)
        }
    }

    struct CResolverCtx {
        dirs: Vec<PathBuf>,
    }

    unsafe extern "C" fn c_multi_dir_resolve(
        request: *const Z42FileRequest,
        writer: *mut Z42FileWriter,
        user_data: *mut core::ffi::c_void,
    ) -> i32 {
        let req = unsafe { &*request };
        if req.kind != Z42_FILE_KIND_ZPKG && req.kind != Z42_FILE_KIND_ZBC {
            return Z42_FILE_STATUS_NOT_FOUND;
        }
        let Ok(name) = unsafe { std::ffi::CStr::from_ptr(req.file_name) }.to_str() else {
            return Z42_FILE_STATUS_ERROR;
        };
        let ctx = unsafe { &*(user_data as *const CResolverCtx) };
        for dir in &ctx.dirs {
            let path = dir.join(name);
            if let Ok(bytes) = fs::read(&path) {
                let status = unsafe { z42_host_file_write(writer, bytes.as_ptr(), bytes.len()) };
                return if status == Z42HostStatus::Ok {
                    Z42_FILE_STATUS_FOUND
                } else {
                    Z42_FILE_STATUS_ERROR
                };
            }
        }
        Z42_FILE_STATUS_NOT_FOUND
    }

    #[test]
    fn cli_compile_aot_and_exec_mode_flags_validate_and_execute_subprocess() {
        // 1. Invalid CLI flag combinations exit with status 2.
        for bad_args in [
            &["--compile-aot"][..],
            &["-o", "out.so", "app.zpkg"][..],
            &["--emit", "obj", "app.zpkg"][..],
            &["--target", "ios-arm64", "app.zpkg"][..],
            &["--compile-aot", "app.zpkg", "--mode", "aot"][..],
            &["--compile-aot", "app.zpkg", "AotApp.Main"][..],
            &["--aot-trim", "app.zbin"][..],
            &["--compile-aot", "--aot-root", "Main", "app.zbin"][..],
            &["--compile-aot", "--aot-trim", "--aot-require-native", "app.zbin"][..],
        ] {
            let out = run_vm(bad_args);
            assert_eq!(
                out.status.code(),
                Some(2),
                "expected exit 2 for invalid CLI args {bad_args:?}, stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        // 2. Subprocess `z42vm --compile-aot` compiles both `aot.dep.zbin` and `aot.app.zbin`,
        //    and `z42vm --mode {interp,jit,aot}` all produce identical output.
        let dir = TempDir::new("cli_subprocess");
        let (dep_zpkg, app_zpkg) = stage_v1_packages(dir.path());

        assert_vm_ok(
            &run_vm(&["--compile-aot", dep_zpkg.to_str().expect("utf8")]),
            "z42vm --compile-aot aot.dep.zbin",
        );
        assert_vm_ok(
            &run_vm(&["--compile-aot", app_zpkg.to_str().expect("utf8")]),
            "z42vm --compile-aot aot.app.zbin",
        );
        assert!(dir.path().join(format!("aot.dep.aot.{}", sidecar_ext())).is_file());
        assert!(dir.path().join(format!("aot.app.aot.{}", sidecar_ext())).is_file());

        for mode in ["full-interp", "full-jit", "full-aot", "aot-jit", "aot-interp", "interp", "jit", "aot"] {
            let stdout = assert_vm_ok(
                &run_vm(&["--mode", mode, app_zpkg.to_str().expect("utf8")]),
                &format!("z42vm --mode {mode}"),
            );
            assert_eq!(stdout, EXPECTED_APP_STDOUT, "mode={mode} output mismatch");
        }
    }

    #[test]
    fn trimmed_image_preserves_package_indices_and_rejects_unbound_roots() {
        let dir = TempDir::new("trim");
        let (dep, app) = stage_v1_packages(dir.path());
        let original = fs::read(&app).unwrap();
        let path = app.to_str().unwrap();
        let bad = run_vm(&["--compile-aot", "--aot-trim", "--aot-root", "Missing.fn", path]);
        assert!(!bad.status.success());
        assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown AOT root"));
        let no_entry = run_vm(&["--compile-aot", "--aot-trim", dep.to_str().unwrap()]);
        assert!(!no_entry.status.success());
        let library = run_vm(&["--compile-aot", "--aot-trim", "--aot-consumer", path, dep.to_str().unwrap()]);
        assert_vm_ok(&library, "select library methods from application");
        // Retain one static entry and its initializer. All other library
        // methods, including generic and virtual calls, must still execute.
        let pinned = run_vm(&["--compile-aot", "--aot-trim", "--aot-root",
            "AotDep.DepFormat.Tag$2$string$long", dep.to_str().unwrap()]);
        assert_vm_ok(&pinned, "pin one library function");
        assert!(String::from_utf8_lossy(&pinned.stderr).contains("2 selected, 2 native"));
        let trimmed = run_vm(&["--compile-aot", "--aot-trim", path]);
        assert_vm_ok(&trimmed, "compile selected AOT functions");
        assert!(String::from_utf8_lossy(&trimmed.stderr).contains("selected"));
        assert_eq!(fs::read(&app).unwrap(), original);
        for fallback in ["aot-fallback=interp", "aot-fallback=jit"] {
            let run = run_vm(&["--mode", "aot", "--set", fallback, path]);
            assert_eq!(assert_vm_ok(&run, "run trimmed AOT image"), EXPECTED_APP_STDOUT);
        }
    }

    #[test]
    fn full_language_multi_package_aot_execution_and_fallback_matrix() {
        // Matrix of (compile_app_aot, compile_dep_aot) across `full-aot` (strict), `aot-jit`, and `aot-interp`.
        // Exercises recursion, cross-package strings (`str_base > 0` in `aot.dep`), classes,
        // inheritance, virtual & interface VCall, generics (`typeof`, `is`, `as`, forwarded mta),
        // value-type structs (sret, by-value, fields), arrays, closures, typed exceptions across
        // frames, `Task.Yield()` async continuation resumption + GC across yield, native `ref`
        // parameter `CopyIn`/`WriteBack`, strict `full-aot` rejection, and hybrid AOT fallback.
        for (aot_app, aot_dep) in [(true, true), (true, false), (false, true), (false, false)] {
            let dir = TempDir::new(&format!("matrix_{aot_app}_{aot_dep}"));
            let (dep_zpkg, app_zpkg) = stage_v1_packages(dir.path());
            if aot_dep {
                assert_vm_ok(
                    &run_vm(&["--compile-aot", dep_zpkg.to_str().expect("utf8")]),
                    "compile aot.dep",
                );
            }
            if aot_app {
                assert_vm_ok(
                    &run_vm(&["--compile-aot", app_zpkg.to_str().expect("utf8")]),
                    "compile aot.app",
                );
            }

            // Hybrid modes (`aot-interp`, `aot-jit`) succeed for all 4 combinations.
            for mode in ["aot-interp", "aot-jit"] {
                let stdout = assert_vm_ok(
                    &run_vm(&["--mode", mode, app_zpkg.to_str().expect("utf8")]),
                    &format!("matrix app={aot_app} dep={aot_dep} mode={mode}"),
                );
                assert_eq!(
                    stdout, EXPECTED_APP_STDOUT,
                    "parity mismatch for app={aot_app} dep={aot_dep} mode={mode}"
                );
            }

            // Strict `full-aot` succeeds ONLY when both app and dep have AOT images;
            // any missing entry or dependency AOT image must fail explicitly with zero fallback.
            let strict_out = run_vm(&["--mode", "full-aot", app_zpkg.to_str().expect("utf8")]);
            if aot_app && aot_dep {
                let stdout = assert_vm_ok(&strict_out, "matrix app=true dep=true mode=full-aot");
                assert_eq!(stdout, EXPECTED_APP_STDOUT, "parity mismatch for full-aot");

                // Even when app & dep both have AOT images, running against uncompiled stdlib
                // in strict `full-aot` must fail explicitly with zero fallback.
                let no_std_out = run_vm_with_libs(
                    &["--mode", "full-aot", app_zpkg.to_str().expect("utf8")],
                    &stdlib_dir(),
                );
                assert!(
                    !no_std_out.status.success(),
                    "full-aot must fail when stdlib lacks AOT image"
                );
                let no_std_err = String::from_utf8_lossy(&no_std_out.stderr);
                assert!(
                    no_std_err.contains("full-aot"),
                    "expected strict full-aot diagnostic for uncompiled stdlib, got: {no_std_err}"
                );
            } else {
                assert!(
                    !strict_out.status.success(),
                    "full-aot must fail when app={aot_app} dep={aot_dep}, got stdout: {}",
                    String::from_utf8_lossy(&strict_out.stdout)
                );
                let stderr = String::from_utf8_lossy(&strict_out.stderr);
                assert!(
                    stderr.contains("full-aot"),
                    "expected strict full-aot diagnostic for app={aot_app} dep={aot_dep}, got: {stderr}"
                );
            }
        }
    }

    #[test]
    fn multi_vm_isolation_and_c_host_abi_execute_aot_packages() {
        let _lock = static_guard();
        clear_static_aot_images();
        register_in_process_backends();

        let dir = TempDir::new("multi_vm_and_c_host");
        let (dep_zpkg, app_zpkg) = stage_v1_packages(dir.path());
        let dep_aot = compile_aot_package(&AotCompileOptions {
            input: dep_zpkg.clone(),
            output: None,
            target: None,
            emit: AotEmitKind::Shared,
        })
        .expect("compile dep AOT sidecar");
        let app_aot = compile_aot_package(&AotCompileOptions {
            input: app_zpkg.clone(),
            output: None,
            target: None,
            emit: AotEmitKind::Shared,
        })
        .expect("compile app AOT sidecar");

        // 1. Two independent VMs concurrently executing the same dynamic AOT image (`aot.app`)
        //    with `FileResolver`-resolved dependencies in `aot-interp` hybrid mode keep
        //    completely isolated static state (`AppState.Counter`).
        let core_aot_name = format!("z42.core.aot.{}", sidecar_ext());
        let core_aot_copy = dir.path().join(&core_aot_name);
        fs::copy(aot_stdlib_dir().join(&core_aot_name), &core_aot_copy)
            .expect("stage z42.core AOT sidecar for static mapping");
        let resolver = Arc::new(MultiDirResolver(vec![
            dir.path().to_path_buf(),
            stdlib_dir(),
        ]));
        let load_vm = || {
            LoadedProgram::load_file(
                app_zpkg.to_str().expect("utf8"),
                LoadOptions {
                    mode: ExecMode::AotInterp,
                    file_resolver: Some(Arc::clone(&resolver) as Arc<dyn FileResolver>),
                    ..Default::default()
                },
            )
            .expect("load multi-package AOT program")
        };

        let vm1 = load_vm();
        let vm2 = load_vm();
        assert_eq!(vm1.invoke("AotApp.Step", &[Value::I64(10)]).expect("vm1 step 1"), Some(Value::I64(11)));
        assert_eq!(vm1.invoke("AotApp.Step", &[Value::I64(10)]).expect("vm1 step 2"), Some(Value::I64(12)));
        assert_eq!(vm2.invoke("AotApp.Step", &[Value::I64(10)]).expect("vm2 step 1"), Some(Value::I64(11)));
        assert_eq!(vm1.invoke("AotApp.RunAllChecks", &[]).expect("vm1 checks"), Some(Value::I64(42)));
        drop(vm1);
        assert_eq!(vm2.invoke("AotApp.Step", &[Value::I64(10)]).expect("vm2 step 2"), Some(Value::I64(12)));
        assert_eq!(vm2.invoke("AotApp.RunAllChecks", &[]).expect("vm2 checks"), Some(Value::I64(42)));
        drop(vm2);

        // 2. Embedded C Host ABI (`Z42_EXEC_MODE_AOT` + `z42_aot_register_static` + `FileResolver`,
        //    mirroring iOS static-linked multi-package AOT execution with zero local paths).
        let core_desc = detach_and_map_static_image(&core_aot_copy, "z42_aot_image_v1");
        let dep_desc = detach_and_map_static_image(&dep_aot, "z42_aot_image_aot_dep_v1");
        let app_desc = detach_and_map_static_image(&app_aot, "z42_aot_image_aot_app_v1");

        assert_eq!(unsafe { z42_aot_register_static(core_desc) }, ComponentStatus::OK);
        assert_eq!(unsafe { z42_aot_register_static(dep_desc) }, ComponentStatus::OK);
        assert_eq!(unsafe { z42_aot_register_static(app_desc) }, ComponentStatus::OK);

        let mut c_ctx = CResolverCtx {
            dirs: vec![dir.path().to_path_buf(), stdlib_dir()],
        };
        let cfg = Z42HostConfig {
            abi_version: Z42_HOST_ABI_VERSION,
            struct_size: core::mem::size_of::<Z42HostConfig>() as u32,
            exec_mode: Z42ExecMode::Aot as i32,
            stdout_sink: None,
            stderr_sink: None,
            sink_user_data: ptr::null_mut(),
            file_resolver: Some(c_multi_dir_resolve),
            file_resolver_user_data: ptr::from_mut(&mut c_ctx).cast(),
        };
        let app_bytes = fs::read(&app_zpkg).expect("read aot.app.zbin bytes");
        let logical_name = CString::new("aot.app.zbin").expect("cstring");
        let step_fqn = CString::new("AotApp.Step").expect("cstring");
        let checks_fqn = CString::new("AotApp.RunAllChecks").expect("cstring");

        unsafe {
            // Ensure no prior test left the process-global C host initialized.
            let mut host: *mut Z42Host = ptr::null_mut();
            assert_eq!(z42_host_initialize(&cfg, &mut host), Z42HostStatus::Ok);
            let mut module: *mut Z42Module = ptr::null_mut();
            assert_eq!(
                z42_host_load_bytes(
                    host,
                    logical_name.as_ptr(),
                    app_bytes.as_ptr(),
                    app_bytes.len(),
                    &mut module,
                ),
                Z42HostStatus::Ok
            );

            let mut step_entry: *mut Z42Entry = ptr::null_mut();
            assert_eq!(
                z42_host_resolve_entry(host, module, step_fqn.as_ptr() as *const c_char, &mut step_entry),
                Z42HostStatus::Ok
            );
            let arg = Z42Value {
                tag: Z42_VALUE_TAG_I64,
                reserved: 0,
                payload: 40,
            };
            let mut ret = Z42Value {
                tag: 0,
                reserved: 0,
                payload: 0,
            };
            assert_eq!(z42_host_invoke(step_entry, &arg, 1, &mut ret), Z42HostStatus::Ok);
            assert_eq!((ret.tag, ret.payload), (Z42_VALUE_TAG_I64, 41));
            assert_eq!(z42_host_invoke(step_entry, &arg, 1, &mut ret), Z42HostStatus::Ok);
            assert_eq!((ret.tag, ret.payload), (Z42_VALUE_TAG_I64, 42));

            let mut checks_entry: *mut Z42Entry = ptr::null_mut();
            assert_eq!(
                z42_host_resolve_entry(
                    host,
                    module,
                    checks_fqn.as_ptr() as *const c_char,
                    &mut checks_entry,
                ),
                Z42HostStatus::Ok
            );
            assert_eq!(z42_host_invoke(checks_entry, ptr::null(), 0, &mut ret), Z42HostStatus::Ok);
            assert_eq!((ret.tag, ret.payload), (Z42_VALUE_TAG_I64, 42));

            assert_eq!(z42_host_shutdown(host), Z42HostStatus::Ok);
        }

        z42_aot_clear_static();
    }

    #[test]
    fn stale_zpkg_sidecar_fails_in_aot_mode_and_is_ignored_in_interp_and_jit() {
        let dir = TempDir::new("stale_zpkg_subprocess");
        let (_dep_zpkg, app_zpkg) = stage_v1_packages(dir.path());
        assert_vm_ok(
            &run_vm(&["--compile-aot", app_zpkg.to_str().expect("utf8")]),
            "compile v1 aot.app.zbin",
        );

        // Overwrite `aot.app.zbin` with `v2/aot.app.zbin` while leaving v1's `.aot` sidecar in place.
        let v2_app = fixture_v2_dir().join("aot.app.zbin");
        assert!(v2_app.is_file(), "missing prebuilt v2 fixture {}", v2_app.display());
        fs::copy(&v2_app, &app_zpkg).expect("overwrite aot.app.zbin with v2");

        // `--mode aot` MUST fail hard with a BLAKE3 content hash mismatch.
        let aot_out = run_vm(&["--mode", "aot", app_zpkg.to_str().expect("utf8")]);
        assert!(
            !aot_out.status.success(),
            "`z42vm --mode aot` must reject stale .aot sidecar"
        );
        let stderr = String::from_utf8_lossy(&aot_out.stderr);
        assert!(
            stderr.contains("content hash mismatch"),
            "expected BLAKE3 content hash mismatch on stderr, got:\n{stderr}"
        );

        // `--mode interp` and `--mode jit` MUST ignore the stale `.aot` sidecar and run v2 cleanly.
        for mode in ["interp", "jit"] {
            let stdout = assert_vm_ok(
                &run_vm(&["--mode", mode, app_zpkg.to_str().expect("utf8")]),
                &format!("z42vm --mode {mode} beside stale .aot sidecar"),
            );
            assert_eq!(stdout, "aot-v2\n");
        }
    }
}
