//! Stateless cross-target offline Cranelift `ObjectModule` AOT compiler (`feature = "compiler"`).
//!
//! Emits standalone, zero-undefined-external-symbol relocatable `.o` / `.obj` files
//! containing compiled `Normal` and `AsyncResume` machine code, deduplicated `.rodata`
//! literals, local indirect helper trampolines over `__z42_aot_helpers`, and the exported
//! [`Z42AotImageDescriptor`] table (`z42_aot_image_<slug>_v1` and optional `z42_aot_image_v1`).

use core::str::FromStr;

use cranelift_codegen::ir::{types, AbiParam};
use cranelift_codegen::settings::Configurable as _;
use cranelift_codegen::Context;
use cranelift_frontend::FunctionBuilderContext;
use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module as CraneliftModule};
use cranelift_object::{ObjectBuilder, ObjectModule};
use target_lexicon::{Architecture, BinaryFormat, Environment, OperatingSystem, Triple};
use z42_abi::component::{
    aot_arch, aot_os, AbiAotCompileUnit, Z42AotFuncEntry, Z42AotImageDescriptor,
    Z42AotSuspendSite, Z42_AOT_FUNC_FLAG_CORE_VCALL, Z42_AOT_FUNC_FLAG_HAS_ASYNC_BUILTIN,
    Z42_AOT_FUNC_FLAG_SRET, Z42_AOT_IMAGE_ABI_VERSION, Z42_AOT_IMAGE_MAGIC,
};
use z42_rs::engine::native::helpers::HELPER_COUNT;
use crate::ic::IcArena;
use crate::imports::declare_aot_trampolines;
use crate::rodata::AotRodataPool;
use crate::translate::{self, EntryMode};
use z42_rs::engine::ir::{IrFunction, IR_METHOD_FLAG_SRET, IR_METHOD_FLAG_VCALL_FORWARD};
use z42_rs::engine::layout::{VmLayout, VM_LAYOUT_VERSION};

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(core::mem::size_of::<Z42AotSuspendSite>() == 8);
    assert!(core::mem::size_of::<Z42AotFuncEntry>() == 80);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, name_ptr) == 0);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, name_len) == 8);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, local_fn_idx) == 16);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, max_reg) == 20);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, param_count) == 24);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, flags) == 28);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, gc_root_mask_lo) == 32);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, gc_root_mask_hi) == 40);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, code_ptr) == 48);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, resume_ptr) == 56);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, resume_sites_ptr) == 64);
    assert!(core::mem::offset_of!(Z42AotFuncEntry, resume_sites_len) == 72);

    assert!(core::mem::size_of::<Z42AotImageDescriptor>() == 104);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, magic) == 0);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, abi_version) == 4);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, vm_layout_version) == 8);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, arch_id) == 12);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, os_id) == 16);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, flags) == 20);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, pkg_hash) == 24);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, pkg_name_ptr) == 40);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, pkg_name_len) == 48);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, funcs_ptr) == 56);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, funcs_len) == 64);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, helpers_ptr) == 72);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, helpers_len) == 80);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, satb_marking_ptr_slot) == 88);
    assert!(core::mem::offset_of!(Z42AotImageDescriptor, helpers_state_ptr) == 96);
};

