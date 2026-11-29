//! `@z42/wasm` — WebAssembly facade for the z42 embedding API.
//!
//! Wraps [`z42::host::rust::Host`] so JavaScript / TypeScript hosts can drive
//! a z42 VM in-process inside a browser or Node.js runtime. All actual
//! VM logic lives in `z42_host` + `z42`; this crate is the JS-side
//! glue and the wasm-bindgen surface.
//!
//! Spec: 变更 add-platform-wasm/ (REVISION),
//!       docs/internals/src/runtime/embedding.md and the FileResolver contract.
//!
//! H4 scope: single VM instance, sync invoke, null / i64 / f64 / bool
//! marshaling. Async, multi-instance, string marshaling tracked in
//! embedding.md §12 Deferred.

use std::sync::{Arc, OnceLock};

use wasm_bindgen::prelude::*;
use z42::pal::fs::Vfs;
use z42::pal::fs::MemoryFs;

use z42::host::rust::{ExecMode, Host, HostConfig, Value};

mod error;
mod resolver;
mod value;

use crate::error::{js_error, to_js_error};
use crate::resolver::JsCallbackResolver;
use crate::value::{js_to_value, value_to_js};

// Bind `console.error` so the panic hook can surface the Rust panic message +
// location to the browser console (no `console_error_panic_hook` crate — keeps
// this crate dep-light while still emitting a real message before the wasm trap).
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = error)]
    fn console_error(s: &str);
}

/// Print better panic messages in the browser console / Node REPL.
///
/// diagnose-mobile-wasm-embed: a bare wasm panic aborts to `RuntimeError:
/// unreachable` with NO message — opaque when the embedded test-host (nested
/// an isolated VM per golden) traps in-browser. This hook logs the panic's message
/// + `file:line` to `console.error` *before* the trap, so Playwright's console
/// capture (embedded.spec.ts) surfaces the real cause in CI. Dep-light: uses the
/// `console.error` binding above, not the `console_error_panic_hook` crate.
#[wasm_bindgen(start)]
pub fn _init_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        console_error(&format!("z42 wasm panic: {info}"));
    }));
}

/// The in-memory file system of this page: `mountFile` / `mountAsset` write into it,
/// `readAsset` reads from it, and every VM this crate creates (`Z42VM`, `runTestApp`) is
/// handed it at construction. Host-level state — the runtime itself has no process-wide
/// file system; a VM sees exactly the VFS its creator passes.
fn page_vfs() -> &'static Arc<MemoryFs> {
    static VFS: OnceLock<Arc<MemoryFs>> = OnceLock::new();
    VFS.get_or_init(|| Arc::new(MemoryFs::new()))
}

fn page_vfs_handle() -> Arc<dyn Vfs> {
    page_vfs().clone()
}

/// Single-instance z42 VM handle for JavaScript hosts.
#[wasm_bindgen]
pub struct Z42VM {
    host: Host,
}

/// Opaque handle for a loaded `.zbc` module.
#[wasm_bindgen]
pub struct Z42VMModule {
    inner: z42::host::rust::Module,
}

/// Opaque handle for a resolved entry.
#[wasm_bindgen]
pub struct Z42VMEntry {
    inner: z42::host::rust::Entry,
}

#[wasm_bindgen]
impl Z42VM {
    /// Construct a new VM. `options` is a JS object:
    ///
    /// ```ts
    /// {
    ///   fileResolver?: (name: string, kind: number) => Uint8Array | null
    ///                | { resolve(name: string, kind: number): Uint8Array | null },
    ///   stdoutHandler?: (bytes: Uint8Array) => void,
    ///   stderrHandler?: (bytes: Uint8Array) => void,
    /// }
    /// ```
    ///
    /// `null` or `undefined` options are equivalent to all defaults
    /// (real `console.log` stdout, no resolver — caller must invoke
    /// only on a self-contained .zbc).
    #[wasm_bindgen(constructor)]
    pub fn new(options: JsValue) -> Result<Z42VM, JsValue> {
        register_backend()?;
        let mut cfg = HostConfig {
            exec_mode: ExecMode::Interp,
            vfs: Some(page_vfs_handle()),
            ..Default::default()
        };

        if !options.is_null() && !options.is_undefined() {
            // stdoutHandler
            if let Some(handler) = read_property(&options, "stdoutHandler") {
                cfg.stdout = Some(make_sink(handler));
            }
            // stderrHandler
            if let Some(handler) = read_property(&options, "stderrHandler") {
                cfg.stderr = Some(make_sink(handler));
            }
            // fileResolver — accepts both function and { resolve } object
            if let Some(target) = read_property(&options, "fileResolver") {
                let resolver: Arc<dyn z42::host::FileResolver> =
                    Arc::new(JsCallbackResolver::new(target));
                cfg.file_resolver = Some(resolver);
            }
        }

        let host = Host::new(cfg).map_err(to_js_error)?;
        Ok(Z42VM { host })
    }

