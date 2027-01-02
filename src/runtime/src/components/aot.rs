//! AOT component compiler invocation, static descriptor registry, and dynamic sidecar loading.

use core::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{bail, ensure, Context, Result};
use parking_lot::RwLock;

use super::abi::{
    AbiAotCompileUnit, AbiInterfaceRef, AbiStr, AotCompilerApi, ApiHeader, ComponentDescriptor,
    ComponentInitFn, ComponentInterface, ComponentStatus, CABI_COMPONENT_BUILD_ID,
    COMPONENT_ABI_VERSION, Z42AotImageDescriptor, Z42_AOT_IMAGE_MAGIC,
};
use super::{backend_library, static_factories};
use crate::loader::{NativeLoading, NativeOrigin};

fn static_images() -> &'static RwLock<Vec<usize>> {
    static IMAGES: OnceLock<RwLock<Vec<usize>>> = OnceLock::new();
    IMAGES.get_or_init(Default::default)
}

unsafe fn descriptor_pkg_name<'a>(desc: &'a Z42AotImageDescriptor) -> Option<&'a str> {
    if desc.pkg_name_len == 0 {
        return Some("");
    }
    if desc.pkg_name_ptr.is_null() {
        return None;
    }
    let bytes = unsafe { core::slice::from_raw_parts(desc.pkg_name_ptr, desc.pkg_name_len) };
    core::str::from_utf8(bytes).ok()
}

/// Register a statically linked AOT package image descriptor (`z42_aot_image_<pkg>_v1`)
/// for discovery by VMs running in `ExecMode::Aot`.
///
/// Repeating the exact same pointer registration is idempotent. Registering a different
/// descriptor pointer with the same `pkg_hash` or non-empty `pkg_name` is rejected.
///
/// # Safety
/// `desc` and all tables/code referenced by it must remain valid for the process lifetime
/// (or until [`clear_static_aot_images`] is called when no VM is executing AOT code).
pub unsafe fn register_static_aot_image(desc: *const Z42AotImageDescriptor) -> Result<()> {
    ensure!(
        !desc.is_null()
            && (desc as usize) % core::mem::align_of::<Z42AotImageDescriptor>() == 0,
        "AOT image descriptor pointer is null or misaligned"
    );
    let incoming = unsafe { &*desc };
    ensure!(
        incoming.magic == Z42_AOT_IMAGE_MAGIC,
        "AOT image descriptor has invalid magic bytes"
    );
    let incoming_name = unsafe { descriptor_pkg_name(incoming) }
        .ok_or_else(|| anyhow::anyhow!("AOT image descriptor carries invalid UTF-8 pkg_name"))?;

    let addr = desc as usize;
    let mut guard = static_images().write();
    for &existing_addr in guard.iter() {
        if existing_addr == addr {
            return Ok(());
        }
        let existing = unsafe { &*(existing_addr as *const Z42AotImageDescriptor) };
        ensure!(
            existing.pkg_hash != incoming.pkg_hash,
            "conflicting static AOT image descriptors registered for the same package hash"
        );
        if !incoming_name.is_empty() {
            if let Some(existing_name) = unsafe { descriptor_pkg_name(existing) } {
                ensure!(
                    existing_name != incoming_name,
                    "conflicting static AOT image descriptors registered for package `{incoming_name}`"
                );
            }
        }
    }
    guard.push(addr);
    Ok(())
}

/// Remove all statically registered AOT image descriptors.
///
/// Primarily intended for test isolation and embedders tearing down between independent hosts.
pub fn clear_static_aot_images() {
    static_images().write().clear();
}

/// Look up a statically registered AOT image descriptor matching `pkg_hash` (or matching
/// non-empty `pkg_name` so `AotEngineApi::attach_image` surfaces stale-hash errors explicitly).
pub(crate) fn find_static_aot_image(
    pkg_name: Option<&str>,
    pkg_hash: &[u8; 16],
    policy: &NativeLoading,
) -> Result<Option<*const Z42AotImageDescriptor>> {
    let guard = static_images().read();
    let mut name_match: Option<*const Z42AotImageDescriptor> = None;
    for &addr in guard.iter() {
        let ptr = addr as *const Z42AotImageDescriptor;
        let desc = unsafe { &*ptr };
        if &desc.pkg_hash == pkg_hash {
            drop(guard);
            policy.check(NativeOrigin::StaticLink)?;
            return Ok(Some(ptr));
        }
        if let Some(target_name) = pkg_name.filter(|s| !s.is_empty()) {
            if unsafe { descriptor_pkg_name(desc) } == Some(target_name) {
                name_match = Some(ptr);
            }
        }
    }
    drop(guard);
    if let Some(ptr) = name_match {
        policy.check(NativeOrigin::StaticLink)?;
        return Ok(Some(ptr));
    }
    Ok(None)
}