/// Resolve a z42 RID (e.g. `linux-x64`, `ios-arm64`) or target triple (empty = host)
/// into `(Triple, arch_id, os_id)`.
pub fn resolve_target(spec: &str) -> Result<(Triple, u32, u32), String> {
    let triple = if spec.is_empty() {
        Triple::host()
    } else {
        let mapped = match spec {
            "linux-x64" => "x86_64-unknown-linux-gnu",
            "linux-arm64" => "aarch64-unknown-linux-gnu",
            "macos-arm64" => "aarch64-apple-darwin",
            "macos-x64" => "x86_64-apple-darwin",
            "windows-x64" => "x86_64-pc-windows-msvc",
            "windows-arm64" => "aarch64-pc-windows-msvc",
            "android-arm64" => "aarch64-linux-android",
            "android-x64" => "x86_64-linux-android",
            "ios-arm64" => "aarch64-apple-ios",
            "iossim-arm64" => "aarch64-apple-ios-sim",
            other => other,
        };
        Triple::from_str(mapped).map_err(|e| format!("invalid AOT target `{spec}`: {e}"))?
    };

    let arch_id = match triple.architecture {
        Architecture::X86_64 => aot_arch::X86_64,
        Architecture::Aarch64(_) => aot_arch::AARCH64,
        other => {
            return Err(format!(
                "unsupported AOT target architecture `{other:?}` in `{triple}` (supported: x86_64, aarch64)"
            ))
        }
    };

    let os_id = match triple.operating_system {
        OperatingSystem::Linux => {
            if triple.environment == Environment::Android {
                aot_os::ANDROID
            } else {
                aot_os::LINUX
            }
        }
        OperatingSystem::Darwin(_) | OperatingSystem::MacOSX(_) => aot_os::MACOS,
        OperatingSystem::Windows => aot_os::WINDOWS,
        OperatingSystem::IOS(_) => aot_os::IOS,
        other => {
            return Err(format!(
                "unsupported AOT target OS `{other:?}` in `{triple}` (supported: linux, macos, windows, android, ios)"
            ))
        }
    };

    Ok((triple, arch_id, os_id))
}

/// Sanitize a package or module name into an ASCII C identifier slug (`[A-Za-z0-9_]`).
pub fn sanitize_symbol_slug(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().max(3));
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push_str("pkg");
    }
    out
}

struct EmittedFunc {
    name_data: DataId,
    name_len: usize,
    local_fn_idx: u32,
    max_reg: u32,
    param_count: u32,
    flags: u32,
    gc_root_mask: [u64; 2],
    func_id: FuncId,
    resume: Option<(FuncId, DataId, usize)>,
}