    /// Resolve and execute an application with the same resolver as loadBytes.
    #[wasm_bindgen(js_name = runApp)]
    pub fn run_app(&self, name: &str, entry: Option<String>, args: Vec<String>) -> Result<(), JsValue> {
        self.host.run_app(name, entry.as_deref(), args).map_err(to_js_error)
    }

    /// Load a `.zbc` module from bytes. Bytes are copied internally;
    /// caller may reuse the buffer after this call.
    #[wasm_bindgen(js_name = loadZbc)]
    pub fn load_zbc(&self, bytes: &[u8]) -> Result<Z42VMModule, JsValue> {
        self.load_bytes(bytes, None)
    }

    #[wasm_bindgen(js_name = loadBytes)]
    pub fn load_bytes(&self, bytes: &[u8], file_name: Option<String>) -> Result<Z42VMModule, JsValue> {
        let inner = self.host.load_bytes(file_name.as_deref(), bytes).map_err(to_js_error)?;
        Ok(Z42VMModule { inner })
    }

    /// Resolve an entry by FQN (e.g. `"App.Main"` or
    /// `"App.Greeter::greet"`).
    #[wasm_bindgen(js_name = resolveEntry)]
    pub fn resolve_entry(
        &self,
        module: &Z42VMModule,
        fqn: &str,
    ) -> Result<Z42VMEntry, JsValue> {
        let inner = self.host.resolve_entry(&module.inner, fqn).map_err(to_js_error)?;
        Ok(Z42VMEntry { inner })
    }

    /// Invoke an entry. `args` is a JS array of `Z42VMValue`s (null /
    /// boolean / number / bigint). Returns the function's return
    /// value (or `null` for void).
    pub fn invoke(
        &self,
        entry: &Z42VMEntry,
        args: JsValue,
    ) -> Result<JsValue, JsValue> {
        let rust_args = parse_args(args)?;
        let result = self.host.invoke(&entry.inner, &rust_args).map_err(to_js_error)?;
        Ok(value_to_js(result))
    }

    /// Mount a zpkg (or any file) into the page's in-memory VFS at `path`. The VM
    /// runs on that VFS, so once the stdlib + z42c compiler zpkgs are mounted under
    /// (say) `/libs`, setting
    /// `Z42_LIBS=/libs` lets `DepScan` / z42c / `Script.Eval` **compile z42 source
    /// in the browser** — `File.ReadAllBytes` / `Path.Glob` route here, no real fs.
    /// (Runtime module loading is served separately by the `fileResolver`.)
    #[wasm_bindgen(js_name = mountFile)]
    pub fn mount_file(&self, path: &str, bytes: &[u8]) {
        page_vfs().mount(path, bytes.to_vec());
    }

    /// Compile + run a z42 **source string** in the browser. `module` is the loaded `z42.scripting` zpkg (`loadZbc` it once).
    /// The source goes in via the VFS (`/input.z42`, bytes — no string marshaling
    /// needed) and the program's output comes out via the configured
    /// `stdoutHandler`/`stderrHandler` (the eval result value / errors are printed
    /// there). Prereq: stdlib + z42c zpkgs mounted under `/libs` (`mountFile`).
    #[wasm_bindgen(js_name = evalIn)]
    pub fn eval_in(&self, module: &Z42VMModule, source: &str) -> Result<(), JsValue> {
        page_vfs().mount("/input.z42", source.as_bytes().to_vec());
        let entry = self
            .host
            .resolve_entry(&module.inner, "Z42.Scripting.evalFromVfs")
            .map_err(to_js_error)?;
        let no_args: [Value; 0] = [];
        self.host.invoke(&entry, &no_args).map_err(to_js_error)?;
        Ok(())
    }

    /// Explicitly tear down the VM. After this, all `Z42VMModule` /
    /// `Z42VMEntry` instances issued by this VM are invalid; subsequent
    /// method calls will throw `Z42VMNotInit`.
    ///
    /// JavaScript GC also drops the underlying `Host` (which runs
    /// `Drop` → `z42_host_shutdown`), but calling `dispose` makes the
    /// lifetime explicit — useful for tests and short-lived hosts.
    pub fn dispose(self) {
        // self consumes Self; Drop fires automatically.
    }
}