/// Platform dynamic sidecar extension (`so`, `dylib`, or `dll`).
pub(crate) const fn host_sidecar_ext() -> &'static str {
    if cfg!(target_os = "windows") {
        "dll"
    } else if cfg!(any(target_os = "macos", target_os = "ios")) {
        "dylib"
    } else {
        "so"
    }
}

/// Strip `.zbin`, `.zpkg`, or `.zbc` (case-insensitive) from `program_path` without truncating
/// dotted package stems such as `z42.core.zbin` → `z42.core.aot.<ext>`.
pub(crate) fn sidecar_path_for(program_path: &Path, ext: &str) -> PathBuf {
    let parent = program_path.parent();
    let file_name = program_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("module");
    let stem = strip_program_ext(file_name);
    let sidecar_name = format!("{stem}.aot.{ext}");
    match parent {
        Some(p) if !p.as_os_str().is_empty() => p.join(sidecar_name),
        _ => PathBuf::from(sidecar_name),
    }
}

pub(crate) fn strip_program_ext(file_name: &str) -> &str {
    if file_name.len() > 5
        && (file_name[file_name.len() - 5..].eq_ignore_ascii_case(".zbin")
            || file_name[file_name.len() - 5..].eq_ignore_ascii_case(".zpkg"))
    {
        &file_name[..file_name.len() - 5]
    } else if file_name.len() > 4 && file_name[file_name.len() - 4..].eq_ignore_ascii_case(".zbc") {
        &file_name[..file_name.len() - 4]
    } else {
        file_name
    }
}

/// Sanitize a package or file stem into an ASCII C symbol slug (`[A-Za-z0-9_]`).
pub(crate) fn sanitize_symbol_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().max(3));
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' {
            out.push(b as char);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push_str("pkg");
    } else if out.as_bytes()[0].is_ascii_digit() {
        out.insert(0, '_');
    }
    out
}

/// Probe and open an adjacent `<stem>.aot.{so,dylib,dll}` sidecar for `program_path`.
///
/// Returns `Ok(None)` only when the sidecar file does not exist on disk. If the file
/// exists, any policy denial, `dlopen` failure, or missing/misaligned descriptor symbol
/// returns `Err` (never silent fallback).
pub(crate) fn load_sidecar_aot_image(
    program_path: &Path,
    pkg_slug: &str,
    policy: &NativeLoading,
) -> Result<Option<(*const Z42AotImageDescriptor, Arc<dyn Send + Sync>)>> {
    let sidecar = sidecar_path_for(program_path, host_sidecar_ext());
    if !sidecar.is_file() {
        return Ok(None);
    }
    policy.check(NativeOrigin::RuntimeLoad)?;
    #[cfg(feature = "component-loading")]
    {
        let image = unsafe { crate::loader::code::open(&sidecar, policy) }
            .with_context(|| format!("failed to load AOT sidecar `{}`", sidecar.display()))?;
        let slug_sym = format!("z42_aot_image_{pkg_slug}_v1");
        let desc = unsafe { image.symbol::<*const Z42AotImageDescriptor>("z42_aot_image_v1") }
            .or_else(|_| unsafe { image.symbol::<*const Z42AotImageDescriptor>(&slug_sym) })
            .with_context(|| {
                format!(
                    "AOT sidecar `{}` does not export `z42_aot_image_v1` or `{slug_sym}`",
                    sidecar.display()
                )
            })?;
        ensure!(
            !desc.is_null()
                && (desc as usize) % core::mem::align_of::<Z42AotImageDescriptor>() == 0,
            "AOT sidecar `{}` exported a null or misaligned descriptor",
            sidecar.display()
        );
        Ok(Some((desc, image)))
    }
    #[cfg(not(feature = "component-loading"))]
    {
        let _ = pkg_slug;
        bail!(
            "AOT sidecar `{}` exists, but dynamic library loading is disabled in this runtime build",
            sidecar.display()
        );
    }
}

fn resolve_aot_compiler_init(
    policy: &NativeLoading,
) -> Result<(ComponentInitFn, Option<Arc<dyn Send + Sync>>)> {
    use super::abi::Z42_COMPONENT_ID_JIT;
    if let Some(init) = static_factories::backend(Z42_COMPONENT_ID_JIT) {
        policy.check(static_factories::origin(Z42_COMPONENT_ID_JIT))?;
        return Ok((init, None));
    }
    #[cfg(all(test, feature = "jit", z42_jit_supported))]
    {
        if policy.allows(NativeOrigin::StaticLink) {
            return Ok((z42_jit::component::z42_jit_init, None));
        }
    }
    policy.check(NativeOrigin::RuntimeLoad)?;
    #[cfg(feature = "component-loading")]
    {
        let (path, symbol) =
            backend_library::resolve(Z42_COMPONENT_ID_JIT, None, &policy.search_dirs, "JIT")?;
        let library = unsafe { crate::loader::code::open(&path, policy) }
            .with_context(|| format!("loading JIT/AOT compiler component `{}`", path.display()))?;
        let init = unsafe { library.symbol::<ComponentInitFn>(symbol) }?;
        Ok((init, Some(library)))
    }
    #[cfg(not(feature = "component-loading"))]
    {
        bail!("AOT compiler component unavailable: `z42_jit` is not statically linked and `component-loading` is disabled");
    }
}