/// Compile `units` into a standalone zero-undefined-external-symbol relocatable `.o` / `.obj`.
///
/// # Safety
/// Every `unit.ir_ptr` in `units` must point to a valid [`IrFunction`] for the duration of this call,
/// and non-null lookup pointers inside `layout` must point to valid static tag tables.
pub unsafe fn compile_object_bytes(
    target_spec: &str,
    pkg_name: &str,
    pkg_symbol_slug: &str,
    export_generic_symbol: bool,
    pkg_hash: &[u8; 16],
    layout: &VmLayout,
    units: &[AbiAotCompileUnit],
) -> Result<Vec<u8>, String> {
    let (triple, arch_id, os_id) = resolve_target(target_spec)?;

    let mut flag_builder = cranelift_codegen::settings::builder();
    flag_builder
        .set("enable_verifier", "true")
        .map_err(|e| format!("cranelift enable_verifier: {e}"))?;
    flag_builder
        .set("opt_level", "speed")
        .map_err(|e| format!("cranelift opt_level: {e}"))?;
    let is_pic = if triple.binary_format == BinaryFormat::Coff {
        "false"
    } else {
        "true"
    };
    flag_builder
        .set("is_pic", is_pic)
        .map_err(|e| format!("cranelift is_pic: {e}"))?;

    let mut isa_builder = cranelift_codegen::isa::lookup(triple.clone())
        .map_err(|e| format!("cranelift ISA lookup for `{triple}`: {e}"))?;
    if triple.architecture == Architecture::X86_64 {
        for feat in ["has_ssse3", "has_sse41", "has_sse42", "has_popcnt"] {
            isa_builder
                .enable(feat)
                .map_err(|e| format!("cranelift ISA feature `{feat}` for `{triple}`: {e}"))?;
        }
    }
    let isa = isa_builder
        .finish(cranelift_codegen::settings::Flags::new(flag_builder))
        .map_err(|e| format!("cranelift ISA finish for `{triple}`: {e}"))?;

    if isa.pointer_bytes() != 8 {
        return Err(format!(
            "unsupported AOT target pointer width {} bytes for `{triple}` (64-bit required)",
            isa.pointer_bytes()
        ));
    }

    let obj_name = if pkg_name.is_empty() { "z42_aot" } else { pkg_name };
    let obj_builder = ObjectBuilder::new(
        isa,
        obj_name.as_bytes().to_vec(),
        cranelift_module::default_libcall_names(),
    )
    .map_err(|e| format!("ObjectBuilder::new: {e}"))?;
    let mut obj_mod = ObjectModule::new(obj_builder);

    let mut codegen_ctx = Context::new();
    let mut fb_ctx = FunctionBuilderContext::new();
    let mut ic_arena = IcArena::default();

    let (helper_ids, helpers_data_id) =
        declare_aot_trampolines(&mut obj_mod, &mut codegen_ctx, &mut fb_ctx)?;
    let mut rodata_pool = unsafe { AotRodataPool::new(&mut obj_mod, layout)? };

    let helpers_state_data_id = obj_mod
        .declare_data("__z42_aot_helpers_state", Linkage::Local, true, false)
        .map_err(|e| format!("declare __z42_aot_helpers_state: {e}"))?;
    {
        let mut desc = DataDescription::new();
        desc.define_zeroinit(4);
        desc.set_align(4);
        obj_mod
            .define_data(helpers_state_data_id, &desc)
            .map_err(|e| format!("define __z42_aot_helpers_state: {e}"))?;
    }

    let ptr = obj_mod.target_config().pointer_type();
    let mut normal_sig = obj_mod.make_signature();
    normal_sig.params.push(AbiParam::new(ptr));
    normal_sig.params.push(AbiParam::new(ptr));
    normal_sig.returns.push(AbiParam::new(types::I8));

    let mut resume_sig = obj_mod.make_signature();
    resume_sig.params.push(AbiParam::new(ptr));
    resume_sig.params.push(AbiParam::new(ptr));
    resume_sig.params.push(AbiParam::new(types::I32));
    resume_sig.returns.push(AbiParam::new(types::I8));

    let mut emitted = Vec::with_capacity(units.len());

    for (idx, unit) in units.iter().enumerate() {
        if unit.ir_ptr.is_null() {
            return Err(format!("AOT compile unit {idx} has null ir_ptr"));
        }
        let ir = unsafe { &*unit.ir_ptr.cast::<IrFunction>() };
        let fn_name = unsafe { ir.name.as_str() };

        let (_, gc_root_mask) = translate::translate_function(
            &mut obj_mod,
            &mut codegen_ctx,
            &mut fb_ctx,
            &helper_ids,
            layout,
            &mut ic_arena,
            Some(&mut rodata_pool),
            ir,
            EntryMode::Normal,
            false,
        )?;
        let sym_name = format!("__z42_aot_fn_{idx}");
        let func_id = obj_mod
            .declare_function(&sym_name, Linkage::Local, &normal_sig)
            .map_err(|e| format!("declare {sym_name} (`{fn_name}`): {e}"))?;
        obj_mod
            .define_function(func_id, &mut codegen_ctx)
            .map_err(|e| format!("define {sym_name} (`{fn_name}`): {e:?}"))?;
        obj_mod.clear_context(&mut codegen_ctx);

        let resume = if unit.is_async != 0 {
            match translate::translate_function(
                &mut obj_mod,
                &mut codegen_ctx,
                &mut fb_ctx,
                &helper_ids,
                layout,
                &mut ic_arena,
                Some(&mut rodata_pool),
                ir,
                EntryMode::AsyncResume,
                false,
            ) {
                Ok((sites, _)) if !sites.is_empty() => {
                    let resume_sym = format!("__z42_aot_fn_{idx}_resume");
                    let resume_func_id = obj_mod
                        .declare_function(&resume_sym, Linkage::Local, &resume_sig)
                        .map_err(|e| format!("declare {resume_sym}: {e}"))?;
                    obj_mod
                        .define_function(resume_func_id, &mut codegen_ctx)
                        .map_err(|e| format!("define {resume_sym}: {e}"))?;
                    obj_mod.clear_context(&mut codegen_ctx);

                    let mut sites_raw = Vec::with_capacity(sites.len() * 8);
                    for (blk, ins) in &sites {
                        sites_raw.extend_from_slice(&blk.to_le_bytes());
                        sites_raw.extend_from_slice(&ins.to_le_bytes());
                    }
                    let sites_sym = format!("__z42_aot_sites_{idx}");
                    let sites_data_id = obj_mod
                        .declare_data(&sites_sym, Linkage::Local, false, false)
                        .map_err(|e| format!("declare {sites_sym}: {e}"))?;
                    let mut sdesc = DataDescription::new();
                    sdesc.define(sites_raw.into_boxed_slice());
                    sdesc.set_align(4);
                    obj_mod
                        .define_data(sites_data_id, &sdesc)
                        .map_err(|e| format!("define {sites_sym}: {e}"))?;
                    Some((resume_func_id, sites_data_id, sites.len()))
                }
                _ => {
                    obj_mod.clear_context(&mut codegen_ctx);
                    None
                }
            }
        } else {
            None
        };

        let name_data = rodata_pool.intern_bytes_data(&mut obj_mod, fn_name.as_bytes())?;
        let mut flags = 0u32;
        if (ir.method_flags & IR_METHOD_FLAG_SRET) != 0 {
            flags |= Z42_AOT_FUNC_FLAG_SRET;
        }
        if (ir.method_flags & IR_METHOD_FLAG_VCALL_FORWARD) != 0 {
            flags |= Z42_AOT_FUNC_FLAG_CORE_VCALL;
        }
        if z42_rs::engine::native::ref_args::ir_has_async_builtin(ir) {
            flags |= Z42_AOT_FUNC_FLAG_HAS_ASYNC_BUILTIN;
        }

        emitted.push(EmittedFunc {
            name_data,
            name_len: fn_name.len(),
            local_fn_idx: unit.local_fn_idx,
            max_reg: ir.max_reg,
            param_count: ir.param_count,
            flags,
            gc_root_mask,
            func_id,
            resume,
        });
    }

    let pkg_name_data = rodata_pool.intern_bytes_data(&mut obj_mod, pkg_name.as_bytes())?;

    let funcs_table_data = if emitted.is_empty() {
        None
    } else {
        let data_id = obj_mod
            .declare_data("__z42_aot_funcs", Linkage::Local, true, false)
            .map_err(|e| format!("declare __z42_aot_funcs: {e}"))?;
        let mut desc = DataDescription::new();
        let entry_stride = 80usize;
        let mut buf = vec![0u8; emitted.len() * entry_stride];
        let mut relocs_fn = Vec::with_capacity(emitted.len() * 2);
        let mut relocs_data = Vec::with_capacity(emitted.len() * 2);

        for (i, ef) in emitted.iter().enumerate() {
            let base = i * entry_stride;
            buf[base + 8..base + 16].copy_from_slice(&(ef.name_len as u64).to_le_bytes());
            buf[base + 16..base + 20].copy_from_slice(&ef.local_fn_idx.to_le_bytes());
            buf[base + 20..base + 24].copy_from_slice(&ef.max_reg.to_le_bytes());
            buf[base + 24..base + 28].copy_from_slice(&ef.param_count.to_le_bytes());
            buf[base + 28..base + 32].copy_from_slice(&ef.flags.to_le_bytes());
            buf[base + 32..base + 40].copy_from_slice(&ef.gc_root_mask[0].to_le_bytes());
            buf[base + 40..base + 48].copy_from_slice(&ef.gc_root_mask[1].to_le_bytes());

            let name_gv = obj_mod.declare_data_in_data(ef.name_data, &mut desc);
            relocs_data.push(((base) as u32, name_gv));

            let code_fref = obj_mod.declare_func_in_data(ef.func_id, &mut desc);
            relocs_fn.push(((base + 48) as u32, code_fref));

            if let Some((res_fid, sites_did, sites_len)) = ef.resume {
                buf[base + 72..base + 80].copy_from_slice(&(sites_len as u64).to_le_bytes());
                let res_fref = obj_mod.declare_func_in_data(res_fid, &mut desc);
                relocs_fn.push(((base + 56) as u32, res_fref));
                let sites_gv = obj_mod.declare_data_in_data(sites_did, &mut desc);
                relocs_data.push(((base + 64) as u32, sites_gv));
            }
        }

        desc.define(buf.into_boxed_slice());
        desc.set_align(8);
        for (off, gv) in relocs_data {
            desc.write_data_addr(off, gv, 0);
        }
        for (off, fref) in relocs_fn {
            desc.write_function_addr(off, fref);
        }
        obj_mod
            .define_data(data_id, &desc)
            .map_err(|e| format!("define __z42_aot_funcs: {e}"))?;
        Some(data_id)
    };

    let slug = sanitize_symbol_slug(if pkg_symbol_slug.is_empty() {
        pkg_name
    } else {
        pkg_symbol_slug
    });
    let slug_sym = format!("z42_aot_image_{slug}_v1");

    let mut export_syms = Vec::with_capacity(2);
    export_syms.push(slug_sym);
    if export_generic_symbol {
        export_syms.push("z42_aot_image_v1".to_owned());
    }

    for sym in export_syms {
        let img_id = obj_mod
            .declare_data(&sym, Linkage::Export, true, false)
            .map_err(|e| format!("declare {sym}: {e}"))?;
        let mut desc = DataDescription::new();
        let mut buf = vec![0u8; 104];
        buf[0..4].copy_from_slice(&Z42_AOT_IMAGE_MAGIC);
        buf[4..8].copy_from_slice(&Z42_AOT_IMAGE_ABI_VERSION.to_le_bytes());
        buf[8..12].copy_from_slice(&VM_LAYOUT_VERSION.to_le_bytes());
        buf[12..16].copy_from_slice(&arch_id.to_le_bytes());
        buf[16..20].copy_from_slice(&os_id.to_le_bytes());
        buf[20..24].copy_from_slice(&0u32.to_le_bytes());
        buf[24..40].copy_from_slice(pkg_hash);
        buf[48..56].copy_from_slice(&(pkg_name.len() as u64).to_le_bytes());
        buf[64..72].copy_from_slice(&(emitted.len() as u64).to_le_bytes());
        buf[80..88].copy_from_slice(&(HELPER_COUNT as u64).to_le_bytes());

        let pkg_name_gv = obj_mod.declare_data_in_data(pkg_name_data, &mut desc);
        let funcs_gv = funcs_table_data.map(|id| obj_mod.declare_data_in_data(id, &mut desc));
        let helpers_gv = obj_mod.declare_data_in_data(helpers_data_id, &mut desc);
        let satb_gv =
            obj_mod.declare_data_in_data(rodata_pool.satb_marking_slot_data, &mut desc);
        let state_gv = obj_mod.declare_data_in_data(helpers_state_data_id, &mut desc);

        desc.define(buf.into_boxed_slice());
        desc.set_align(8);
        desc.write_data_addr(40, pkg_name_gv, 0);
        if let Some(fgv) = funcs_gv {
            desc.write_data_addr(56, fgv, 0);
        }
        desc.write_data_addr(72, helpers_gv, 0);
        desc.write_data_addr(88, satb_gv, 0);
        desc.write_data_addr(96, state_gv, 0);

        obj_mod
            .define_data(img_id, &desc)
            .map_err(|e| format!("define {sym}: {e}"))?;
    }

    let product = obj_mod.finish();
    product
        .emit()
        .map_err(|e| format!("emit AOT object file for `{triple}`: {e}"))
}

#[cfg(test)]
#[path = "aot_compiler_tests.rs"]
mod tests;
