//! White-box test probes for `z42-jit`, compiled only under `--features test-hooks`
//! (enabled exclusively by `z42`'s `[dev-dependencies]`; zero production overhead).

use std::cell::Cell;
use std::time::Duration;

use z42_abi::types::{EngineHandle, FuncHandle, ThreadHandle};

use z42_rs::engine::native::frame::FnEntry;
use crate::runtime::state::JitRuntime;

/// Last ordinary (non-OSR) compiler acquisition on this test worker.
/// A re-check hit is distinct from a fast hit, which never takes the lock.
#[derive(Clone, Copy, Debug)]
pub struct FirstTouch {
    pub prepare: Duration,
    pub wait: Duration,
    pub compile: Option<Duration>,
}

thread_local! {
    static FIELD_HELPER_CALLS: Cell<usize> = const { Cell::new(0) };
    static CALL_HELPER_HITS: Cell<usize> = const { Cell::new(0) };
    static STATIC_HELPER_CALLS: Cell<usize> = const { Cell::new(0) };
    static TYPE_CHECK_HELPER_CALLS: Cell<usize> = const { Cell::new(0) };
    static OSR_CACHE_HITS: Cell<usize> = const { Cell::new(0) };
    static FIRST_TOUCH: Cell<Option<FirstTouch>> = const { Cell::new(None) };
}

#[inline]
pub(crate) fn bump_field_helper() {
    FIELD_HELPER_CALLS.with(|c| c.set(c.get() + 1));
}

#[inline]
pub(crate) fn bump_call_helper() {
    CALL_HELPER_HITS.with(|c| c.set(c.get() + 1));
}

#[inline]
pub(crate) fn bump_static_helper() {
    STATIC_HELPER_CALLS.with(|c| c.set(c.get() + 1));
}

#[inline]
pub(crate) fn bump_type_check_helper() {
    TYPE_CHECK_HELPER_CALLS.with(|c| c.set(c.get() + 1));
}

#[inline]
pub(crate) fn bump_osr_cache_hit() {
    OSR_CACHE_HITS.with(|c| c.set(c.get() + 1));
}

#[inline]
pub(crate) fn record_first_touch(sample: FirstTouch) {
    FIRST_TOUCH.with(|c| c.set(Some(sample)));
}

pub fn field_helper_calls() -> usize {
    FIELD_HELPER_CALLS.with(|c| c.get())
}

pub fn call_helper_hits() -> usize {
    CALL_HELPER_HITS.with(|c| c.get())
}

pub fn static_helper_calls() -> usize {
    STATIC_HELPER_CALLS.with(|c| c.get())
}

pub fn type_check_helper_calls() -> usize {
    TYPE_CHECK_HELPER_CALLS.with(|c| c.get())
}

pub fn osr_cache_hits() -> usize {
    OSR_CACHE_HITS.with(|c| c.get())
}

pub fn take_first_touch() -> Option<FirstTouch> {
    FIRST_TOUCH.with(|c| c.take())
}

/// Inspect `(call_count, rejected)` of slot `fn_id` on an active `z42-jit` engine.
///
/// # Safety
/// `engine` must be a live `EngineHandle` returned by `z42-jit`'s `create_engine`.
pub unsafe fn slot_probe(engine: EngineHandle, fn_id: usize) -> (u32, bool) {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.slot_probe(fn_id)
}

/// Return how many Tier-0 baseline code slabs have been unmapped after Tier-2 upgrades.
///
/// # Safety
/// `engine` must be a live `EngineHandle` returned by `z42-jit`'s `create_engine`.
pub unsafe fn tier0_reclaimed_slabs(engine: EngineHandle) -> usize {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.tier0_pool.stats().reclaimed_slabs
}

/// True iff slot `fn_id` already has a finalized native entry.
///
/// # Safety
/// `engine` must be a live `EngineHandle` returned by `z42-jit`'s `create_engine`.
pub unsafe fn is_compiled(engine: EngineHandle, fn_id: usize) -> bool {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.is_compiled(fn_id)
}

/// Read the raw compiled code pointer of slot `fn_id` (0 if uncompiled).
///
/// # Safety
/// `engine` must be a live `EngineHandle` returned by `z42-jit`'s `create_engine`.
pub unsafe fn compiled_code_addr(engine: EngineHandle, fn_id: usize) -> usize {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.compiled_code_addr(fn_id)
}

