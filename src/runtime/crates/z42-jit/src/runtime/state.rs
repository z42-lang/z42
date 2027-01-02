//! `JitRuntime` — per-VM optimizing engine state owned entirely by `z42-jit`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use z42_abi::component::ComponentStatus;
use z42_rs::engine::ir::{IrCompilerConfig, IrFunction};
use z42_rs::engine::services::{AbiJitFuncInfo, AbiLoweredIr};
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiOsrState, AbiStr, AbiTierConfig,
    AbiTierTargetKind, AbiTryStatus, FuncHandle, ModuleHandle, ThreadHandle,
};

use crate::compiler::LazyCompiler;
use z42_rs::engine::native::engine::NativeEngineRuntime;
use z42_rs::engine::native::frame::{
    call_entry, enter_compiled, enter_compiled_resume, FnCodeSlot, FnEntry, JitFrame, ResumeEntry,
};
use z42_rs::engine::native::helpers;
use super::tier2::{Tier2Worker, TIER2_DONE, TIER2_IDLE};
use z42_rs::engine::seg_table::SparseSegTable;
use super::services::ServiceBundle;

const SLOT_UNTRIED: u8 = 0;
const SLOT_REJECTED: u8 = 1;
const DEFAULT_TIER2_MULTIPLIER: u32 = 48;

pub(crate) struct JitSlot {
    pub(super) entry: OnceLock<FnEntry>,
    count: AtomicU32,
    state: AtomicU8,
    pub(super) tier2_hotness: AtomicU32,
    pub(super) tier2_state: AtomicU8,
    resume_entry: OnceLock<ResumeEntry>,
    resume_count: AtomicU32,
    resume_state: AtomicU8,
}

impl Default for JitSlot {
    fn default() -> Self {
        Self {
            entry: OnceLock::new(),
            count: AtomicU32::new(0),
            state: AtomicU8::new(SLOT_UNTRIED),
            tier2_hotness: AtomicU32::new(0),
            tier2_state: AtomicU8::new(TIER2_IDLE),
            resume_entry: OnceLock::new(),
            resume_count: AtomicU32::new(0),
            resume_state: AtomicU8::new(SLOT_UNTRIED),
        }
    }
}

pub(crate) struct JitRuntime {
    pub(crate) services: ServiceBundle,
    pub(crate) module: ModuleHandle,
    pub(super) compiler_cfg: IrCompilerConfig,
    pub(crate) tier0_pool: std::sync::Arc<crate::baseline::Tier0CodePool>,
    baseline_helpers: crate::baseline::BaselineHelpers,
    pub(super) tier2: OnceLock<Option<Tier2Worker>>,
    pub(super) tier2_threshold: AtomicU32,
    pub(super) slots: SparseSegTable<JitSlot>,
    lazy: Mutex<LazyCompiler>,
    pub(crate) jit_threshold: u32,
    eager_tier1: bool,
    pub(crate) interp_tierup: u32,
    osr_entries: Mutex<HashMap<(usize, usize), FnEntry>>,
    pub(crate) osr_threshold: u32,
    #[cfg(feature = "test-hooks")]
    busy_deferrals_enabled: std::sync::atomic::AtomicBool,
    #[cfg(feature = "test-hooks")]
    busy_deferrals_count: std::sync::atomic::AtomicUsize,
}

unsafe impl Send for JitRuntime {}
unsafe impl Sync for JitRuntime {}

impl NativeEngineRuntime for JitRuntime {
    #[inline(always)]
    unsafe fn from_thread<'a>(ctx: ThreadHandle) -> &'a Self {
        unsafe { super::services::jit_rt(ctx) }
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
        JitRuntime::fn_of(self, ctx, id)
    }

    #[inline]
    fn peek_fn_by_id(&self, id: usize) -> Option<&FnEntry> {
        JitRuntime::peek_fn_by_id(self, id)
    }

    #[inline]
    fn resolve_fn_by_id(&self, ctx: ThreadHandle, id: usize) -> Option<&FnEntry> {
        JitRuntime::resolve_fn_by_id(self, ctx, id)
    }

