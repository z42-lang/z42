//! `AotRuntime` — per-VM Ahead-of-Time execution engine state, strict image
//! validation, one-time atomic helper/SATB binding, and native frame dispatch.

use core::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::OnceLock;

use z42_abi::component::{
    aot_arch, aot_os, AbiAotBoundFunc, AotErrorFn, ComponentStatus, ServiceLocator,
    Z42AotImageDescriptor, Z42_AOT_FUNC_FLAG_CORE_VCALL, Z42_AOT_FUNC_FLAG_HAS_ASYNC_BUILTIN,
    Z42_AOT_FUNC_FLAG_SRET, Z42_AOT_IMAGE_ABI_VERSION, Z42_AOT_IMAGE_MAGIC,
};
use z42_abi::types::{
    AbiCallArgs, AbiCallArgsKind, AbiExecOutcome, AbiOpaqueSpan, AbiOsrState, AbiStr,
    AbiTierTargetKind, AbiTryStatus, AbiValue, FuncHandle, ModuleHandle, ThreadHandle, VmHandle,
};
use z42_rs::engine::native::engine::NativeEngineRuntime;
use z42_rs::engine::native::frame::{
    call_entry, enter_compiled_resume, FnCodeSlot, FnEntry, JitFrame, ResumeEntry,
};
use z42_rs::engine::native::helpers::{helper_table, HELPER_COUNT};
use z42_rs::engine::native::services::ServiceBundle;
use z42_rs::engine::layout::VM_LAYOUT_VERSION;
use z42_rs::engine::seg_table::SparseSegTable;
use z42_rs::engine::services::{AbiCallForwardReq, AbiJitFuncInfo};

static VM_AOT_ENGINE_OFFSET: AtomicIsize = AtomicIsize::new(-1);

/// Query Core domain execution services and bind `VM_AOT_ENGINE_OFFSET` on `create_vm`.
///
/// # Safety
/// `locator` and `vm` must be valid pointers supplied by Core's `create_vm`.
pub(crate) unsafe fn query_aot_services(
    locator: &ServiceLocator,
    vm: VmHandle,
) -> Result<ServiceBundle, ComponentStatus> {
    unsafe {
        ServiceBundle::query_with_slot(locator, vm, &VM_AOT_ENGINE_OFFSET, |l| {
            l.vm_aot_engine_offset
        })
    }
}

/// Load `&AotRuntime` directly from `VmContext` (`ThreadHandle`) in O(1) with zero FFI calls.
///
/// # Safety
/// `ctx` must be a live `VmContext` on a VM where `z42-aot` has registered its engine pointer.
#[inline(always)]
pub(crate) unsafe fn aot_rt<'a>(ctx: ThreadHandle) -> &'a AotRuntime {
    let off = VM_AOT_ENGINE_OFFSET.load(Ordering::Relaxed);
    debug_assert!(off >= 0, "VM_AOT_ENGINE_OFFSET not initialized");
    let ptr = unsafe { *ctx.cast::<u8>().add(off as usize).cast::<*const AotRuntime>() };
    debug_assert!(!ptr.is_null(), "VmContext::aot_engine is null inside AOT helper");
    unsafe { &*ptr }
}

#[derive(Default)]
struct AotSlot {
    entry: OnceLock<FnEntry>,
    resume_entry: OnceLock<ResumeEntry>,
}

pub(crate) struct AotRuntime {
    pub(crate) services: ServiceBundle,
    pub(crate) module: ModuleHandle,
    slots: SparseSegTable<AotSlot>,
}

unsafe impl Send for AotRuntime {}
unsafe impl Sync for AotRuntime {}

impl NativeEngineRuntime for AotRuntime {
    const IS_AOT: bool = true;

    #[inline(always)]
    unsafe fn from_thread<'a>(ctx: ThreadHandle) -> &'a Self {
        unsafe { aot_rt(ctx) }
    }

    #[inline(always)]
    fn services(&self) -> &ServiceBundle {
        &self.services
    }

    #[inline(always)]
    fn module(&self) -> ModuleHandle {
        self.module
    }

    #[inline]
    fn fn_of(&self, ctx: ThreadHandle, id: usize) -> Option<FuncHandle> {
        AotRuntime::fn_of(self, ctx, id)
    }

    #[inline]
    fn peek_fn_by_id(&self, id: usize) -> Option<&FnEntry> {
        AotRuntime::peek_fn_by_id(self, id)
    }