/// Invoke `z42-jit`'s stateless [`AotCompilerApi::compile_object`] to emit `.o` / `.obj` bytes.
pub(crate) fn compile_aot_object(
    target: &str,
    pkg_name: &str,
    pkg_slug: &str,
    export_generic_symbol: bool,
    pkg_hash: &[u8; 16],
    units: &[AbiAotCompileUnit],
) -> Result<Vec<u8>> {
    use super::abi::Z42_COMPONENT_ID_JIT;
    let policy = NativeLoading::default();
    let (init, _keep_alive) = resolve_aot_compiler_init(&policy)?;
    let desc_ptr = unsafe { init() };
    ensure!(
        !desc_ptr.is_null()
            && (desc_ptr as usize) % core::mem::align_of::<ComponentDescriptor>() == 0,
        "JIT/AOT compiler component returned a null or misaligned descriptor"
    );
    let header = unsafe { desc_ptr.cast::<ApiHeader>().read() };
    ensure!(
        header.abi_version == COMPONENT_ABI_VERSION
            && header.struct_size as usize == core::mem::size_of::<ComponentDescriptor>(),
        "JIT/AOT compiler component descriptor ABI version/size mismatch"
    );
    let descriptor = unsafe { &*desc_ptr };
    ensure!(
        descriptor.id == Z42_COMPONENT_ID_JIT,
        "JIT/AOT compiler component returned unexpected ID {}",
        descriptor.id
    );
    ensure!(
        descriptor.build_id == CABI_COMPONENT_BUILD_ID,
        "JIT/AOT compiler component build identity mismatch"
    );
    let query = descriptor
        .query_interface
        .ok_or_else(|| anyhow::anyhow!("JIT/AOT compiler component has no query_interface callback"))?;

    let mut iface = AbiInterfaceRef::NONE;
    let st = unsafe {
        query(
            core::ptr::null_mut(),
            AotCompilerApi::ID,
            AotCompilerApi::VERSION,
            &mut iface,
        )
    };
    if st == ComponentStatus::UNAVAILABLE || iface.api.is_null() {
        bail!("AOT offline compiler (`AotCompilerApi`) is not enabled in the loaded `z42_jit` component");
    }
    ensure!(
        st == ComponentStatus::OK
            && (iface.api as usize) % core::mem::align_of::<AotCompilerApi>() == 0,
        "failed to query AotCompilerApi from `z42_jit`: status {}",
        st.0
    );
    let api_header = unsafe { &*iface.api };
    ensure!(
        api_header.abi_version == AotCompilerApi::VERSION
            && api_header.struct_size as usize == core::mem::size_of::<AotCompilerApi>(),
        "AotCompilerApi header version/size mismatch"
    );
    let api = unsafe { &*iface.api.cast::<AotCompilerApi>() };

    unsafe extern "C" fn collect_bytes(ctx: *mut c_void, ptr: *const u8, len: usize) {
        if !ctx.is_null() && (len == 0 || !ptr.is_null()) {
            let out = unsafe { &mut *ctx.cast::<Vec<u8>>() };
            if len > 0 {
                let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
                out.extend_from_slice(slice);
            }
        }
    }

    unsafe extern "C" fn collect_err(ctx: *mut c_void, ptr: *const u8, len: usize) {
        if !ctx.is_null() && len > 0 && !ptr.is_null() {
            let out = unsafe { &mut *ctx.cast::<String>() };
            let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
            *out = String::from_utf8_lossy(slice).into_owned();
        }
    }

    let layout = crate::exec::services::vm_layout();
    let mut obj_bytes = Vec::new();
    let mut err_msg = String::new();
    let status = unsafe {
        (api.compile_object)(
            AbiStr::from_str(target),
            AbiStr::from_str(pkg_name),
            AbiStr::from_str(pkg_slug),
            u8::from(export_generic_symbol),
            pkg_hash.as_ptr(),
            (layout as *const z42_rs::engine::layout::VmLayout).cast(),
            units.as_ptr(),
            units.len(),
            collect_bytes,
            (&mut obj_bytes as *mut Vec<u8>).cast(),
            collect_err,
            (&mut err_msg as *mut String).cast(),
        )
    };
    if status != ComponentStatus::OK {
        if err_msg.is_empty() {
            bail!("AOT object compilation failed with component status {}", status.0);
        }
        bail!("{err_msg}");
    }
    Ok(obj_bytes)
}