/// Read current `jit_threshold` / `osr_threshold` (tests verify tiering config).
///
/// # Safety
/// `engine` must be a live `EngineHandle` returned by `z42-jit`'s `create_engine`.
pub unsafe fn thresholds(engine: EngineHandle) -> (u32, u32) {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    (rt.jit_threshold, rt.osr_threshold)
}

/// Count how many OSR entries are cached on `engine`.
///
/// # Safety
/// `engine` must be a live `EngineHandle` returned by `z42-jit`'s `create_engine`.
pub unsafe fn osr_entry_count(engine: EngineHandle) -> usize {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.osr_entry_count()
}

/// Trigger eager slot compilation (threshold 0) for `fn_id`; returns `true` iff compiled.
///
/// # Safety
/// `engine` and `ctx` must be live handles for the same VM.
pub unsafe fn resolve_fn_by_id(engine: EngineHandle, ctx: ThreadHandle, fn_id: usize) -> bool {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.resolve_fn_by_id(ctx, fn_id).is_some()
}

/// Trigger tiered slot resolution for `fn_id`; returns `true` iff compiled.
///
/// # Safety
/// `engine` and `ctx` must be live handles for the same VM.
pub unsafe fn resolve_fn_by_id_tiered(engine: EngineHandle, ctx: ThreadHandle, fn_id: usize) -> bool {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.resolve_fn_by_id_tiered(ctx, fn_id).is_some()
}

/// Trigger OSR entry compilation for `(fn_id, header)`; returns `true` iff an entry exists.
///
/// # Safety
/// `engine` and `ctx` must be live handles for the same VM.
pub unsafe fn resolve_osr_entry(
    engine: EngineHandle,
    ctx: ThreadHandle,
    fn_id: usize,
    header: usize,
) -> bool {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.resolve_osr_entry(ctx, fn_id, header).is_some()
}

/// Resolve `FuncHandle` for `fn_id` through the engine's `DispatchService` (null if absent).
///
/// # Safety
/// `engine` and `ctx` must be live handles for the same VM.
pub unsafe fn fn_of(engine: EngineHandle, ctx: ThreadHandle, fn_id: usize) -> FuncHandle {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.fn_of(ctx, fn_id).unwrap_or(core::ptr::null())
}

/// Resolve `FnId` for `func` through the engine's `DispatchService`.
///
/// # Safety
/// `engine`, `ctx`, and `func` must be live handles for the same VM.
pub unsafe fn id_of_func(engine: EngineHandle, ctx: ThreadHandle, func: FuncHandle) -> Option<usize> {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.id_of_func(ctx, func)
}

/// Verify the general function-entry rejection sentinel (`FnEntry::rejected`) has a null code pointer.
pub fn rejected_entry_is_null() -> bool {
    let r = FnEntry::rejected();
    r.is_rejected() && r.code_ptr().is_null()
}

/// Override the background Tier-2 promotion threshold on `engine` (`0` disables Tier 2).
///
/// # Safety
/// `engine` must be a live `EngineHandle`.
pub unsafe fn set_tier2_threshold(engine: EngineHandle, thr: u32) {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.set_tier2_threshold(thr);
}

/// Return the compiled tier (`1` = fast `opt_level="none"`, `2` = `opt_level="speed"`, `0` = uncompiled) of `fn_id`.
///
/// # Safety
/// `engine` must be a live `EngineHandle`.
pub unsafe fn entry_tier(engine: EngineHandle, fn_id: usize) -> u8 {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.entry_tier(fn_id)
}

/// Return how many functions the background Tier-2 worker has upgraded to `opt_level = "speed"`.
///
/// # Safety
/// `engine` must be a live `EngineHandle`.
pub unsafe fn tier2_compiled_count(engine: EngineHandle) -> usize {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.tier2_compiled_count()
}

/// Opt into non-blocking tiered deferral when the compiler lock is contended.
///
/// # Safety
/// `engine` must be a live `EngineHandle`.
pub unsafe fn enable_busy_deferrals(engine: EngineHandle) {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.enable_busy_deferrals();
}

/// Read the number of tiered calls deferred due to compiler lock contention.
///
/// # Safety
/// `engine` must be a live `EngineHandle`.
pub unsafe fn busy_deferrals(engine: EngineHandle) -> usize {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.busy_deferrals()
}

/// Hold the compiler lock while executing `f` (for contention/deferral white-box tests).
///
/// # Safety
/// `engine` must be a live `EngineHandle`.
pub unsafe fn with_compiler_held(engine: EngineHandle, f: impl FnOnce()) {
    let rt = unsafe { &*engine.cast::<JitRuntime>() };
    rt.with_compiler_held(f);
}

