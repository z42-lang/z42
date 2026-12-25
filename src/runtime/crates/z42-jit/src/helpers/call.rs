//! Direct call (`jit_call` / `jit_call_mta`), builtin (`jit_builtin`), and native module
//! (`jit_native_module`) helpers inside `z42-jit`.

use core::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

use z42_abi::component::ComponentStatus;
use z42_rs::engine::layout::NativeFrame;
use z42_abi::types::{
    AbiCallArgs, AbiExecOutcome, AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ThreadHandle,
};

use crate::compiler::{JitAppendIc, JitDirectCallIc, JitVCallDirectIc, JitVCallFieldExprPic};
use crate::runtime::frame::{frame_regs, frame_regs_mut, FnEntry, TopPcGuard};
use crate::runtime::services::jit_rt;
use crate::runtime::state::JitRuntime;

use super::{call_with_args, store_abi_outcome, with_bound_mta};

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn jit_call(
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
    #[cfg(feature = "test-hooks")]
    crate::test_hooks::bump_call_helper();
    unsafe {
        call_impl(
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
pub(crate) unsafe extern "C" fn jit_call_append(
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
    #[cfg(feature = "test-hooks")]
    crate::test_hooks::bump_call_helper();
    unsafe {
        call_impl(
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
pub(crate) unsafe extern "C" fn jit_call_direct(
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
    #[cfg(feature = "test-hooks")]
    crate::test_hooks::bump_call_helper();
    // Direct `[Native]` forwarders never publish a compiled `code_ptr`, so repeated calls
    // enter here. Reuse `JitDirectCallIc::expected_tid` (unused on direct `Call` sites) to
    // cache the resolved `forward_token` and bypass `resolve_fn_by_id_tiered`.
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
                let rt = unsafe { jit_rt(ctx) };
                let _pc = unsafe { TopPcGuard::new(rt, ctx, caller_offset) };
                let regs = unsafe { frame_regs(frame) };
                let mut out = AbiValue::NULL;
                let st = unsafe {
                    (rt.services.dispatch.call_forward)(
                        ctx,
                        rt.module,
                        ic.func.load(Ordering::Relaxed),
                        fwd,
                        0,
                        AbiValue::NULL,
                        regs.as_ptr(),
                        regs.len(),
                        args_ptr,
                        argc,
                        &mut out,
                    )
                };
                if st == ComponentStatus::OK {
                    unsafe { frame_regs_mut(frame)[dst as usize] = out };
                    return 0;
                }
                if st == ComponentStatus::SUSPENDED {
                    return crate::runtime::frame::JIT_STATUS_SUSPEND;
                }
                return 1;
            }
        }
    }
    unsafe {
        call_impl(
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

/// Cold post-call handler for `emit_direct_call_ic` when either the callee dirtied
/// a per-frame arena (`arena_seq != saved_seq`) or returned a nonzero status (`rc != 0`).
#[cold]
#[inline(never)]
pub(crate) unsafe extern "C" fn jit_direct_call_post_cold(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    nf: *const NativeFrame,
    saved_seq: u32,
    fs_len: usize,
    rc: u8,
) -> u8 {
    let rt = unsafe { jit_rt(ctx) };
    let fs = unsafe { &mut *rt.services.frame_stack_ptr(ctx) };
    if fs.arena_seq != saved_seq {
        unsafe { (rt.services.frame.pop_frame)(ctx) };
    } else {
        fs.len = fs_len;
        fs.depth.store(fs_len, Ordering::Relaxed);
    }
    if rc == 0 {
        if dst != u32::MAX {
            let ret = unsafe { (*nf).ret };
            unsafe { frame_regs_mut(frame)[dst as usize] = ret };
        }
        return 0;
    }
    if rc == crate::runtime::frame::JIT_STATUS_SUSPEND && dst != u32::MAX {
        let regs = unsafe { frame_regs_mut(frame) };
        if regs[dst as usize].tag != z42_abi::types::value_tag::STRUCT_REF {
            regs[dst as usize] = AbiValue::NULL;
        }
    }
    rc
}

/// Null-initialize local register slice `[start..end]` on Normal function entry when
/// a function has more than 8 locals, avoiding a Cranelift loop in every large prologue.
pub(crate) unsafe extern "C" fn jit_null_locals(
    regs: *mut AbiValue,
    start: usize,
    end: usize,
) {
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

/// AVX2 256-bit variant of [`jit_null_locals`], writing two `AbiValue::NULL` (32 B) per store.
/// Bound at JIT initialization only when `std::is_x86_feature_detected!("avx2")` is true.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub(crate) unsafe extern "C" fn jit_null_locals_avx2(
    regs: *mut AbiValue,
    start: usize,
    end: usize,
) {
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
pub(crate) unsafe extern "C" fn jit_call_mta(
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
    let rt = unsafe { jit_rt(ctx) };
    let site_mta = AbiOpaqueSpan {
        ptr: mta_ptr,
        len: mta_len,
    };
    unsafe {
        with_bound_mta(rt, frame, ctx, site_mta, |bound_mta| {
            call_impl(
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
unsafe fn call_impl(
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
    let rt = unsafe { jit_rt(ctx) };
    let unresolved = rt.services.layout.unresolved_token;

    let token = if method_id != unresolved {
        method_id
    } else if ic_ptr.is_null() {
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
            return unsafe {
                call_interp(rt, frame, ctx, dst, callee, args_ptr, argc, caller_offset, mta)
            };
        }
    }

    // Tier 3 (first call through this site): bind by name via Core DispatchService.
    let mut callee: FuncHandle = core::ptr::null();
    let mut bound_id = unresolved;
    let st = unsafe {
        (rt.services.dispatch.bind_callee)(
            ctx,
            rt.module,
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
    }
    unsafe { call_interp(rt, frame, ctx, dst, callee, args_ptr, argc, caller_offset, mta) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
unsafe fn call_compiled(
    rt: &JitRuntime,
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
    let _pc = unsafe { TopPcGuard::new(rt, ctx, caller_offset) };
    // Fast steady-state barrier check: 2 atomic loads inside `z42-jit` (0 FFI calls!).
    let barrier_ready = !entry.call_init_ready_ptr.is_null()
        && !entry.barrier_epoch_ptr.is_null()
        && unsafe {
            (*entry.call_init_ready_ptr).load(Ordering::Acquire)
                == (*entry.barrier_epoch_ptr).load(Ordering::Relaxed)
        };
    if !barrier_ready {
        let st =
            unsafe { (rt.services.dispatch.run_call_barriers)(ctx, rt.module, entry.func, 0) };
        if st != ComponentStatus::OK {
            return 1;
        }
    }

    if let Some(append) = entry.guarded_append.as_deref() {
        if mta.len == 0 && argc == 2 && !args_ptr.is_null() {
            let regs = unsafe { frame_regs(frame) };
            let args = unsafe { core::slice::from_raw_parts(args_ptr, 2) };
            if unsafe { append.try_append(&rt.services.layout, regs, args) } {
                if !append_ic_ptr.is_null()
                    && unsafe { (*append_ic_ptr).kind } == crate::compiler::CALL_IC_APPEND
                    && !entry.call_init_ready_ptr.is_null()
                    && !entry.barrier_epoch_ptr.is_null()
                {
                    let word = append.fast_mono_word();
                    if word != z42_rs::engine::append::MONO_EMPTY {
                        let ic = unsafe { &*append_ic_ptr };
                        // Direct call site has immutable barrier pointers once bound; publish them
                        // before releasing `mono` so inline Acquire loads always see valid pointers.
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
            if let Some(val) = unsafe { index_get.try_get(&rt.services.layout, regs, args) } {
                if !append_ic_ptr.is_null()
                    && unsafe { (*append_ic_ptr).kind } == crate::compiler::CALL_IC_INDEX_GET
                    && !entry.call_init_ready_ptr.is_null()
                    && !entry.barrier_epoch_ptr.is_null()
                {
                    let word = index_get.fast_mono_word();
                    if word != z42_rs::engine::append::MONO_EMPTY {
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
                    ic.func
                        .store(entry.func.cast_mut(), Ordering::Relaxed);
                    ic.ready_ptr.store(
                        entry.call_init_ready_ptr.cast::<c_void>().cast_mut(),
                        Ordering::Relaxed,
                    );
                    ic.epoch_ptr.store(
                        entry.barrier_epoch_ptr.cast::<c_void>().cast_mut(),
                        Ordering::Relaxed,
                    );
                    ic.frame_len
                        .store(entry.param_count as u32, Ordering::Relaxed);
                    ic.expected_tid.store(forward_id, Ordering::Release);
                }
            }
            let regs = unsafe { frame_regs(frame) };
            let mut out = AbiValue::NULL;
            let st = unsafe {
                (rt.services.dispatch.call_forward)(
                    ctx,
                    rt.module,
                    entry.func,
                    forward_id,
                    0,
                    AbiValue::NULL,
                    regs.as_ptr(),
                    regs.len(),
                    args_ptr,
                    argc,
                    &mut out,
                )
            };
            if st == ComponentStatus::OK {
                unsafe { frame_regs_mut(frame)[dst as usize] = out };
                return 0;
            }
            if st == ComponentStatus::SUSPENDED {
                return crate::runtime::frame::JIT_STATUS_SUSPEND;
            }
            return 1;
        }
    }

    if entry.has_direct_field_reader && mta.len == 0 {
        let regs = unsafe { frame_regs(frame) };
        let mut hit = 0u8;
        let mut out = AbiValue::NULL;
        let st = unsafe {
            (rt.services.dispatch.try_direct_field_read)(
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
    if !direct_ic_ptr.is_null()
        && (append_ic_ptr.is_null()
            || (entry.guarded_append.is_none() && entry.guarded_index_get.is_none()))
        && mta.len == 0
        && argc == entry.param_count
    {
        unsafe { publish_direct_call_ic(rt, ctx, entry, direct_ic_ptr) };
    }

    let regs = unsafe { frame_regs(frame) };
    let call_args = AbiCallArgs::registers(regs.as_ptr(), regs.len(), args_ptr, argc);
    let outcome = unsafe { call_with_args(rt, ctx, entry, &call_args, mta) };
    outcome.store_into(unsafe { frame_regs_mut(frame) }, dst)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn call_interp(
    rt: &JitRuntime,
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    callee: FuncHandle,
    args_ptr: *const u32,
    argc: usize,
    caller_offset: u32,
    mta: AbiOpaqueSpan,
) -> u8 {
    let _pc = unsafe { TopPcGuard::new(rt, ctx, caller_offset) };
    let regs = unsafe { frame_regs(frame) };
    let call_args = AbiCallArgs::registers(regs.as_ptr(), regs.len(), args_ptr, argc);
    let mut out = AbiExecOutcome::VOID;
    let st = unsafe {
        (rt.services.dispatch.invoke_cold_call)(
            ctx, rt.module, callee, &call_args, mta, 1, 1, &mut out,
        )
    };
    if st != ComponentStatus::OK {
        return 1;
    }
    unsafe { store_abi_outcome(rt, ctx, frame_regs_mut(frame), dst, out) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn jit_native_module(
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
    let rt = unsafe { jit_rt(ctx) };
    let _pc = unsafe { TopPcGuard::new(rt, ctx, caller_offset) };
    let regs = unsafe { frame_regs(frame) };
    let mut out = AbiValue::NULL;
    let st = unsafe {
        (rt.services.dispatch.call_native)(
            ctx,
            rt.module,
            AbiStr {
                ptr: module_ptr,
                len: module_len,
            },
            AbiStr::EMPTY,
            AbiStr {
                ptr: name_ptr,
                len: name_len,
            },
            regs.as_ptr(),
            regs.len(),
            args_ptr,
            argc,
            &mut out,
        )
    };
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
pub(crate) unsafe extern "C" fn jit_capture_direct_suspend(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    block_idx: u32,
    instr_idx: u32,
    dst: u32,
) -> u8 {
    let rt = unsafe { jit_rt(ctx) };
    let regs = unsafe { frame_regs(frame) };
    let mta = unsafe { (*frame).method_type_args };
    let st = unsafe {
        (rt.services.frame.capture_suspend)(
            ctx,
            core::ptr::null(),
            block_idx,
            instr_idx,
            dst,
            2,
            core::ptr::null(),
            0,
            regs.as_ptr(),
            regs.len(),
            mta,
            core::ptr::null(),
            0,
        )
    };
    if st == ComponentStatus::SUSPENDED {
        crate::runtime::frame::JIT_STATUS_SUSPEND
    } else {
        crate::runtime::frame::JIT_STATUS_INTERNAL_ERROR
    }
}

/// Install a packed 64-bit `(type_id, op, imm)` entry into the first free slot of a
/// site's inline leaf PIC without duplicating an existing `type_id`.
#[inline]
unsafe fn install_vcall_leaf_pic(
    leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
    tid: u32,
    leaf: z42_rs::engine::scalar::ScalarIntLeaf,
) {
    use core::sync::atomic::Ordering;
    use z42_rs::engine::scalar::{VCALL_LEAF_PIC_EMPTY, VCALL_LEAF_PIC_SLOTS};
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

unsafe fn publish_direct_call_ic(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    entry: &FnEntry,
    direct_ic_ptr: *const JitDirectCallIc,
) {
    if direct_ic_ptr.is_null()
        || entry.ptr.is_null()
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
            ic.code_ptr.store(entry.ptr.cast_mut(), Ordering::Release);
        }
    }
    if let Some(slab) = unsafe { rt.services.reg_slab(ctx) } {
        let hdr = unsafe { &*slab.slab_ptr };
        if hdr.cap == 0 {
            let _ = unsafe { (slab.push_chunk)(ctx, req_len) };
        }
    }
}

pub(crate) unsafe fn claim_vcall_direct_ic_slot(
    ic: &JitVCallDirectIc,
    expected_tid: u32,
) -> Option<&JitDirectCallIc> {
    for slot in &ic.slots {
        match slot.expected_tid.compare_exchange(
            u32::MAX,
            expected_tid,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(slot),
            Err(existing) if existing == expected_tid => return None,
            Err(_) => continue,
        }
    }
    None
}

unsafe fn publish_vcall_direct_ic(
    rt: &JitRuntime,
    ctx: ThreadHandle,
    entry: &FnEntry,
    direct_ic_ptr: *const JitVCallDirectIc,
    expected_tid: u32,
) {
    if direct_ic_ptr.is_null()
        || entry.ptr.is_null()
        || entry.call_init_ready_ptr.is_null()
        || entry.barrier_epoch_ptr.is_null()
    {
        return;
    }
    let req_len = (entry.max_reg + 1).max(entry.param_count).max(1);
    let Ok(frame_len) = u32::try_from(req_len) else {
        return;
    };
    let ic = unsafe { &*direct_ic_ptr };
    if let Some(slot) = unsafe { claim_vcall_direct_ic_slot(ic, expected_tid) } {
        slot.func.store(entry.func.cast_mut(), Ordering::Relaxed);
        slot.ready_ptr.store(
            entry.call_init_ready_ptr.cast::<c_void>().cast_mut(),
            Ordering::Relaxed,
        );
        slot.epoch_ptr.store(
            entry.barrier_epoch_ptr.cast::<c_void>().cast_mut(),
            Ordering::Relaxed,
        );
        slot.frame_len.store(frame_len, Ordering::Relaxed);
        slot.code_ptr.store(entry.ptr.cast_mut(), Ordering::Release);
    }
    if let Some(slab) = unsafe { rt.services.reg_slab(ctx) } {
        let hdr = unsafe { &*slab.slab_ptr };
        if hdr.cap == 0 {
            let _ = unsafe { (slab.push_chunk)(ctx, req_len) };
        }
    }
}

pub(crate) unsafe fn claim_vcall_field_expr_slot(
    pic: &JitVCallFieldExprPic,
    tid: u32,
    meta: u64,
    offsets: u64,
) -> bool {
    use z42_rs::engine::scalar::{FIELD_EXPR_PIC_CLAIMING, FIELD_EXPR_PIC_EMPTY};
    for slot in &pic.slots {
        let cur = slot.meta.load(Ordering::Acquire);
        if (cur as u32) == tid {
            return false;
        }
        if cur != FIELD_EXPR_PIC_EMPTY {
            continue;
        }
        match slot.meta.compare_exchange(
            FIELD_EXPR_PIC_EMPTY,
            FIELD_EXPR_PIC_CLAIMING,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                slot.offsets.store(offsets, Ordering::Relaxed);
                slot.meta.store(meta, Ordering::Release);
                return true;
            }
            Err(existing) if (existing as u32) == tid => return false,
            Err(_) => continue,
        }
    }
    false
}

unsafe fn try_publish_vcall_field_expr(
    layout: &z42_rs::engine::layout::VmLayout,
    entry: &FnEntry,
    tid: u32,
    arg0: Option<AbiValue>,
    field_expr_pic_ptr: *const JitVCallFieldExprPic,
) {
    if field_expr_pic_ptr.is_null() {
        return;
    }
    let Some(expr) = entry.field_expr else {
        return;
    };
    #[cfg(target_pointer_width = "64")]
    if let Some((meta, offsets)) = unsafe { expr.resolve_slot(layout, tid, arg0) } {
        let pic = unsafe { &*field_expr_pic_ptr };
        let _ = unsafe { claim_vcall_field_expr_slot(pic, tid, meta, offsets) };
    }
    #[cfg(not(target_pointer_width = "64"))]
    let _ = (layout, expr, tid, arg0);
}

#[allow(clippy::too_many_arguments)]
unsafe fn vcall_impl(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
    direct_ic_ptr: *const JitVCallDirectIc,
    field_expr_pic_ptr: *const JitVCallFieldExprPic,
) -> u8 {
    let rt = unsafe { jit_rt(ctx) };
    let regs = unsafe { frame_regs(frame) };
    if let Some(&receiver) = regs.get(obj as usize) {
        if receiver.tag == z42_abi::types::value_tag::OBJECT
            || receiver.tag == z42_abi::types::value_tag::I64
        {
            // SAFETY: the compiled site owns the cache and the caller roots the receiver.
            if let Some(id) =
                unsafe { z42_rs::engine::layout::try_inline_vcall_ic(&rt.services.layout, receiver, ic_ptr) }
            {
                let entry = rt
                    .peek_fn_by_id(id as usize)
                    .or_else(|| rt.resolve_fn_by_id_tiered(ctx, id as usize));
                if let Some(entry) = entry {
                    if let Some(leaf) = entry.scalar_leaf {
                        if leaf.uses_i64_receiver() {
                            if receiver.tag == z42_abi::types::value_tag::I64
                                && (dst as usize) < regs.len()
                            {
                                let prim_tid = rt.services.layout.vcall_prim_i64_id;
                                match leaf.op {
                                    z42_rs::engine::scalar::IntLeafOp::Identity if argc == 0 => {
                                        if prim_tid != 0
                                            && prim_tid != rt.services.layout.unresolved_token
                                        {
                                            unsafe { install_vcall_leaf_pic(leaf_pic_ptr, prim_tid, leaf) };
                                        }
                                        unsafe {
                                            frame_regs_mut(frame)[dst as usize] = receiver;
                                        }
                                        return 0;
                                    }
                                    z42_rs::engine::scalar::IntLeafOp::Eq
                                        if argc == 1 && !args_ptr.is_null() =>
                                    {
                                        let arg_reg = unsafe { *args_ptr };
                                        if let Some(&arg) = regs.get(arg_reg as usize) {
                                            if arg.tag == z42_abi::types::value_tag::I64 {
                                                if prim_tid != 0
                                                    && prim_tid != rt.services.layout.unresolved_token
                                                {
                                                    unsafe {
                                                        install_vcall_leaf_pic(leaf_pic_ptr, prim_tid, leaf)
                                                    };
                                                }
                                                unsafe {
                                                    frame_regs_mut(frame)[dst as usize] =
                                                        AbiValue::from_bool(
                                                            receiver.payload == arg.payload,
                                                        );
                                                }
                                                return 0;
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        } else if receiver.tag == z42_abi::types::value_tag::OBJECT {
                            if leaf.is_nullary() && argc == 0 && (dst as usize) < regs.len() {
                                if let Some(tid) = unsafe {
                                    z42_rs::engine::layout::object_type_id(&rt.services.layout, receiver)
                                } {
                                    unsafe { install_vcall_leaf_pic(leaf_pic_ptr, tid, leaf) };
                                }
                                unsafe {
                                    frame_regs_mut(frame)[dst as usize] =
                                        AbiValue::from_i64(leaf.literal);
                                }
                                return 0;
                            } else if !leaf.is_nullary() && argc == 1 && !args_ptr.is_null() {
                                let arg_reg = unsafe { *args_ptr };
                                if let Some(&arg) = regs.get(arg_reg as usize) {
                                    if arg.tag == z42_abi::types::value_tag::I64
                                        && (dst as usize) < regs.len()
                                    {
                                        if let Some(tid) = unsafe {
                                            z42_rs::engine::layout::object_type_id(
                                                &rt.services.layout,
                                                receiver,
                                            )
                                        } {
                                            unsafe { install_vcall_leaf_pic(leaf_pic_ptr, tid, leaf) };
                                        }
                                        unsafe {
                                            frame_regs_mut(frame)[dst as usize] =
                                                AbiValue::from_i64(leaf.eval(arg.payload as i64));
                                        }
                                        return 0;
                                    }
                                }
                            }
                        }
                    } else if receiver.tag == z42_abi::types::value_tag::OBJECT
                        && !entry.core_vcall
                        && entry.param_count == argc + 1
                    {
                        let _pc = unsafe { TopPcGuard::new(rt, ctx, caller_offset) };
                        if !direct_ic_ptr.is_null() && entry.forward.is_none() {
                            if let Some(tid) = unsafe {
                                z42_rs::engine::layout::object_type_id(&rt.services.layout, receiver)
                            } {
                                if tid != rt.services.layout.unresolved_token {
                                    let barrier_ready = !entry.call_init_ready_ptr.is_null()
                                        && !entry.barrier_epoch_ptr.is_null()
                                        && unsafe {
                                            (*entry.call_init_ready_ptr).load(Ordering::Acquire)
                                                == (*entry.barrier_epoch_ptr).load(Ordering::Relaxed)
                                        };
                                    if !barrier_ready {
                                        let st = unsafe {
                                            (rt.services.dispatch.run_call_barriers)(
                                                ctx, rt.module, entry.func, 0,
                                            )
                                        };
                                        if st != ComponentStatus::OK {
                                            return 1;
                                        }
                                    }
                                    unsafe {
                                        publish_vcall_direct_ic(rt, ctx, entry, direct_ic_ptr, tid);
                                    }
                                }
                            }
                        }
                        let arg0_val = if argc == 1 && !args_ptr.is_null() {
                            regs.get(unsafe { *args_ptr } as usize).copied()
                        } else {
                            None
                        };
                        let args =
                            AbiCallArgs::receiver(receiver, regs.as_ptr(), regs.len(), args_ptr, argc);
                        let outcome =
                            unsafe { call_with_args(rt, ctx, entry, &args, AbiOpaqueSpan::EMPTY) };
                        let rc = outcome.store_into(unsafe { frame_regs_mut(frame) }, dst);
                        if rc == 0 && !field_expr_pic_ptr.is_null() {
                            if let Some(tid) = unsafe {
                                z42_rs::engine::layout::object_type_id(&rt.services.layout, receiver)
                            } {
                                if tid != rt.services.layout.unresolved_token {
                                    unsafe {
                                        try_publish_vcall_field_expr(
                                            &rt.services.layout,
                                            entry,
                                            tid,
                                            arg0_val,
                                            field_expr_pic_ptr,
                                        );
                                    }
                                }
                            }
                        }
                        return rc;
                    }
                }
            }
        }
    }
    unsafe {
        (rt.services.dispatch.vcall_frame)(
            frame, ctx, dst, obj, method_ptr, method_len, args_ptr, argc, ic_ptr, caller_offset,
        )
    }
}

/// Reuse an already compiled or integer-leaf target without bouncing through Core's
/// dispatch service. Only Core resolves cache misses and non-object receivers.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn jit_vcall(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
) -> u8 {
    unsafe {
        vcall_impl(
            frame,
            ctx,
            dst,
            obj,
            method_ptr,
            method_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
        )
    }
}

/// Slow path for inline `VCall` scalar-leaf PIC sites: dispatches normally and installs
/// any verified integer leaf into `leaf_pic_ptr` for subsequent inline execution.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn jit_vcall_leaf(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
) -> u8 {
    unsafe {
        vcall_impl(
            frame,
            ctx,
            dst,
            obj,
            method_ptr,
            method_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            leaf_pic_ptr,
            core::ptr::null(),
            core::ptr::null(),
        )
    }
}

/// Slow path for inline bimorphic `VCall` direct JIT-to-JIT dispatch sites: installs
/// integer leaves into `leaf_pic_ptr` (if non-null), pure field-expression leaves into
/// `field_expr_pic_ptr` (if non-null), and up to two non-leaf compiled targets keyed by
/// receiver `TypeId` into `direct_ic_ptr`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn jit_vcall_direct(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    obj: u32,
    method_ptr: *const u8,
    method_len: usize,
    args_ptr: *const u32,
    argc: usize,
    ic_ptr: *const c_void,
    caller_offset: u32,
    leaf_pic_ptr: *const core::sync::atomic::AtomicU64,
    direct_ic_ptr: *const JitVCallDirectIc,
    field_expr_pic_ptr: *const JitVCallFieldExprPic,
) -> u8 {
    unsafe {
        vcall_impl(
            frame,
            ctx,
            dst,
            obj,
            method_ptr,
            method_len,
            args_ptr,
            argc,
            ic_ptr,
            caller_offset,
            leaf_pic_ptr,
            direct_ic_ptr,
            field_expr_pic_ptr,
        )
    }
}

/// Slow path for inline direct-ctor `ObjNew` sites: delegates to `obj_new_frame`, then
/// installs the compiled constructor + site barrier pointers into `direct_ic_ptr` (with
/// one trailing register slot reserved to root the new instance across the constructor call).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn jit_obj_new_direct(
    frame: *mut NativeFrame,
    ctx: ThreadHandle,
    dst: u32,
    cls_ptr: *const u8,
    cls_len: usize,
    ctor_ptr: *const u8,
    ctor_len: usize,
    args_ptr: *const u32,
    argc: usize,
    type_args: *const c_void,
    site_ptr: *const c_void,
    ctor_known: u8,
    direct_ic_ptr: *const JitDirectCallIc,
) -> u8 {
    let rt = unsafe { jit_rt(ctx) };
    let rc = unsafe {
        (rt.services.object.obj_new_frame)(
            frame, ctx, dst, cls_ptr, cls_len, ctor_ptr, ctor_len, args_ptr, argc, type_args,
            site_ptr, ctor_known,
        )
    };
    if rc != 0 || direct_ic_ptr.is_null() {
        return rc;
    }
    let ic = unsafe { &*direct_ic_ptr };
    let mut req_len = ic.frame_len.load(Ordering::Relaxed) as usize;
    if ic.code_ptr.load(Ordering::Relaxed).is_null() {
        let mut ctor_id = u32::MAX;
        let mut ready_ptr: *const c_void = core::ptr::null();
        let mut epoch_ptr: *const c_void = core::ptr::null();
        let ok = unsafe {
            (rt.services.object.obj_new_direct_probe)(
                ctx,
                site_ptr,
                &mut ctor_id,
                &mut ready_ptr,
                &mut epoch_ptr,
            )
        };
        if ok == 0 && !ready_ptr.is_null() && !epoch_ptr.is_null() {
            if let Some(entry) = rt.peek_fn_by_id(ctor_id as usize) {
                if !entry.ptr.is_null() && argc + 1 == entry.param_count {
                    // +1 trailing slot keeps the newly allocated instance rooted even if the
                    // constructor body overwrites register 0 or stops using `this` before GC.
                    let needed = (entry.max_reg + 1).max(entry.param_count).max(1) + 1;
                    if let Ok(frame_len) = u32::try_from(needed) {
                        ic.func.store(entry.func.cast_mut(), Ordering::Relaxed);
                        ic.ready_ptr.store(ready_ptr.cast_mut(), Ordering::Relaxed);
                        ic.epoch_ptr.store(epoch_ptr.cast_mut(), Ordering::Relaxed);
                        ic.frame_len.store(frame_len, Ordering::Relaxed);
                        ic.expected_tid.store(0, Ordering::Relaxed);
                        ic.code_ptr.store(entry.ptr.cast_mut(), Ordering::Release);
                        req_len = needed;
                    }
                }
            }
        }
    }
    if req_len > 0 {
        if let Some(slab) = unsafe { rt.services.reg_slab(ctx) } {
            let hdr = unsafe { &*slab.slab_ptr };
            if hdr.cap == 0 {
                let _ = unsafe { (slab.push_chunk)(ctx, req_len) };
            }
        }
    }
    0
}

#[cfg(test)]
#[path = "call_tests.rs"]
mod tests;
