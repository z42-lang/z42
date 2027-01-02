//! Direct call (`jit_call` / `jit_call_mta`), async continuation capture, and native module helpers.

use core::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

use z42_abi::component::ComponentStatus;
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ThreadHandle,
};
use crate::engine::layout::{is_aot_site, NativeFrame};
use crate::engine::scalar::{ScalarIntLeaf, VCALL_LEAF_PIC_EMPTY, VCALL_LEAF_PIC_SLOTS};

use crate::engine::native::engine::NativeEngineRuntime;
use crate::engine::native::frame::{
    frame_regs, frame_regs_mut, FnEntry, TopPcGuard, JIT_STATUS_INTERNAL_ERROR, JIT_STATUS_SUSPEND,
};
use crate::engine::native::ic::{
    JitAppendIc, JitDirectCallIc, CALL_IC_APPEND, CALL_IC_GUARDED_FIELD, CALL_IC_GUARDED_KEY,
    CALL_IC_INDEX_GET,
};
use crate::engine::native::services::ServiceBundle;

use super::{call_with_args, store_abi_outcome, with_bound_mta};

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_call<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    method_id: u32,
    fn_name_ptr: *const u8,
    fn_name_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const AtomicU32,
    caller_offset: u32,
) -> u8 {
    R::on_call_helper();
    unsafe {
        call_impl::<R>(
            frame,
            ctx,
            dst,
            method_id,
            fn_name_ptr,
            fn_name_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            AbiOpaqueSpan::EMPTY,
            core::ptr::null(),
            core::ptr::null(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_call_append<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    method_id: u32,
    fn_name_ptr: *const u8,
    fn_name_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const AtomicU32,
    caller_offset: u32,
    append_ic_ptr: *const JitAppendIc,
    direct_ic_ptr: *const JitDirectCallIc,
) -> u8 {
    R::on_call_helper();
    unsafe {
        call_impl::<R>(
            frame,
            ctx,
            dst,
            method_id,
            fn_name_ptr,
            fn_name_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            AbiOpaqueSpan::EMPTY,
            append_ic_ptr,
            direct_ic_ptr,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_call_direct<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    method_id: u32,
    fn_name_ptr: *const u8,
    fn_name_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const AtomicU32,
    caller_offset: u32,
    direct_ic_ptr: *const JitDirectCallIc,
) -> u8 {
    R::on_call_helper();
    if !direct_ic_ptr.is_null() {
        let ic = unsafe { &*direct_ic_ptr };
        let fwd = ic.expected_tid.load(Ordering::Acquire);
        if fwd != u32::MAX && argc == ic.frame_len.load(Ordering::Relaxed) as usize {
            let ready_p = ic.ready_ptr.load(Ordering::Relaxed).cast::<AtomicU32>();
            let epoch_p = ic.epoch_ptr.load(Ordering::Relaxed).cast::<AtomicU32>();
            if !ready_p.is_null()
                && !epoch_p.is_null()
                && unsafe {
                    (*ready_p).load(Ordering::Acquire) == (*epoch_p).load(Ordering::Relaxed)
                }
            {
                let rt = unsafe { R::from_thread(ctx) };
                let svc = rt.services();
                let _pc = unsafe { TopPcGuard::new(svc, ctx, caller_offset) };
                let regs = unsafe { frame_regs(frame) };
                let mut out = AbiValue::NULL;
                let req = crate::engine::services::AbiCallForwardReq {
                    wrapper_func: ic.func.load(Ordering::Relaxed),
                    forward_token: fwd,
                    has_this: 0,
                    _pad: [0; 3],
                    this_val: AbiValue::NULL,
                    regs_ptr: regs.as_ptr(),
                    regs_len: regs.len(),
                    arg_indices_ptr: args_ptr,
                    arg_indices_len: argc,
                };
                let st = unsafe {
                    (svc.dispatch.call_forward)(ctx, rt.module(), &req, &mut out)
                };
                if st == ComponentStatus::OK {
                    unsafe { frame_regs_mut(frame)[dst as usize] = out };
                    return 0;
                }
                if st == ComponentStatus::SUSPENDED {
                    return JIT_STATUS_SUSPEND;
                }
                return 1;
            }
        }
    }
    unsafe {
        call_impl::<R>(
            frame,
            ctx,
            dst,
            method_id,
            fn_name_ptr,
            fn_name_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            AbiOpaqueSpan::EMPTY,
            core::ptr::null(),
            direct_ic_ptr,
        )
    }
}

#[cold]
#[inline(never)]
pub unsafe extern "C" fn jit_direct_call_post_cold<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    nf: *const NativeFrame,
    saved_seq: u32,
    fs_len: usize,
    rc: u8,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let fs = unsafe { &mut *svc.frame_stack_ptr(ctx) };
    let mut pop = || {
        if fs.arena_seq != saved_seq {
            unsafe { (svc.frame.pop_frame)(ctx) };
        } else {
            fs.len = fs_len;
            fs.depth.store(fs_len, Ordering::Relaxed);
        }
    };
    if rc == 0 {
        let ret = unsafe { (*nf).ret };
        if unsafe { (*nf).has_ret != 0 } && ret.tag == z42_abi::types::value_tag::REF {
            return match unsafe {
                crate::engine::native::frame::promote_return_ref_straddling_pop(svc, rt.module(), ctx, nf, ret, pop)
            } {
                Ok(promoted) => {
                    if dst != u32::MAX {
                        unsafe { frame_regs_mut(frame)[dst as usize] = promoted };
                    }
                    0
                }
                Err(()) => crate::engine::native::frame::JIT_STATUS_INTERNAL_ERROR,
            };
        }
        pop();
        if dst != u32::MAX {
            unsafe { frame_regs_mut(frame)[dst as usize] = ret };
        }
        return 0;
    }
    pop();
    if rc == JIT_STATUS_SUSPEND && dst != u32::MAX {
        let regs = unsafe { frame_regs_mut(frame) };
        if regs[dst as usize].tag != z42_abi::types::value_tag::STRUCT_REF {
            regs[dst as usize] = AbiValue::NULL;
        }
    }
    rc
}

pub unsafe extern "C" fn jit_null_locals(regs: *mut AbiValue, start: usize, end: usize) {
    if start >= end {
        return;
    }
    let slice = unsafe { core::slice::from_raw_parts_mut(regs.add(start), end - start) };
    let mut chunks = slice.chunks_exact_mut(4);
    for c in &mut chunks {
        c[0] = AbiValue::NULL;
        c[1] = AbiValue::NULL;
        c[2] = AbiValue::NULL;
        c[3] = AbiValue::NULL;
    }
    for slot in chunks.into_remainder() {
        *slot = AbiValue::NULL;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub unsafe extern "C" fn jit_null_locals_avx2(regs: *mut AbiValue, start: usize, end: usize) {
    use core::arch::x86_64::{__m256i, _mm256_set_epi64x, _mm256_storeu_si256};
    if start >= end {
        return;
    }
    const { assert!(core::mem::size_of::<AbiValue>() == 16) };
    let mut p = unsafe { regs.add(start) as *mut u8 };
    let stop = unsafe { regs.add(end) as *mut u8 };
    let tag_lo = z42_abi::types::value_tag::NULL as i64;
    let v = _mm256_set_epi64x(0, tag_lo, 0, tag_lo);
    while unsafe { p.add(128) } <= stop {
        unsafe {
            _mm256_storeu_si256(p as *mut __m256i, v);
            _mm256_storeu_si256(p.add(32) as *mut __m256i, v);
            _mm256_storeu_si256(p.add(64) as *mut __m256i, v);
            _mm256_storeu_si256(p.add(96) as *mut __m256i, v);
            p = p.add(128);
        }
    }
    while unsafe { p.add(32) } <= stop {
        unsafe {
            _mm256_storeu_si256(p as *mut __m256i, v);
            p = p.add(32);
        }
    }
    if p < stop {
        unsafe {
            (p as *mut AbiValue).write(AbiValue::NULL);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_call_mta<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    method_id: u32,
    fn_name_ptr: *const u8,
    fn_name_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const AtomicU32,
    caller_offset: u32,
    mta_ptr: *const c_void,
    mta_len: usize,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let site_mta = AbiOpaqueSpan {
        ptr: mta_ptr,
        len: mta_len,
    };
    unsafe {
        with_bound_mta(rt.services(), frame, ctx, site_mta, |bound_mta| {
            call_impl::<R>(
                frame,
                ctx,
                dst,
                method_id,
                fn_name_ptr,
                fn_name_len,
                args_ptr,
                argc,
                ic_ptr,
                caller_offset,
                bound_mta,
                core::ptr::null(),
                core::ptr::null(),
            )
        })
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn call_impl<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    method_id: u32,
    fn_name_ptr: *const u8,
    fn_name_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const AtomicU32,
    caller_offset: u32,
    mta: AbiOpaqueSpan,
    append_ic_ptr: *const JitAppendIc,
    direct_ic_ptr: *const JitDirectCallIc,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let module = rt.module();
    let unresolved = svc.layout.unresolved_token;

    let token = if method_id != unresolved {
        method_id
    } else if ic_ptr.is_null() || is_aot_site(ic_ptr.cast()) {
        unresolved
    } else {
        unsafe { (*ic_ptr).load(Ordering::Relaxed) }
    };

    if token != unresolved {
        if let Some(entry) = rt.resolve_fn_by_id_tiered(ctx, token as usize) {
            return unsafe {
                call_compiled(
                    rt,
                    frame,
                    ctx,
                    dst,
                    entry,
                    args_ptr,
                    argc,
                    caller_offset,
                    mta,
                    append_ic_ptr,
                    direct_ic_ptr,
                )
            };
        }
        if let Some(callee) = rt.fn_of(ctx, token as usize) {
            if R::IS_AOT && unsafe { svc.has_optimizing_engine(ctx) } {
                if let Some(rc) = unsafe {
                    try_call_jit_fallback(
                        svc,
                        module,
                        frame,
                        ctx,
                        dst,
                        token as usize,
                        callee,
                        args_ptr,
                        argc,
                        caller_offset,
                        mta,
                        1,
                    )
                } {
                    return rc;
                }
            }
            return unsafe {
                call_interp(svc, module, frame, ctx, dst, callee, args_ptr, argc, caller_offset, mta)
            };
        }
    }

    let mut callee: FuncHandle = core::ptr::null();
    let mut bound_id = unresolved;
    let st = unsafe {
        (svc.dispatch.bind_callee)(
            ctx,
            module,
            AbiStr {
                ptr: fn_name_ptr,
                len: fn_name_len,
            },
            argc,
            ic_ptr.cast::<c_void>(),
            &mut callee,
            &mut bound_id,
        )
    };
    // Core resolved a foreign callee but cannot give this module a local
    // FnId. Let the cold-call service dispatch it in the owning assembly.
    if st == ComponentStatus::UNAVAILABLE && !callee.is_null() {
        return unsafe {
            call_interp(svc, module, frame, ctx, dst, callee, args_ptr, argc, caller_offset, mta)
        };
    }
    if st != ComponentStatus::OK || callee.is_null() {
        return 1;
    }
    if bound_id != unresolved {
        if let Some(entry) = rt.resolve_fn_by_id_tiered(ctx, bound_id as usize) {
            return unsafe {
                call_compiled(
                    rt,
                    frame,
                    ctx,
                    dst,
                    entry,
                    args_ptr,
                    argc,
                    caller_offset,
                    mta,
                    append_ic_ptr,
                    direct_ic_ptr,
                )
            };
        }
        if R::IS_AOT && unsafe { svc.has_optimizing_engine(ctx) } {
            if let Some(rc) = unsafe {
                try_call_jit_fallback(
                    svc,
                    module,
                    frame,
                    ctx,
                    dst,
                    bound_id as usize,
                    callee,
                    args_ptr,
                    argc,
                    caller_offset,
                    mta,
                    0,
                )
            } {
                return rc;
            }
        }
    }
    unsafe { call_interp(svc, module, frame, ctx, dst, callee, args_ptr, argc, caller_offset, mta) }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn try_call_jit_fallback(
    svc: &ServiceBundle,
    module: z42_abi::types::ModuleHandle,
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    fn_id: usize,
    callee: FuncHandle,
    args_ptr: *const u32,
    argc: usize,
    caller_offset: u32,
    mta: AbiOpaqueSpan,
    check_ambiguity: u8,
) -> Option<u8> {
    let _pc = unsafe { TopPcGuard::new(svc, ctx, caller_offset) };
    let st = unsafe { (svc.dispatch.run_call_barriers)(ctx, module, callee, check_ambiguity) };
    if st != ComponentStatus::OK {
        return Some(1);
    }
    let regs = unsafe { frame_regs(frame) };
    let call_args = AbiCallArgs::registers(regs.as_ptr(), regs.len(), args_ptr, argc);
    let mut out = AbiExecOutcome::VOID;
    let status = unsafe {
        (svc.dispatch.try_tier_invoke)(
            ctx,
            z42_abi::types::AbiTierTargetKind::SiteId,
            fn_id,
            core::ptr::null(),
            &call_args,
            mta,
            &mut out,
        )
    };
    if status == z42_abi::types::AbiTryStatus::Handled {
        Some(unsafe { store_abi_outcome(svc, ctx, frame_regs_mut(frame), dst, out) })
    } else {
        None
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn call_compiled<R: NativeEngineRuntime>(
    rt: &R,
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    entry: &FnEntry,
    args_ptr: *const u32,
    argc: usize,
    caller_offset: u32,
    mta: AbiOpaqueSpan,
    append_ic_ptr: *const JitAppendIc,
    direct_ic_ptr: *const JitDirectCallIc,
) -> u8 {
    let svc = rt.services();
    let module = rt.module();
    let _pc = unsafe { TopPcGuard::new(svc, ctx, caller_offset) };
    let barrier_ready = !entry.call_init_ready_ptr.is_null()
        && !entry.barrier_epoch_ptr.is_null()
        && unsafe {
            (*entry.call_init_ready_ptr).load(Ordering::Acquire)
                == (*entry.barrier_epoch_ptr).load(Ordering::Relaxed)
        };
    if !barrier_ready {
        let st = unsafe { (svc.dispatch.run_call_barriers)(ctx, module, entry.func, 0) };
        if st != ComponentStatus::OK {
            return 1;
        }
    }

    if let Some(append) = entry.guarded_append.as_deref() {
        if mta.len == 0 && argc == 2 && !args_ptr.is_null() {
            let regs = unsafe { frame_regs(frame) };
            let args = unsafe { core::slice::from_raw_parts(args_ptr, 2) };
            if unsafe { append.try_append(&svc.layout, regs, args) } {
                if !append_ic_ptr.is_null()
                    && unsafe { (*append_ic_ptr).kind } == CALL_IC_APPEND
                    && !entry.call_init_ready_ptr.is_null()
                    && !entry.barrier_epoch_ptr.is_null()
                {
                    let word = append.fast_mono_word();
                    if word != crate::engine::append::MONO_EMPTY {
                        let ic = unsafe { &*append_ic_ptr };
                        ic.ready_ptr.store(
                            entry.call_init_ready_ptr.cast::<c_void>().cast_mut(),
                            Ordering::Relaxed,
                        );
                        ic.epoch_ptr.store(
                            entry.barrier_epoch_ptr.cast::<c_void>().cast_mut(),
                            Ordering::Relaxed,
                        );
                        ic.mono.store(word, Ordering::Release);
                    }
                }
                if (dst as usize) < regs.len() {
                    unsafe { frame_regs_mut(frame)[dst as usize] = AbiValue::NULL };
                }
                return 0;
            }
        }
    }

    if let Some(index_get) = entry.guarded_index_get.as_deref() {
        if mta.len == 0 && argc == 2 && !args_ptr.is_null() {
            let regs = unsafe { frame_regs(frame) };
            let args = unsafe { core::slice::from_raw_parts(args_ptr, 2) };
            if let Some(val) = unsafe { index_get.try_get(&svc.layout, regs, args) } {
                if !append_ic_ptr.is_null()
                    && unsafe { (*append_ic_ptr).kind } == CALL_IC_INDEX_GET
                    && !entry.call_init_ready_ptr.is_null()
                    && !entry.barrier_epoch_ptr.is_null()
                {
                    let (word, tag_word) = index_get.fast_mono_and_tag();
                    if word != crate::engine::append::MONO_EMPTY {
                        let ic = unsafe { &*append_ic_ptr };
                        ic.ready_ptr.store(
                            entry.call_init_ready_ptr.cast::<c_void>().cast_mut(),
                            Ordering::Relaxed,
                        );
                        ic.epoch_ptr.store(
                            entry.barrier_epoch_ptr.cast::<c_void>().cast_mut(),
                            Ordering::Relaxed,
                        );
                        ic.tag_guard.store(tag_word, Ordering::Relaxed);
                        ic.mono.store(word, Ordering::Release);
                    }
                }
                if (dst as usize) < regs.len() {
                    unsafe { frame_regs_mut(frame)[dst as usize] = val };
                }
                return 0;
            }
        }
    }

    if let Some(field_get) = entry.guarded_field_get.as_deref() {
        if mta.len == 0 && argc == 1 && !args_ptr.is_null() {
            let regs = unsafe { frame_regs(frame) };
            let args = unsafe { core::slice::from_raw_parts(args_ptr, 1) };
            if let Some(val) = unsafe { field_get.try_get(&svc.layout, regs, args) } {
                if !append_ic_ptr.is_null()
                    && unsafe { (*append_ic_ptr).kind } == CALL_IC_GUARDED_FIELD
                    && !entry.call_init_ready_ptr.is_null()
                    && !entry.barrier_epoch_ptr.is_null()
                {
                    let (word, meta) = field_get.fast_mono_and_meta();
                    if word != crate::engine::append::MONO_EMPTY {
                        let ic = unsafe { &*append_ic_ptr };
                        ic.ready_ptr.store(
                            entry.call_init_ready_ptr.cast::<c_void>().cast_mut(),
                            Ordering::Relaxed,
                        );
                        ic.epoch_ptr.store(
                            entry.barrier_epoch_ptr.cast::<c_void>().cast_mut(),
                            Ordering::Relaxed,
                        );
                        ic.tag_guard.store(meta, Ordering::Relaxed);
                        ic.mono.store(word, Ordering::Release);
                    }
                }
                if (dst as usize) < regs.len() {
                    unsafe { frame_regs_mut(frame)[dst as usize] = val };
                }
                return 0;
            }
        }
    }

    if let Some(forward_id) = entry.forward {
        if mta.len == 0 && argc == entry.param_count {
            if !direct_ic_ptr.is_null()
                && forward_id != u32::MAX
                && !entry.call_init_ready_ptr.is_null()
                && !entry.barrier_epoch_ptr.is_null()
            {
                let ic = unsafe { &*direct_ic_ptr };
                if ic.code_ptr.load(Ordering::Relaxed).is_null()
                    && ic.expected_tid.load(Ordering::Relaxed) == u32::MAX
                {
                    ic.func.store(entry.func.cast_mut(), Ordering::Relaxed);
                    ic.ready_ptr.store(
                        entry.call_init_ready_ptr.cast::<c_void>().cast_mut(),
                        Ordering::Relaxed,
                    );
                    ic.epoch_ptr.store(
                        entry.barrier_epoch_ptr.cast::<c_void>().cast_mut(),
                        Ordering::Relaxed,
                    );
                    ic.frame_len.store(entry.param_count as u32, Ordering::Relaxed);
                    ic.expected_tid.store(forward_id, Ordering::Release);
                }
            }
            let regs = unsafe { frame_regs(frame) };
            let mut out = AbiValue::NULL;
            let req = crate::engine::services::AbiCallForwardReq {
                wrapper_func: entry.func,
                forward_token: forward_id,
                has_this: 0,
                _pad: [0; 3],
                this_val: AbiValue::NULL,
                regs_ptr: regs.as_ptr(),
                regs_len: regs.len(),
                arg_indices_ptr: args_ptr,
                arg_indices_len: argc,
            };
            let st = unsafe { (svc.dispatch.call_forward)(ctx, module, &req, &mut out) };
            if st == ComponentStatus::OK {
                unsafe { frame_regs_mut(frame)[dst as usize] = out };
                return 0;
            }
            if st == ComponentStatus::SUSPENDED {
                return JIT_STATUS_SUSPEND;
            }
            return 1;
        }
    }

    if entry.has_direct_field_reader && mta.len == 0 {
        let regs = unsafe { frame_regs(frame) };
        let mut hit = 0u8;
        let mut out = AbiValue::NULL;
        let st = unsafe {
            (svc.dispatch.try_direct_field_read)(
                ctx,
                entry.func,
                regs.as_ptr(),
                regs.len(),
                args_ptr,
                argc,
                &mut hit,
                &mut out,
            )
        };
        if st == ComponentStatus::OK && hit != 0 {
            unsafe { frame_regs_mut(frame)[dst as usize] = out };
            return 0;
        }
    }

    // Publish fixed-arity compiled target into the site's inline direct-call IC and ensure
    // this thread's permanent base `RegSlab` chunk is initialized so subsequent calls execute
    // directly via `call_indirect` without entering `jit_call_direct`.
    let regs = unsafe { frame_regs(frame) };
    if !direct_ic_ptr.is_null()
        && (append_ic_ptr.is_null()
            || (entry.guarded_append.is_none()
                && entry.guarded_index_get.is_none()
                && entry.guarded_field_get.is_none()
                && entry.guarded_key_get.is_none()))
        && mta.len == 0
        && argc == entry.param_count
        && !unsafe { crate::engine::native::ref_args::reg_indices_have_ref(regs, args_ptr, argc) }
    {
        unsafe { publish_direct_call_ic(svc, ctx, entry, direct_ic_ptr) };
    }

    let call_args = AbiCallArgs::registers(regs.as_ptr(), regs.len(), args_ptr, argc);
    let outcome = unsafe { call_with_args(rt, ctx, entry, &call_args, mta) };
    let status = outcome.store_into(unsafe { frame_regs_mut(frame) }, dst);
    if status == 0
        && mta.len == 0
        && argc == 2
        && !args_ptr.is_null()
        && !append_ic_ptr.is_null()
        && unsafe { (*append_ic_ptr).kind } == CALL_IC_GUARDED_KEY
        && !entry.call_init_ready_ptr.is_null()
        && !entry.barrier_epoch_ptr.is_null()
    {
        if let Some(gk) = entry.guarded_key_get.as_deref() {
            let ic = unsafe { &*append_ic_ptr };
            if ic.mono.load(Ordering::Relaxed) == crate::engine::append::MONO_EMPTY {
                let regs_now = unsafe { frame_regs(frame) };
                if let Some(&recv_val) = regs_now.get(unsafe { *args_ptr } as usize) {
                    if let Some((word, tag_word, items_meta)) =
                        unsafe { gk.resolve_mono(&svc.layout, recv_val) }
                    {
                        ic.ready_ptr.store(
                            entry.call_init_ready_ptr.cast::<c_void>().cast_mut(),
                            Ordering::Relaxed,
                        );
                        ic.epoch_ptr.store(
                            entry.barrier_epoch_ptr.cast::<c_void>().cast_mut(),
                            Ordering::Relaxed,
                        );
                        ic.tag_guard.store(tag_word, Ordering::Relaxed);
                        ic.extra.store(items_meta, Ordering::Relaxed);
                        ic.mono.store(word, Ordering::Release);
                    }
                }
            }
        }
    }
    status
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn call_interp(
    svc: &ServiceBundle,
    module: z42_abi::types::ModuleHandle,
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    callee: FuncHandle,
    args_ptr: *const u32,
    argc: usize,
    caller_offset: u32,
    mta: AbiOpaqueSpan,
) -> u8 {
    let _pc = unsafe { TopPcGuard::new(svc, ctx, caller_offset) };
    let regs = unsafe { frame_regs(frame) };
    let call_args = AbiCallArgs::registers(regs.as_ptr(), regs.len(), args_ptr, argc);
    let mut out = AbiExecOutcome::VOID;
    let st = unsafe {
        (svc.dispatch.invoke_cold_call)(ctx, module, callee, &call_args, mta, 1, 1, &mut out)
    };
    if st != ComponentStatus::OK {
        return 1;
    }
    unsafe { store_abi_outcome(svc, ctx, frame_regs_mut(frame), dst, out) }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn jit_native_module<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    module_ptr: *const u8,
    module_len: usize,
    name_ptr: *const u8,
    name_len: usize,
    args_ptr: *const u32,
    argc: usize,
    caller_offset: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let svc = rt.services();
    let _pc = unsafe { TopPcGuard::new(svc, ctx, caller_offset) };
    let regs = unsafe { frame_regs(frame) };
    let mut out = AbiValue::NULL;
    let req = crate::engine::services::AbiCallNativeReq {
        mod_name: AbiStr {
            ptr: module_ptr,
            len: module_len,
        },
        type_name: AbiStr::EMPTY,
        symbol: AbiStr {
            ptr: name_ptr,
            len: name_len,
        },
        regs_ptr: regs.as_ptr(),
        regs_len: regs.len(),
        arg_indices_ptr: args_ptr,
        arg_indices_len: argc,
    };
    let st = unsafe { (svc.dispatch.call_native)(ctx, rt.module(), &req, &mut out) };
    if st == ComponentStatus::OK {
        unsafe { frame_regs_mut(frame)[dst as usize] = out };
        0
    } else if st == ComponentStatus::UNAVAILABLE {
        0
    } else {
        1
    }
}

#[cold]
#[inline(never)]
pub unsafe extern "C" fn jit_capture_direct_suspend<R: NativeEngineRuntime>(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    block_idx: u32,
    instr_idx: u32,
    dst: u32,
) -> u8 {
    let rt = unsafe { R::from_thread(ctx) };
    let regs = unsafe { frame_regs(frame) };
    let mta = unsafe { (*frame).method_type_args };
    let st = unsafe {
        crate::engine::native::ref_args::with_active_ref_writebacks(frame as *const NativeFrame, |wbs| {
            let refs_ptr = if wbs.is_empty() {
                core::ptr::null()
            } else {
                wbs.as_ptr()
            };
            let req = crate::engine::services::AbiCaptureSuspendReq {
                block: block_idx,
                instr: instr_idx,
                dst,
                is_await_task: 2,
                _pad: [0; 3],
                args_ptr: core::ptr::null(),
                args_len: 0,
                regs_ptr: regs.as_ptr(),
                regs_len: regs.len(),
                mta,
                refs: refs_ptr,
                refs_len: wbs.len(),
            };
            (rt.services().frame.capture_suspend)(ctx, core::ptr::null(), &req)
        })
    };
    if st == ComponentStatus::SUSPENDED {
        JIT_STATUS_SUSPEND
    } else {
        JIT_STATUS_INTERNAL_ERROR
    }
}

#[inline]
pub(super) unsafe fn install_vcall_leaf_pic(
    leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
    tid: u32,
    leaf: ScalarIntLeaf,
) {
    if leaf_pic_ptr.is_null() {
        return;
    }
    let Some(word) = leaf.pack_pic_word(tid) else {
        return;
    };
    let slots = unsafe { core::slice::from_raw_parts(leaf_pic_ptr, VCALL_LEAF_PIC_SLOTS) };
    for slot in slots {
        let cur = slot.load(Ordering::Relaxed);
        if cur as u32 == tid {
            return;
        }
        if cur == VCALL_LEAF_PIC_EMPTY {
            let _ = slot.compare_exchange(
                VCALL_LEAF_PIC_EMPTY,
                word,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            return;
        }
    }
}

pub(super) unsafe fn publish_direct_call_ic(
    svc: &ServiceBundle,
    ctx: ThreadHandle,
    entry: &FnEntry,
    direct_ic_ptr: *const JitDirectCallIc,
) {
    if direct_ic_ptr.is_null()
        || entry.code_ptr().is_null()
        || entry.call_init_ready_ptr.is_null()
        || entry.barrier_epoch_ptr.is_null()
    {
        return;
    }
    let ic = unsafe { &*direct_ic_ptr };
    let req_len = (entry.max_reg + 1).max(entry.param_count).max(1);
    if ic.code_ptr.load(Ordering::Relaxed).is_null() {
        if let Ok(frame_len) = u32::try_from(req_len) {
            ic.func.store(entry.func.cast_mut(), Ordering::Relaxed);
            ic.ready_ptr.store(
                entry.call_init_ready_ptr.cast::<c_void>().cast_mut(),
                Ordering::Relaxed,
            );
            ic.epoch_ptr.store(
                entry.barrier_epoch_ptr.cast::<c_void>().cast_mut(),
                Ordering::Relaxed,
            );
            ic.frame_len.store(frame_len, Ordering::Relaxed);
            entry.code.bind_ic_code_ptr(&ic.code_ptr);
        }
    }
    if let Some(slab) = unsafe { svc.reg_slab(ctx) } {
        let hdr = unsafe { &*slab.slab_ptr };
        if hdr.cap == 0 {
            let _ = unsafe { (slab.push_chunk)(ctx, req_len) };
        }
    }
}

#[cfg(test)]
#[path = "call_tests.rs"]
mod tests;