    #[inline]
    fn resolve_fn_by_id_tiered(&self, ctx: ThreadHandle, id: usize) -> Option<&FnEntry> {
        JitRuntime::resolve_fn_by_id_tiered(self, ctx, id)
    }

    #[inline(always)]
    fn on_call_helper() {
        #[cfg(feature = "test-hooks")]
        crate::test_hooks::bump_call_helper();
    }

    #[inline(always)]
    fn on_field_helper() {
        #[cfg(feature = "test-hooks")]
        crate::test_hooks::bump_field_helper();
    }

    #[inline(always)]
    fn on_static_helper() {
        #[cfg(feature = "test-hooks")]
        crate::test_hooks::bump_static_helper();
    }

    #[inline(always)]
    fn on_type_check_helper() {
        #[cfg(feature = "test-hooks")]
        crate::test_hooks::bump_type_check_helper();
    }

    #[inline]
    fn note_tier2_hotness(&self, ctx: ThreadHandle, id: usize, weight: u32) {
        JitRuntime::note_tier2_hotness(self, ctx, id, weight);
    }

    #[inline]
    unsafe fn sample_tier2_at_safepoint(&self, ctx: ThreadHandle) {
        unsafe { JitRuntime::sample_tier2_at_safepoint(self, ctx) };
    }

    #[inline(always)]
    fn enter_tier0_exec(&self) {
        self.tier0_pool.enter_exec_raw();
    }

    #[inline(always)]
    fn exit_tier0_exec(&self) {
        self.tier0_pool.exit_exec_raw();
    }
}

impl Drop for JitRuntime {
    fn drop(&mut self) {
        // Join any background Tier-2 worker thread BEFORE `self.lazy` (`IcArena`) or `self.slots`
        // drop, ensuring no concurrent IC patch or `AbiLoweredIr` read remains in flight.
        if let Some(Some(worker)) = self.tier2.get() {
            worker.shutdown();
        }
    }
}