/// Reset thread-local helper counters (convenience for isolated white-box assertions).
pub fn reset_counters() {
    FIELD_HELPER_CALLS.with(|c| c.set(0));
    CALL_HELPER_HITS.with(|c| c.set(0));
    STATIC_HELPER_CALLS.with(|c| c.set(0));
    TYPE_CHECK_HELPER_CALLS.with(|c| c.set(0));
    OSR_CACHE_HITS.with(|c| c.set(0));
    FIRST_TOUCH.with(|c| c.set(None));
}

/// Thin wrappers around `z42-jit`'s internal `extern "C"` helpers for defensive-guard
/// white-box tests (e.g. out-of-bounds register checks or broken-tag assertions that
/// Cranelift's verified codegen never emits).
pub mod helpers {
    use core::ffi::c_void;

    use z42_rs::engine::layout::NativeFrame;
    use z42_rs::engine::services::AbiRegBuffer;
    use z42_abi::types::{
        AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiValue, EngineHandle, ThreadHandle,
    };

    use z42_rs::engine::native::frame::{NativeOutcome, JIT_STATUS_INTERNAL_ERROR, JIT_STATUS_SUSPEND as RAW_SUSPEND};
    use z42_rs::engine::native::helpers as h;
    use crate::runtime::state::JitRuntime;

    pub const JIT_STATUS_SUSPEND: u8 = RAW_SUSPEND;

    /// Owned test frame wrapping [`NativeFrame`] for direct helper guard tests.
    pub struct TestFrame {
        regs: Vec<AbiValue>,
        raw: NativeFrame,
    }

    impl TestFrame {
        pub fn new(len: usize, init: &[AbiValue]) -> Self {
            let mut regs = vec![AbiValue::NULL; len];
            let n = init.len().min(len);
            regs[..n].copy_from_slice(&init[..n]);
            let mut f = Self {
                regs,
                raw: NativeFrame {
                    regs: AbiRegBuffer::EMPTY,
                    ret: AbiValue::NULL,
                    has_ret: 0,
                    _pad: [0; 3],
                    frame_id: 0,
                    method_type_args: AbiOpaqueSpan::EMPTY,
                },
            };
            f.sync_buf();
            f
        }

        #[inline]
        fn sync_buf(&mut self) {
            self.raw.regs = AbiRegBuffer {
                ptr: self.regs.as_mut_ptr(),
                len: self.regs.len(),
                cap: self.regs.capacity(),
            };
        }

        pub fn regs(&self) -> &[AbiValue] {
            &self.regs
        }

        pub fn regs_mut(&mut self) -> &mut [AbiValue] {
            &mut self.regs
        }

        pub fn raw_mut(&mut self) -> *mut NativeFrame {
            self.sync_buf();
            &mut self.raw
        }
    }

    pub unsafe fn jit_neg(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, src: u32) -> u8 {
        unsafe { h::arith::jit_neg::<JitRuntime>(frame.raw_mut(), ctx, dst, src) }
    }

    pub unsafe fn jit_bit_not(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, src: u32) -> u8 {
        unsafe { h::arith::jit_bit_not::<JitRuntime>(frame.raw_mut(), ctx, dst, src) }
    }