    #[inline]
    fn resolve_fn_by_id(&self, _ctx: ThreadHandle, id: usize) -> Option<&FnEntry> {
        AotRuntime::peek_fn_by_id(self, id)
    }

    #[inline]
    fn resolve_fn_by_id_tiered(&self, _ctx: ThreadHandle, id: usize) -> Option<&FnEntry> {
        AotRuntime::peek_fn_by_id(self, id)
    }
}

pub(crate) const fn host_arch_id() -> u32 {
    if cfg!(target_arch = "x86_64") {
        aot_arch::X86_64
    } else if cfg!(target_arch = "aarch64") {
        aot_arch::AARCH64
    } else {
        0
    }
}

pub(crate) const fn host_os_id() -> u32 {
    if cfg!(target_os = "android") {
        aot_os::ANDROID
    } else if cfg!(target_os = "linux") {
        aot_os::LINUX
    } else if cfg!(target_os = "macos") {
        aot_os::MACOS
    } else if cfg!(target_os = "windows") {
        aot_os::WINDOWS
    } else if cfg!(target_os = "ios") {
        aot_os::IOS
    } else {
        0
    }
}

fn hex_16(bytes: &[u8; 16]) -> String {
    let mut s = String::with_capacity(32);
    for b in bytes {
        use core::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Strictly validate an AOT image descriptor before executing or binding any pointer inside it.
pub(crate) fn validate_descriptor(
    desc: &Z42AotImageDescriptor,
    expected_pkg_hash: &[u8; 16],
    expected_arch: u32,
    expected_os: u32,
) -> Result<(), (ComponentStatus, String)> {
    if desc.magic != Z42_AOT_IMAGE_MAGIC {
        return Err((
            ComponentStatus::ERROR,
            format!(
                "AOT image magic mismatch: expected {:?}, got {:?}",
                Z42_AOT_IMAGE_MAGIC, desc.magic
            ),
        ));
    }
    if desc.abi_version != Z42_AOT_IMAGE_ABI_VERSION {
        return Err((
            ComponentStatus::ERROR,
            format!(
                "AOT image ABI version mismatch: runtime expects {}, image has {}",
                Z42_AOT_IMAGE_ABI_VERSION, desc.abi_version
            ),
        ));
    }
    if desc.vm_layout_version != VM_LAYOUT_VERSION {
        return Err((
            ComponentStatus::ERROR,
            format!(
                "AOT image VmLayout version mismatch: runtime expects {}, image has {} (recompile AOT image)",
                VM_LAYOUT_VERSION, desc.vm_layout_version
            ),
        ));
    }
    if expected_arch == 0 || desc.arch_id != expected_arch {
        return Err((
            ComponentStatus::ERROR,
            format!(
                "AOT image architecture mismatch: host arch_id={}, image arch_id={}",
                expected_arch, desc.arch_id
            ),
        ));
    }
    if expected_os == 0 || desc.os_id != expected_os {
        return Err((
            ComponentStatus::ERROR,
            format!(
                "AOT image OS mismatch: host os_id={}, image os_id={}",
                expected_os, desc.os_id
            ),
        ));
    }
    if &desc.pkg_hash != expected_pkg_hash {
        return Err((
            ComponentStatus::ERROR,
            format!(
                "AOT image package content hash mismatch: package BLAKE3-128 is {}, AOT image was built for {} (recompile AOT image)",
                hex_16(expected_pkg_hash),
                hex_16(&desc.pkg_hash)
            ),
        ));
    }
    if desc.helpers_len != HELPER_COUNT {
        return Err((
            ComponentStatus::ERROR,
            format!(
                "AOT image helper table length mismatch: runtime expects {}, image has {}",
                HELPER_COUNT, desc.helpers_len
            ),
        ));
    }
    if desc.helpers_ptr.is_null()
        || desc.satb_marking_ptr_slot.is_null()
        || desc.helpers_state_ptr.is_null()
        || (desc.funcs_len > 0 && desc.funcs_ptr.is_null())
    {
        return Err((
            ComponentStatus::INVALID_ARGUMENT,
            "AOT image descriptor contains null internal table pointer".to_owned(),
        ));
    }
    Ok(())
}

impl AotRuntime {
    pub(crate) fn new(services: ServiceBundle, module: ModuleHandle) -> Self {
        Self {
            services,
            module,
            slots: SparseSegTable::new(),
        }
    }

    #[inline]
    pub(crate) fn fn_of(&self, ctx: ThreadHandle, id: usize) -> Option<FuncHandle> {
        let id_u32 = u32::try_from(id).ok()?;
        let mut func: FuncHandle = core::ptr::null();
        let st = unsafe { (self.services.dispatch.fn_by_id)(ctx, self.module, id_u32, &mut func) };
        (st == ComponentStatus::OK && !func.is_null()).then_some(func)
    }

    #[inline]
    pub(crate) fn id_of_func(&self, ctx: ThreadHandle, func: FuncHandle) -> Option<usize> {
        let mut id = self.services.layout.unresolved_token;
        let st =
            unsafe { (self.services.dispatch.fn_id_of_func)(ctx, self.module, func, &mut id) };
        (st == ComponentStatus::OK && id != self.services.layout.unresolved_token)
            .then_some(id as usize)
    }

    #[inline]
    pub(crate) fn peek_fn_by_id(&self, id: usize) -> Option<&FnEntry> {
        self.slots.get(id)?.entry.get()
    }

    /// Atomically populate the image's `__z42_aot_helpers` and `__z42_aot_satb_marking_ptr`
    /// globals once per process load. Safe under concurrent multi-VM attachment.
    unsafe fn bind_image_globals_once(&self, desc: &Z42AotImageDescriptor) {
        let state = unsafe { AtomicU32::from_ptr(desc.helpers_state_ptr) };
        if state.load(Ordering::Acquire) == 2 {
            return;
        }
        if state
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let table = helper_table::<AotRuntime>(&self.services);
            unsafe {
                core::ptr::copy_nonoverlapping(table.as_ptr(), desc.helpers_ptr, HELPER_COUNT);
                *desc.satb_marking_ptr_slot =
                    self.services.layout.satb_marking_heaps_addr as *const c_void;
            }
            state.store(2, Ordering::Release);
        } else {
            while state.load(Ordering::Acquire) != 2 {
                core::hint::spin_loop();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn attach_image(
        &self,
        thread: ThreadHandle,
        expected_pkg_hash: &[u8; 16],
        desc: &Z42AotImageDescriptor,
        bound_funcs: &[AbiAotBoundFunc],
        err_cb: AotErrorFn,
        err_ctx: *mut c_void,
    ) -> ComponentStatus {
        if let Err((status, msg)) =
            validate_descriptor(desc, expected_pkg_hash, host_arch_id(), host_os_id())
        {
            unsafe { err_cb(err_ctx, msg.as_ptr(), msg.len()) };
            return status;
        }

        unsafe { self.bind_image_globals_once(desc) };

        let funcs_slice = if desc.funcs_len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(desc.funcs_ptr, desc.funcs_len) }
        };

        for bf in bound_funcs {
            let idx = bf.entry_index as usize;
            let Some(fe) = funcs_slice.get(idx) else {
                let msg = format!(
                    "AOT bound function index {} out of range (funcs_len={})",
                    idx, desc.funcs_len
                );
                unsafe { err_cb(err_ctx, msg.as_ptr(), msg.len()) };
                return ComponentStatus::INVALID_ARGUMENT;
            };
            if bf.func.is_null() || fe.code_ptr.is_null() {
                let msg = "AOT bound function has null FuncHandle or code_ptr";
                unsafe { err_cb(err_ctx, msg.as_ptr(), msg.len()) };
                return ComponentStatus::INVALID_ARGUMENT;
            }
            let Some(slot) = self.slots.get_or_init(bf.fn_id as usize) else {
                let msg = format!("AOT FnId {} exceeds SparseSegTable capacity", bf.fn_id);
                unsafe { err_cb(err_ctx, msg.as_ptr(), msg.len()) };
                return ComponentStatus::ERROR;
            };

            let mut forward = None;
            let mut has_direct_field_reader = false;
            let mut ready_ptr = bf.call_init_ready_ptr.cast::<AtomicU32>();
            let mut epoch_ptr = bf.barrier_epoch_ptr.cast::<AtomicU32>();
            if !thread.is_null() && (ready_ptr.is_null() || epoch_ptr.is_null()) {
                let mut info = AbiJitFuncInfo {
                    max_reg: 0,
                    param_count: 0,
                    forward_token: self.services.layout.unresolved_token,
                    has_direct_field_reader: 0,
                    _pad: [0; 3],
                    call_init_ready_ptr: core::ptr::null(),
                    barrier_epoch_ptr: core::ptr::null(),
                };
                if unsafe {
                    (self.services.dispatch.prepare_jit_unit)(thread, self.module, bf.func, &mut info)
                } == ComponentStatus::OK
                {
                    if info.forward_token != self.services.layout.unresolved_token {
                        forward = Some(info.forward_token);
                    }
                    has_direct_field_reader = info.has_direct_field_reader != 0;
                    if !info.call_init_ready_ptr.is_null() {
                        ready_ptr = info.call_init_ready_ptr.cast::<AtomicU32>();
                    }
                    if !info.barrier_epoch_ptr.is_null() {
                        epoch_ptr = info.barrier_epoch_ptr.cast::<AtomicU32>();
                    }
                }
            }

            unsafe {
                (self.services.frame.set_jit_gc_root_mask)(
                    bf.func,
                    fe.gc_root_mask_lo,
                    fe.gc_root_mask_hi,
                );
            }

            let core_vcall = (fe.flags & Z42_AOT_FUNC_FLAG_CORE_VCALL) != 0
                || forward.is_some()
                || has_direct_field_reader;
            let has_async_builtin = (fe.flags & Z42_AOT_FUNC_FLAG_HAS_ASYNC_BUILTIN) != 0;
            let entry = FnEntry {
                code: FnCodeSlot::new(fe.code_ptr, 2),
                fn_id: bf.fn_id,
                max_reg: fe.max_reg as usize,
                param_count: fe.param_count as usize,
                func: bf.func,
                forward,
                has_direct_field_reader,
                scalar_leaf: None,
                field_expr: None,
                guarded_append: None,
                guarded_index_get: None,
                guarded_field_get: None,
                guarded_key_get: None,
                core_vcall,
                has_async_builtin,
                call_init_ready_ptr: ready_ptr,
                barrier_epoch_ptr: epoch_ptr,
            };
            let _ = slot.entry.set(entry);

            if !fe.resume_ptr.is_null() && fe.resume_sites_len > 0 && !fe.resume_sites_ptr.is_null()
            {
                let raw_sites =
                    unsafe { core::slice::from_raw_parts(fe.resume_sites_ptr, fe.resume_sites_len) };
                let sites: Box<[(u32, u32)]> = raw_sites
                    .iter()
                    .map(|s| (s.resume_block, s.resume_instr))
                    .collect::<Vec<_>>()
                    .into_boxed_slice();
                let sret_reg = if (fe.flags & Z42_AOT_FUNC_FLAG_SRET) != 0 {
                    Some(fe.param_count)
                } else {
                    None
                };
                let _ = slot.resume_entry.set(ResumeEntry {
                    ptr: fe.resume_ptr,
                    max_reg: fe.max_reg as usize,
                    func: bf.func,
                    sret_reg,
                    sites,
                });
            }

            if !thread.is_null() {
                unsafe { (self.services.dispatch.notify_compiled)(thread, bf.func) };
            }
        }

        ComponentStatus::OK
    }

    pub(crate) unsafe fn try_invoke_entry(
        &self,
        ctx: ThreadHandle,
        _module: ModuleHandle,
        func: FuncHandle,
        args: &AbiCallArgs,
        out_outcome: &mut AbiExecOutcome,
    ) -> AbiTryStatus {
        let Some(id) = self.id_of_func(ctx, func) else {
            return AbiTryStatus::Fallthrough;
        };
        let Some(entry) = self.peek_fn_by_id(id) else {
            return AbiTryStatus::Fallthrough;
        };
        if entry.has_async_builtin && unsafe { z42_rs::engine::native::ref_args::call_args_has_ref(args) } {
            return AbiTryStatus::Fallthrough;
        }
        let outcome = match unsafe {
            JitFrame::with_prepared(
                || self.services.reg_slab(ctx),
                entry.max_reg,
                args,
                AbiOpaqueSpan::EMPTY,
                |frame| call_entry(self, ctx, entry, frame),
            )
        } {
            Ok(o) => o,
            Err(msg) => {
                unsafe {
                    (self.services.frame.report_internal_error)(ctx, AbiStr::from_str(&msg));
                }
                *out_outcome = AbiExecOutcome::INTERNAL_ERROR;
                return AbiTryStatus::Handled;
            }
        };
        *out_outcome = unsafe { outcome.into_abi_outcome(&self.services, ctx) };
        AbiTryStatus::Handled
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn try_invoke_tiered(
        &self,
        ctx: ThreadHandle,
        target_kind: AbiTierTargetKind,
        site_id: usize,
        func: FuncHandle,
        args: &AbiCallArgs,
        mta: AbiOpaqueSpan,
        out_outcome: &mut AbiExecOutcome,
    ) -> AbiTryStatus {
        let entry = match target_kind {
            AbiTierTargetKind::SiteId => self.peek_fn_by_id(site_id),
            AbiTierTargetKind::ExistingFunc => {
                let Some(id) = self.id_of_func(ctx, func) else {
                    return AbiTryStatus::Fallthrough;
                };
                self.peek_fn_by_id(id)
            }
        };
        let Some(entry) = entry else {
            return AbiTryStatus::Fallthrough;
        };
        if entry.has_async_builtin && unsafe { z42_rs::engine::native::ref_args::call_args_has_ref(args) } {
            return AbiTryStatus::Fallthrough;
        }
        if let Some(fwd_id) = entry.forward {
            if mta.len == 0
                && args.kind == AbiCallArgsKind::Receiver
                && args.indices_len + 1 == entry.param_count
            {
                let mut val = AbiValue::NULL;
                let req = AbiCallForwardReq {
                    wrapper_func: entry.func,
                    forward_token: fwd_id,
                    has_this: 1,
                    _pad: [0; 3],
                    this_val: args.receiver,
                    regs_ptr: args.values_ptr,
                    regs_len: args.values_len,
                    arg_indices_ptr: args.indices_ptr,
                    arg_indices_len: args.indices_len,
                };
                let st = unsafe {
                    (self.services.dispatch.call_forward)(ctx, self.module, &req, &mut val)
                };
                *out_outcome = if st == ComponentStatus::OK {
                    AbiExecOutcome::returned(val)
                } else if st == ComponentStatus::THROWN {
                    let mut exc = AbiValue::NULL;
                    let _ = unsafe { (self.services.frame.take_exception)(ctx, &mut exc) };
                    AbiExecOutcome::thrown(exc)
                } else if st == ComponentStatus::SUSPENDED {
                    AbiExecOutcome::SUSPENDED
                } else {
                    AbiExecOutcome::INTERNAL_ERROR
                };
                return AbiTryStatus::Handled;
            }
        }
        let outcome = match unsafe {
            JitFrame::with_prepared(
                || self.services.reg_slab(ctx),
                entry.max_reg,
                args,
                mta,
                |callee| call_entry(self, ctx, entry, callee),
            )
        } {
            Ok(o) => o,
            Err(msg) => {
                unsafe {
                    (self.services.frame.report_internal_error)(ctx, AbiStr::from_str(&msg));
                }
                *out_outcome = AbiExecOutcome::INTERNAL_ERROR;
                return AbiTryStatus::Handled;
            }
        };
        *out_outcome = unsafe { outcome.into_abi_outcome(&self.services, ctx) };
        AbiTryStatus::Handled
    }

    pub(crate) unsafe fn try_resume_frame(
        &self,
        ctx: ThreadHandle,
        func: FuncHandle,
        resume_block: u32,
        resume_instr: u32,
        state: &AbiOsrState,
        out_outcome: &mut AbiExecOutcome,
    ) -> AbiTryStatus {
        if state.has_ref_writebacks != 0 {
            return AbiTryStatus::Fallthrough;
        }
        let Some(id) = self.id_of_func(ctx, func) else {
            return AbiTryStatus::Fallthrough;
        };
        let Some(entry) = self.slots.get(id).and_then(|s| s.resume_entry.get()) else {
            return AbiTryStatus::Fallthrough;
        };
        let Some(site_idx) = entry.site_index(resume_block, resume_instr) else {
            return AbiTryStatus::Fallthrough;
        };
        let regs_slice = if state.regs_ptr.is_null() || state.regs_len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(state.regs_ptr, state.regs_len) }
        };
        if regs_slice.len() > entry.max_reg + 1 {
            return AbiTryStatus::Fallthrough;
        }
        let outcome = JitFrame::with_values(
            || unsafe { self.services.reg_slab(ctx) },
            entry.max_reg,
            regs_slice,
            state.frame_id,
            state.method_type_args,
            |frame| unsafe { enter_compiled_resume(&self.services, ctx, entry, frame, site_idx) },
        );
        *out_outcome = unsafe { outcome.into_abi_outcome(&self.services, ctx) };
        AbiTryStatus::Handled
    }
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