// The test corpus mounts regular program input and output files on the page VFS.
// The workload also supplies startup packages from selected VFS directories.
struct VfsFileResolver {
    vfs: Arc<dyn Vfs>,
    roots: Vec<std::path::PathBuf>,
}

impl z42::host::FileResolver for VfsFileResolver {
    fn resolve(&self, name: &str, _: z42::host::FileKind) -> anyhow::Result<Option<Vec<u8>>> {
        for root in &self.roots {
            let path = root.join(name);
            match self.vfs.read(path.to_str().ok_or_else(|| anyhow::anyhow!("invalid VFS name"))?) {
                Ok(bytes) => return Ok(Some(bytes)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(None)
    }
}

/// Mount a file (zpkg / zbc / manifest) into the page's in-memory VFS at `path`. The
/// VFS belongs to this module, not to a VM, so this needs no VM instance — call it
/// before [`run_test_app`]. Bytes are copied; the caller may reuse the buffer.
#[wasm_bindgen(js_name = mountAsset)]
pub fn mount_asset(path: &str, bytes: &[u8]) {
    page_vfs().mount(path, bytes.to_vec());
}

/// Read a file back out of the page's in-memory VFS (e.g. the agent's report file).
/// Returns the raw bytes; decode as UTF-8 on the JS side.
#[wasm_bindgen(js_name = readAsset)]
pub fn read_asset(path: &str) -> Result<Vec<u8>, JsValue> {
    page_vfs()
        .read(path)
        .map_err(|e| js_error("IoError", 30, &format!("{e:#}")))
}

/// Run the mounted test agent by exposing its app and library directories
/// through the regular FileResolver. The test data and report use the page VFS.
#[wasm_bindgen(js_name = runTestApp)]
pub fn run_test_app(
    app_path: &str,
    entry: &str,
    libs_dir: &str,
    args: Vec<String>,
) -> Result<(), JsValue> {
    register_backend()?;
    let file = std::path::Path::new(app_path);
    let name = file.file_name().and_then(std::ffi::OsStr::to_str)
        .ok_or_else(|| js_error("BadConfig", 3, "expected the mounted application's .zpkg path"))?;
    let mut roots = vec![file.parent().unwrap_or(std::path::Path::new("")).to_owned()];
    if !libs_dir.is_empty() { roots.push(libs_dir.into()); }
    let vfs = page_vfs_handle();
    let host = Host::new(HostConfig {
        exec_mode: ExecMode::Interp,
        vfs: Some(vfs.clone()),
        file_resolver: Some(Arc::new(VfsFileResolver { vfs, roots })),
        ..Default::default()
    }).map_err(to_js_error)?;
    host.run_app(name, (!entry.is_empty()).then_some(entry), args).map_err(to_js_error)
}

// ── Helpers ─────────────────────────────────────────────────────────────

fn read_property(obj: &JsValue, key: &str) -> Option<JsValue> {
    let v = js_sys::Reflect::get(obj, &JsValue::from_str(key)).ok()?;
    if v.is_null() || v.is_undefined() {
        None
    } else {
        Some(v)
    }
}

/// Wrap a JS function (or any callable) as a sink closure.
fn make_sink(js_fn: JsValue) -> Box<dyn Fn(&[u8]) + Send + Sync + 'static> {
    // Best-effort cast to Function; if the caller passed something
    // un-callable we silently no-op rather than crash the VM. They'll
    // notice during testing because their handler never fires.
    let func = js_fn.dyn_into::<js_sys::Function>().ok();
    Box::new(move |bytes: &[u8]| {
        if let Some(f) = &func {
            let arr = js_sys::Uint8Array::new_with_length(bytes.len() as u32);
            arr.copy_from(bytes);
            let _ = f.call1(&JsValue::NULL, &arr);
        }
    })
}

fn parse_args(args: JsValue) -> Result<Vec<Value>, JsValue> {
    if args.is_null() || args.is_undefined() {
        return Ok(Vec::new());
    }
    let arr = args.dyn_into::<js_sys::Array>().map_err(|_| {
        js_error("ArgMismatch", 21, "invoke args must be an Array")
    })?;
    let len = arr.length() as usize;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let js_val = arr.get(i as u32);
        out.push(js_to_value(&js_val)?);
    }
    Ok(out)
}

fn register_backend() -> Result<(), JsValue> {
    unsafe { z42::components::abi::register_static_component(z42::components::abi::INTERP_COMPONENT, z42_interp::component::z42_interp_init) }
        .map_err(|e| js_error("ComponentError", 1, &format!("{e:#}")))
}