    pub unsafe fn jit_and(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_and::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_or(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_or::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_add(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_add::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_sub(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_sub::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_mul(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_mul::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_lt(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_lt::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_le(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_le::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_gt(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_gt::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_ge(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_ge::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_bit_and(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_bit_and::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_bit_or(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_bit_or::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_bit_xor(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_bit_xor::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_shl(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_shl::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_shr(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, a: u32, b: u32) -> u8 {
        unsafe { h::arith::jit_shr::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_add_str(
        ctx: ThreadHandle,
        a: *const AbiValue,
        b: *const AbiValue,
        out: *mut AbiValue,
    ) -> u8 {
        unsafe { h::arith::jit_add_str::<JitRuntime>(ctx, a, b, out) }
    }

    pub unsafe fn jit_add_str_u64(
        ctx: ThreadHandle,
        pu64: *const AbiValue,
        pstr: *const AbiValue,
        pdst: *mut AbiValue,
        u64_first: u8,
    ) -> u8 {
        unsafe { h::arith::jit_add_str_u64::<JitRuntime>(ctx, pu64, pstr, pdst, u64_first) }
    }

    pub unsafe fn jit_str_concat(
        frame: &mut TestFrame,
        ctx: ThreadHandle,
        dst: u32,
        a: u32,
        b: u32,
    ) -> u8 {
        unsafe { h::value::jit_str_concat::<JitRuntime>(frame.raw_mut(), ctx, dst, a, b) }
    }

    pub unsafe fn jit_to_str(frame: &mut TestFrame, ctx: ThreadHandle, dst: u32, src: u32) -> u8 {
        unsafe { h::value::jit_to_str::<JitRuntime>(frame.raw_mut(), ctx, dst, src) }
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn jit_obj_new(
        frame: &mut TestFrame,
        ctx: ThreadHandle,
        dst: u32,
        cls_name: &str,
        ctor_name: &str,
        args: &[u32],
        type_args: *const c_void,
        site_ptr: *const c_void,
        ctor_known: u8,
    ) -> u8 {
        let rt = unsafe { crate::runtime::services::jit_rt(ctx) };
        unsafe {
            (rt.services.object.obj_new_frame)(
                frame.raw_mut(),
                ctx,
                dst,
                cls_name.as_ptr(),
                cls_name.len(),
                ctor_name.as_ptr(),
                ctor_name.len(),
                args.as_ptr(),
                args.len(),
                type_args,
                site_ptr,
                ctor_known,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn jit_mk_clos(
        frame: &mut TestFrame,
        ctx: ThreadHandle,
        dst: u32,
        baked: u32,
        name: &str,
        tok: *const c_void,
        captures: &[u32],
    ) -> u8 {
        unsafe {
            h::closure::jit_mk_clos::<JitRuntime>(
                frame.raw_mut(),
                ctx,
                dst,
                baked,
                name.as_ptr(),
                name.len(),
                tok,
                captures.as_ptr(),
                captures.len(),
            )
        }
    }

    pub unsafe fn jit_call_indirect(
        frame: &mut TestFrame,
        ctx: ThreadHandle,
        dst: u32,
        callee: u32,
        args: &[u32],
        caller_offset: u32,
    ) -> u8 {
        unsafe {
            h::closure::jit_call_indirect::<JitRuntime>(
                frame.raw_mut(),
                ctx,
                dst,
                callee,
                args.as_ptr(),
                args.len(),
                caller_offset,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn jit_vcall(
        frame: &mut TestFrame,
        ctx: ThreadHandle,
        dst: u32,
        obj: u32,
        method: &str,
        args: &[u32],
        ic_ptr: *const c_void,
        caller_offset: u32,
    ) -> u8 {
        unsafe {
            h::vcall_ic::jit_vcall::<JitRuntime>(
                frame.raw_mut(),
                ctx,
                dst,
                obj,
                method.as_ptr(),
                method.len(),
                args.as_ptr(),
                args.len(),
                ic_ptr,
                caller_offset,
            )
        }
    }

    pub unsafe fn jit_builtin(
        frame: &mut TestFrame,
        ctx: ThreadHandle,
        dst: u32,
        builtin_id: u32,
        name: &str,
        args: &[u32],
    ) -> u8 {
        let rt = unsafe { crate::runtime::services::jit_rt(ctx) };
        unsafe {
            (rt.services.dispatch.exec_builtin_frame)(
                frame.raw_mut(),
                ctx,
                dst,
                builtin_id,
                name.as_ptr(),
                name.len(),
                args.as_ptr(),
                args.len(),
            )
        }
    }

    /// Invoke compiled slot `fn_id` via internal `call_with_args`; returns `0` ok, `1` threw, `2` suspended.
    pub unsafe fn call_with_args(
        engine: EngineHandle,
        ctx: ThreadHandle,
        fn_id: usize,
        args: &AbiCallArgs,
    ) -> u8 {
        let rt = unsafe { &*engine.cast::<JitRuntime>() };
        let Some(entry) = rt.peek_fn_by_id(fn_id) else {
            return 1;
        };
        match unsafe { h::call_with_args(rt, ctx, entry, args, AbiOpaqueSpan::EMPTY) } {
            NativeOutcome::Returned(_) => 0,
            NativeOutcome::Threw => 1,
            NativeOutcome::Suspended => JIT_STATUS_SUSPEND,
            NativeOutcome::InternalError => JIT_STATUS_INTERNAL_ERROR,
        }
    }

    pub unsafe fn store_abi_outcome(
        engine: EngineHandle,
        ctx: ThreadHandle,
        regs: &mut [AbiValue],
        dst: u32,
        outcome: AbiExecOutcome,
    ) -> u8 {
        let rt = unsafe { &*engine.cast::<JitRuntime>() };
        unsafe { h::store_abi_outcome(&rt.services, ctx, regs, dst, outcome) }
    }
}