impl JitRuntime {
    pub(crate) fn new(
        services: ServiceBundle,
        module: ModuleHandle,
        config: AbiTierConfig,
    ) -> Result<Self, String> {
        let symbols = helpers::helper_symbols::<Self>(&services);
        let baseline_helpers = crate::baseline::BaselineHelpers::from_services(&services);
        let compiler_cfg = IrCompilerConfig {
            profile: config.profile,
            debug_promote: config.debug_promote,
            _reserved: [0; 6],
        };
        let compiler = LazyCompiler::setup(services.layout, &symbols, compiler_cfg)?;
        let eager_tier1 = config.threshold == 0;
        let jit_threshold = config.threshold.max(1);
        let tier2_threshold = jit_threshold.saturating_mul(DEFAULT_TIER2_MULTIPLIER);
        Ok(Self {
            services,
            module,
            compiler_cfg,
            tier0_pool: std::sync::Arc::new(crate::baseline::Tier0CodePool::new()),
            baseline_helpers,
            tier2: OnceLock::new(),
            tier2_threshold: AtomicU32::new(tier2_threshold),
            slots: SparseSegTable::new(),
            lazy: Mutex::new(compiler),
            jit_threshold,
            eager_tier1,
            interp_tierup: config.interp_tierup,
            osr_entries: Mutex::new(HashMap::new()),
            osr_threshold: config.osr_threshold.max(1),
            #[cfg(feature = "test-hooks")]
            busy_deferrals_enabled: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "test-hooks")]
            busy_deferrals_count: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    #[inline(always)]
    pub(crate) fn enter_tier0_exec(&self) -> crate::baseline::Tier0ExecGuard<'_> {
        self.tier0_pool.enter_exec()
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
    pub(crate) fn resolve_fn_by_id(&self, ctx: ThreadHandle, id: usize) -> Option<&FnEntry> {
        self.resolve_fn_by_id_thr(ctx, id, 0)
    }

    #[inline]
    pub(crate) fn resolve_fn_by_id_tiered(&self, ctx: ThreadHandle, id: usize) -> Option<&FnEntry> {
        self.resolve_fn_by_id_thr(ctx, id, self.jit_threshold)
    }

    #[inline]
    pub(crate) fn resolve_fn_by_id_thr(
        &self,
        ctx: ThreadHandle,
        id: usize,
        thr: u32,
    ) -> Option<&FnEntry> {
        if let Some(e) = self.slots.get(id).and_then(|s| s.entry.get()) {
            return Some(e);
        }
        self.resolve_slot_slow(ctx, id, thr)
    }

    #[inline]
    pub(crate) fn peek_fn_by_id(&self, id: usize) -> Option<&FnEntry> {
        self.slots.get(id)?.entry.get()
    }

    fn lock_compiler(&self) -> MutexGuard<'_, LazyCompiler> {
        match self.lazy.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn lock_osr(&self) -> MutexGuard<'_, HashMap<(usize, usize), FnEntry>> {
        match self.osr_entries.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    #[inline(never)]
    fn resolve_slot_slow(&self, ctx: ThreadHandle, id: usize, thr: u32) -> Option<&FnEntry> {
        let func = self.fn_of(ctx, id)?;
        let slot = self.slots.get_or_init(id)?;
        if let Some(e) = slot.entry.get() {
            return Some(e);
        }
        if slot.state.load(Ordering::Relaxed) == SLOT_REJECTED {
            return None;
        }
        if thr > 0 {
            let n = slot.count.fetch_add(1, Ordering::Relaxed) + 1;
            if n < thr {
                return None;
            }
        }

        #[cfg(feature = "test-hooks")]
        let preparing = std::time::Instant::now();

        // Prepare outside the compiler lock: token resolution may load packages.
        let mut info = empty_func_info(self.services.layout.unresolved_token);
        let prep_st = unsafe {
            (self.services.dispatch.prepare_jit_unit)(ctx, self.module, func, &mut info)
        };
        if prep_st != ComponentStatus::OK {
            slot.state.store(SLOT_REJECTED, Ordering::Relaxed);
            return None;
        }

        // Fast path: single-pass Tier 0 baseline JIT for tiered compilation (`thr > 0`).
        // Eligible functions compile directly into reclaimable Tier 0 slabs without acquiring
        // Cranelift's lock, and upgrade to Tier 2 (`opt_level = "speed"`) on hotness,
        // reclaiming Tier 0 slab memory upon upgrade. Explicit eager compiles (`thr == 0`)
        // continue directly to Cranelift Tier 1.
        #[cfg(feature = "test-hooks")]
        let allow_tier0 =
            thr > 0 && !self.eager_tier1 && !self.busy_deferrals_enabled.load(Ordering::Relaxed);
        #[cfg(not(feature = "test-hooks"))]
        let allow_tier0 = thr > 0 && !self.eager_tier1;
        if allow_tier0 {
            #[cfg(feature = "test-hooks")]
            let t0_start = std::time::Instant::now();
            if let Some(entry) = self.try_compile_tier0(ctx, id, func, &info) {
                let compiled_fresh = match slot.entry.set(entry) {
                    Ok(()) => true,
                    Err(dup) => {
                        if let Some(slab_id) = dup.code.take_tier0_slab_id() {
                            self.tier0_pool
                                .release(crate::baseline::Tier0CodeHandle::from_slab_id(slab_id));
                        }
                        false
                    }
                };
                if compiled_fresh {
                    unsafe { (self.services.dispatch.notify_compiled)(ctx, func) };
                }
                #[cfg(feature = "test-hooks")]
                crate::test_hooks::record_first_touch(crate::test_hooks::FirstTouch {
                    prepare: t0_start.duration_since(preparing),
                    wait: std::time::Duration::ZERO,
                    compile: compiled_fresh.then(|| t0_start.elapsed()),
                });
                return slot.entry.get();
            }
        }

        #[cfg(feature = "test-hooks")]
        let waiting = std::time::Instant::now();

        // Lock without parking: callers (e.g. jit_obj_new) may hold unrooted local refs.
        // For tiered calls (`thr > 0`), defer back to the interpreter when another thread
        // currently holds the compiler lock rather than blocking without a GC safepoint.
        let mut guard = if thr > 0 {
            #[cfg(feature = "test-hooks")]
            let allow_defer = self.busy_deferrals_enabled.load(Ordering::Relaxed);
            #[cfg(not(feature = "test-hooks"))]
            let allow_defer = true;
            if allow_defer {
                match self.lazy.try_lock() {
                    Ok(g) => g,
                    Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
                    Err(std::sync::TryLockError::WouldBlock) => {
                        #[cfg(feature = "test-hooks")]
                        self.busy_deferrals_count.fetch_add(1, Ordering::Relaxed);
                        return slot.entry.get();
                    }
                }
            } else {
                self.lock_compiler()
            }
        } else {
            self.lock_compiler()
        };

        #[cfg(feature = "test-hooks")]
        let mut sample = crate::test_hooks::FirstTouch {
            prepare: waiting.duration_since(preparing),
            wait: waiting.elapsed(),
            compile: None,
        };

        let mut compiled_fresh = false;
        if slot.entry.get().is_none() {
            if slot.state.load(Ordering::Relaxed) == SLOT_REJECTED {
                return None;
            }
            let t0 = std::time::Instant::now();
            match compile_under_lock(&self.services, self.module, ctx, func, &mut guard, None) {
                Ok((
                    code_ptr,
                    core_vcall,
                    has_async_builtin,
                    scalar_leaf,
                    field_expr,
                    guarded_append,
                    guarded_index_get,
                    guarded_field_get,
                    guarded_key_get,
                )) => {
                    let forward = (info.forward_token != self.services.layout.unresolved_token)
                        .then_some(info.forward_token);
                    let initial_tier = if forward.is_some() { 2 } else { 1 };
                    let entry = FnEntry {
                        code: FnCodeSlot::new(code_ptr, initial_tier),
                        fn_id: u32::try_from(id).unwrap_or(u32::MAX),
                        max_reg: info.max_reg as usize,
                        param_count: info.param_count as usize,
                        func,
                        forward,
                        has_direct_field_reader: info.has_direct_field_reader != 0,
                        scalar_leaf,
                        field_expr,
                        guarded_append,
                        guarded_index_get,
                        guarded_field_get,
                        guarded_key_get,
                        core_vcall: core_vcall || forward.is_some() || info.has_direct_field_reader != 0,
                        has_async_builtin,
                        call_init_ready_ptr: info.call_init_ready_ptr.cast::<AtomicU32>(),
                        barrier_epoch_ptr: info.barrier_epoch_ptr.cast::<AtomicU32>(),
                    };
                    if initial_tier >= 2 {
                        slot.tier2_state.store(TIER2_DONE, Ordering::Relaxed);
                    }
                    let _ = slot.entry.set(entry);
                    compiled_fresh = true;
                    #[cfg(feature = "test-hooks")]
                    {
                        sample.compile = Some(t0.elapsed());
                    }
                    unsafe {
                        (self.services.frame.record_compile_stats)(
                            ctx,
                            1,
                            t0.elapsed().as_micros() as u64,
                        );
                    }
                }
                Err(_) => {
                    slot.state.store(SLOT_REJECTED, Ordering::Relaxed);
                    return None;
                }
            }
        }
        drop(guard);
        if compiled_fresh {
            unsafe { (self.services.dispatch.notify_compiled)(ctx, func) };
        }
        #[cfg(feature = "test-hooks")]
        crate::test_hooks::record_first_touch(sample);
        slot.entry.get()
    }

    pub(crate) fn resolve_osr_entry(&self, ctx: ThreadHandle, id: usize, k: usize) -> Option<FnEntry> {
        let cached = |map: &HashMap<(usize, usize), FnEntry>| {
            map.get(&(id, k)).map(|e| {
                if e.is_rejected() {
                    None
                } else {
                    #[cfg(feature = "test-hooks")]
                    crate::test_hooks::bump_osr_cache_hit();
                    Some(e.clone())
                }
            })
        };
        if let Some(hit) = cached(&self.lock_osr()) {
            return hit;
        }
        let func = self.fn_of(ctx, id)?;
        let mut info = empty_func_info(self.services.layout.unresolved_token);
        let prep_st = unsafe {
            (self.services.dispatch.prepare_jit_unit)(ctx, self.module, func, &mut info)
        };
        let compiled = if prep_st != ComponentStatus::OK {
            FnEntry::rejected()
        } else {
            #[cfg(feature = "test-hooks")]
            let allow_defer = self.busy_deferrals_enabled.load(Ordering::Relaxed);
            #[cfg(not(feature = "test-hooks"))]
            let allow_defer = true;
            let mut guard = if allow_defer {
                match self.lazy.try_lock() {
                    Ok(g) => g,
                    Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
                    Err(std::sync::TryLockError::WouldBlock) => {
                        #[cfg(feature = "test-hooks")]
                        self.busy_deferrals_count.fetch_add(1, Ordering::Relaxed);
                        return cached(&self.lock_osr()).flatten();
                    }
                }
            } else {
                self.lock_compiler()
            };
            if let Some(hit) = cached(&self.lock_osr()) {
                return hit;
            }
            let t0 = std::time::Instant::now();
            let e = match compile_under_lock(
                &self.services,
                self.module,
                ctx,
                func,
                &mut guard,
                Some(k),
            ) {
                Ok((code_ptr, _, has_async_builtin, _, _, _, _, _, _)) => {
                    unsafe {
                        (self.services.frame.record_compile_stats)(
                            ctx,
                            1,
                            t0.elapsed().as_micros() as u64,
                        );
                    }
                    FnEntry {
                        code: FnCodeSlot::new(code_ptr, 2),
                        fn_id: u32::MAX,
                        max_reg: info.max_reg as usize,
                        param_count: info.param_count as usize,
                        func,
                        forward: None,
                        has_direct_field_reader: false,
                        scalar_leaf: None,
                        field_expr: None,
                        guarded_append: None,
                        guarded_index_get: None,
                        guarded_field_get: None,
                        guarded_key_get: None,
                        core_vcall: true,
                        has_async_builtin,
                        call_init_ready_ptr: info.call_init_ready_ptr.cast::<AtomicU32>(),
                        barrier_epoch_ptr: info.barrier_epoch_ptr.cast::<AtomicU32>(),
                    }
                }
                Err(_) => FnEntry::rejected(),
            };
            drop(guard);
            let mut map = self.lock_osr();
            let entry = map.entry((id, k)).or_insert(e);
            return if entry.is_rejected() {
                None
            } else {
                Some(entry.clone())
            };
        };
        let mut map = self.lock_osr();
        let entry = map.entry((id, k)).or_insert(compiled);
        if entry.is_rejected() {
            None
        } else {
            Some(entry.clone())
        }
    }

    // ── OptimizingEngineApi entry points ────────────────────────────────────

    pub(crate) unsafe fn invoke_entry(
        &self,
        ctx: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
        args: &AbiCallArgs,
    ) -> AbiExecOutcome {
        if let Some(id) = self.id_of_func(ctx, func) {
            if let Some(entry) = self.resolve_fn_by_id(ctx, id) {
                if !entry.has_async_builtin
                    || !unsafe { z42_rs::engine::native::ref_args::call_args_has_ref(args) }
                {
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
                                (self.services.frame.report_internal_error)(
                                    ctx,
                                    AbiStr::from_str(&msg),
                                );
                            }
                            return AbiExecOutcome::INTERNAL_ERROR;
                        }
                    };
                    return unsafe { outcome.into_abi_outcome(&self.services, ctx) };
                }
            }
        }
        // Fallback to baseline engine when entry function is untranslatable or has no FnId.
        let mut out = AbiExecOutcome::VOID;
        let st = unsafe {
            (self.services.dispatch.invoke_baseline)(
                ctx,
                module,
                func,
                args,
                AbiOpaqueSpan::EMPTY,
                &mut out,
            )
        };
        if st == ComponentStatus::OK {
            out
        } else {
            AbiExecOutcome::INTERNAL_ERROR
        }
    }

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
            AbiTierTargetKind::SiteId => self.resolve_fn_by_id_tiered(ctx, site_id),
            AbiTierTargetKind::ExistingFunc => {
                let Some(id) = self.id_of_func(ctx, func) else {
                    return AbiTryStatus::Fallthrough;
                };
                let dthr = self.interp_tierup;
                if dthr == 0 {
                    self.peek_fn_by_id(id)
                } else {
                    self.resolve_fn_by_id_thr(ctx, id, dthr)
                }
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
                && args.kind == z42_abi::types::AbiCallArgsKind::Receiver
                && args.indices_len + 1 == entry.param_count
            {
                let mut val = z42_abi::types::AbiValue::NULL;
                let req = z42_rs::engine::services::AbiCallForwardReq {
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
                    let mut exc = z42_abi::types::AbiValue::NULL;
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

    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn try_osr(
        &self,
        ctx: ThreadHandle,
        func: FuncHandle,
        header_block: usize,
        state: &AbiOsrState,
        out_outcome: &mut AbiExecOutcome,
    ) -> AbiTryStatus {
        if state.has_ref_writebacks != 0 {
            return AbiTryStatus::Fallthrough;
        }
        let Some(id) = self.id_of_func(ctx, func) else {
            return AbiTryStatus::Fallthrough;
        };
        let Some(entry) = self.resolve_osr_entry(ctx, id, header_block) else {
            return AbiTryStatus::Fallthrough;
        };
        let regs_slice = if state.regs_ptr.is_null() || state.regs_len == 0 {
            &[]
        } else {
            unsafe { core::slice::from_raw_parts(state.regs_ptr, state.regs_len) }
        };
        let outcome = JitFrame::with_values(
            || unsafe { self.services.reg_slab(ctx) },
            entry.max_reg,
            regs_slice,
            state.frame_id,
            state.method_type_args,
            |osr_frame| unsafe {
                enter_compiled(&self.services, self.module, ctx, entry.code_ptr(), entry.func, osr_frame, false)
            },
        );
        *out_outcome = unsafe { outcome.into_abi_outcome(&self.services, ctx) };
        AbiTryStatus::Handled
    }

    #[inline]
    fn resolve_resume_entry(&self, ctx: ThreadHandle, id: usize) -> Option<&ResumeEntry> {
        if let Some(e) = self.slots.get(id).and_then(|s| s.resume_entry.get()) {
            return Some(e);
        }
        self.resolve_resume_slow(ctx, id)
    }

    #[cold]
    #[inline(never)]
    fn resolve_resume_slow(&self, ctx: ThreadHandle, id: usize) -> Option<&ResumeEntry> {
        let slot = self.slots.get_or_init(id)?;
        if let Some(e) = slot.resume_entry.get() {
            return Some(e);
        }
        if slot.resume_state.load(Ordering::Relaxed) == SLOT_REJECTED {
            return None;
        }
        let thr = self.jit_threshold.min(2);
        let n = slot.resume_count.fetch_add(1, Ordering::Relaxed) + 1;
        if n < thr {
            return None;
        }
        let func = self.fn_of(ctx, id)?;
        let mut info = empty_func_info(self.services.layout.unresolved_token);
        let prep_st = unsafe {
            (self.services.dispatch.prepare_jit_unit)(ctx, self.module, func, &mut info)
        };
        if prep_st != ComponentStatus::OK {
            slot.resume_state.store(SLOT_REJECTED, Ordering::Relaxed);
            return None;
        }
        let mut guard = match self.lazy.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return slot.resume_entry.get(),
        };
        if slot.resume_entry.get().is_none() {
            if slot.resume_state.load(Ordering::Relaxed) == SLOT_REJECTED {
                return None;
            }
            let t0 = std::time::Instant::now();
            match compile_resume_under_lock(&self.services, self.module, ctx, func, &mut guard) {
                Ok((code_ptr, sites, sret_reg)) => {
                    let entry = ResumeEntry {
                        ptr: code_ptr,
                        max_reg: info.max_reg as usize,
                        func,
                        sret_reg,
                        sites,
                    };
                    let _ = slot.resume_entry.set(entry);
                    unsafe {
                        (self.services.frame.record_compile_stats)(
                            ctx,
                            1,
                            t0.elapsed().as_micros() as u64,
                        );
                    }
                }
                Err(_) => {
                    slot.resume_state.store(SLOT_REJECTED, Ordering::Relaxed);
                    return None;
                }
            }
        }
        drop(guard);
        slot.resume_entry.get()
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
        let Some(entry) = self.resolve_resume_entry(ctx, id) else {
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

fn empty_func_info(unresolved: u32) -> AbiJitFuncInfo {
    AbiJitFuncInfo {
        max_reg: 0,
        param_count: 0,
        forward_token: unresolved,
        has_direct_field_reader: 0,
        _pad: [0; 3],
        call_init_ready_ptr: core::ptr::null(),
        barrier_epoch_ptr: core::ptr::null(),
    }
}

use z42_rs::engine::native::frame::IrFuncMeta;

impl JitRuntime {
    fn try_compile_tier0(
        &self,
        ctx: ThreadHandle,
        id: usize,
        func: FuncHandle,
        info: &AbiJitFuncInfo,
    ) -> Option<FnEntry> {
        let mut lowered = AbiLoweredIr {
            handle: core::ptr::null_mut(),
            ir: IrFunction::EMPTY,
        };
        let st = unsafe { (self.services.dispatch.lower_for_jit)(ctx, self.module, func, &mut lowered) };
        if st != ComponentStatus::OK {
            if !lowered.handle.is_null() {
                unsafe { (self.services.dispatch.drop_lowered_ir)(lowered.handle) };
            }
            return None;
        }
        let t0 = std::time::Instant::now();
        let compiled = crate::baseline::compile_tier0(
            &self.tier0_pool,
            &lowered.ir,
            &self.services.layout,
            &self.baseline_helpers,
        );
        let meta = match compiled {
            Ok(Some(_)) => Some(IrFuncMeta::extract(&lowered.ir, None)),
            _ => None,
        };
        if !lowered.handle.is_null() {
            unsafe { (self.services.dispatch.drop_lowered_ir)(lowered.handle) };
        }
        let (Ok(Some((rx_ptr, handle))), Some(meta)) = (compiled, meta) else {
            return None;
        };
        // Conservative all-ones GC root mask: Tier 0 keeps every register tagged in `frame.regs`.
        unsafe { (self.services.frame.set_jit_gc_root_mask)(func, u64::MAX, u64::MAX) };
        unsafe {
            (self.services.frame.record_compile_stats)(ctx, 1, t0.elapsed().as_micros() as u64);
        }
        let forward =
            (info.forward_token != self.services.layout.unresolved_token).then_some(info.forward_token);
        Some(FnEntry {
            code: FnCodeSlot::new_tier0(rx_ptr, handle.slab_id()),
            fn_id: u32::try_from(id).unwrap_or(u32::MAX),
            max_reg: info.max_reg as usize,
            param_count: info.param_count as usize,
            func,
            forward,
            has_direct_field_reader: info.has_direct_field_reader != 0,
            scalar_leaf: meta.scalar_leaf,
            field_expr: meta.field_expr,
            guarded_append: meta.guarded_append,
            guarded_index_get: meta.guarded_index_get,
            guarded_field_get: meta.guarded_field_get,
            guarded_key_get: meta.guarded_key_get,
            core_vcall: meta.core_vcall || forward.is_some() || info.has_direct_field_reader != 0,
            has_async_builtin: meta.has_async_builtin,
            call_init_ready_ptr: info.call_init_ready_ptr.cast::<AtomicU32>(),
            barrier_epoch_ptr: info.barrier_epoch_ptr.cast::<AtomicU32>(),
        })
    }
}

fn compile_under_lock(
    services: &ServiceBundle,
    module: ModuleHandle,
    ctx: ThreadHandle,
    func: FuncHandle,
    compiler: &mut LazyCompiler,
    osr_entry: Option<usize>,
) -> Result<
    (
        *const u8,
        bool,
        bool,
        Option<z42_rs::engine::scalar::ScalarIntLeaf>,
        Option<z42_rs::engine::scalar::VCallFieldExpr>,
        Option<std::sync::Arc<z42_rs::engine::append::GuardedAppend>>,
        Option<std::sync::Arc<z42_rs::engine::index_get::GuardedIndexGet>>,
        Option<std::sync::Arc<z42_rs::engine::guarded_field::GuardedFieldGet>>,
        Option<std::sync::Arc<z42_rs::engine::guarded_key::GuardedKeyGet>>,
    ),
    String,
> {
    let mut lowered = AbiLoweredIr {
        handle: core::ptr::null_mut(),
        ir: IrFunction::EMPTY,
    };
    let st = unsafe { (services.dispatch.lower_for_jit)(ctx, module, func, &mut lowered) };
    if st != ComponentStatus::OK {
        return Err(format!("lower_for_jit failed: status {}", st.0));
    }
    let meta = IrFuncMeta::extract(&lowered.ir, osr_entry);
    let res = compiler.compile_fn_with_mask(&lowered.ir, osr_entry);
    if !lowered.handle.is_null() {
        unsafe { (services.dispatch.drop_lowered_ir)(lowered.handle) };
    }
    res.map(|(ptr, gc_root_mask)| {
        if osr_entry.is_none() {
            unsafe { (services.frame.set_jit_gc_root_mask)(func, gc_root_mask[0], gc_root_mask[1]) };
        }
        (
            ptr,
            meta.core_vcall,
            meta.has_async_builtin,
            meta.scalar_leaf,
            meta.field_expr,
            meta.guarded_append,
            meta.guarded_index_get,
            meta.guarded_field_get,
            meta.guarded_key_get,
        )
    })
}

fn compile_resume_under_lock(
    services: &ServiceBundle,
    module: ModuleHandle,
    ctx: ThreadHandle,
    func: FuncHandle,
    compiler: &mut LazyCompiler,
) -> Result<(*const u8, Box<[(u32, u32)]>, Option<u32>), String> {
    let mut lowered = AbiLoweredIr {
        handle: core::ptr::null_mut(),
        ir: IrFunction::EMPTY,
    };
    let st = unsafe { (services.dispatch.lower_for_jit)(ctx, module, func, &mut lowered) };
    if st != ComponentStatus::OK {
        return Err(format!("lower_for_jit failed: status {}", st.0));
    }
    let sret_reg = if (lowered.ir.method_flags & z42_rs::engine::ir::IR_METHOD_FLAG_SRET) != 0 {
        Some(lowered.ir.param_count)
    } else {
        None
    };
    let res = compiler
        .compile_resume_fn(&lowered.ir)
        .map(|(ptr, sites)| (ptr, sites, sret_reg));
    if !lowered.handle.is_null() {
        unsafe { (services.dispatch.drop_lowered_ir)(lowered.handle) };
    }
    res
}

#[cfg(feature = "test-hooks")]
impl JitRuntime {
    pub(crate) fn slot_probe(&self, id: usize) -> (u32, bool) {
        match self.slots.get(id) {
            Some(s) => (
                s.count.load(Ordering::Relaxed),
                s.state.load(Ordering::Relaxed) == SLOT_REJECTED,
            ),
            None => (0, false),
        }
    }

    pub(crate) fn is_compiled(&self, id: usize) -> bool {
        self.slots
            .get(id)
            .and_then(|s| s.entry.get())
            .is_some_and(|e| !e.is_rejected())
    }

    pub(crate) fn compiled_code_addr(&self, id: usize) -> usize {
        self.slots
            .get(id)
            .and_then(|s| s.entry.get())
            .filter(|e| !e.is_rejected())
            .map_or(0, |e| e.code_ptr() as usize)
    }

    pub(crate) fn set_tier2_threshold(&self, thr: u32) {
        self.tier2_threshold.store(thr, Ordering::Relaxed);
    }

    pub(crate) fn entry_tier(&self, id: usize) -> u8 {
        self.slots
            .get(id)
            .and_then(|s| s.entry.get())
            .filter(|e| !e.is_rejected())
            .map_or(0, FnEntry::tier)
    }

    pub(crate) fn tier2_compiled_count(&self) -> usize {
        self.tier2
            .get()
            .and_then(|w| w.as_ref())
            .map_or(0, Tier2Worker::completed_count)
    }

    pub(crate) fn osr_entry_count(&self) -> usize {
        self.osr_entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub(crate) fn enable_busy_deferrals(&self) {
        self.busy_deferrals_enabled.store(true, Ordering::Relaxed);
    }

    pub(crate) fn busy_deferrals(&self) -> usize {
        self.busy_deferrals_count.load(Ordering::Relaxed)
    }

    pub(crate) fn with_compiler_held(&self, f: impl FnOnce()) {
        let _guard = self.lock_compiler();
        f();
    }
}
