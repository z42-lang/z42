//! Core-side frame activation, safepoint, exception, and debugger probe service table.

use core::ffi::c_void;

use crate::component::{ApiHeader, ComponentInterface, ComponentStatus, InterfaceId};
use crate::types::{AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ModuleHandle, ThreadHandle};

/// Raw register buffer view pinned by an engine activation frame.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiRegBuffer {
    pub ptr: *mut AbiValue,
    pub len: usize,
    pub cap: usize,
}

impl AbiRegBuffer {
    pub const EMPTY: Self = Self {
        ptr: core::ptr::null_mut(),
        len: 0,
        cap: 0,
    };
}

/// Core-side frame activation, safepoint, exception, telemetry,
/// and debugger probe primitives.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FrameService {
    pub header: ApiHeader,
    /// Enrol an active frame as GC root + stack-trace row.
    /// `regs_buf` must remain pinned at its address until the paired `pop_frame`.
    pub push_frame: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        regs_buf: *const AbiRegBuffer,
    ) -> ComponentStatus,
    /// Remove the innermost frame from the GC root stack and truncate frame arenas.
    pub pop_frame: unsafe extern "C" fn(thread: ThreadHandle),
    /// Stamp the innermost frame's packed code offset (`block << 16 | instr`).
    pub set_top_frame_pc: unsafe extern "C" fn(thread: ThreadHandle, pc: u32),
    /// Allocate the next non-zero frame arena staleness-guard id on this thread.
    pub next_frame_id: unsafe extern "C" fn(thread: ThreadHandle) -> u32,
    /// Poll safepoint slow path (when inline `safepoint_skip` reaches 0).
    pub check_safepoint_slow: unsafe extern "C" fn(thread: ThreadHandle),
    /// Record fatal native stack overflow and install the error message on this thread.
    pub report_stack_overflow: unsafe extern "C" fn(thread: ThreadHandle),
    /// Record a fatal internal VM error message and set pending exception string.
    pub report_internal_error: unsafe extern "C" fn(thread: ThreadHandle, msg: AbiStr),
    /// Record an illegal async suspension in a non-suspendable context (`context` e.g. `"constructor"`).
    pub reject_suspension: unsafe extern "C" fn(thread: ThreadHandle, context: AbiStr),
    /// Raise a managed `DivideByZeroException` into this thread's pending exception slot.
    pub raise_divide_by_zero: unsafe extern "C" fn(thread: ThreadHandle, module: ModuleHandle, is_rem: u8),
    /// Return `1` if the active top frame's static IR register type for `reg` is `U64`, `0` otherwise.
    pub top_frame_reg_is_u64: unsafe extern "C" fn(thread: ThreadHandle, reg: u32) -> u8,
    /// Return `1` if a fatal VM error is pending on this thread, `0` otherwise.
    pub is_fatal: unsafe extern "C" fn(thread: ThreadHandle) -> u8,
    /// Store a pending managed exception on this thread.
    pub set_exception: unsafe extern "C" fn(thread: ThreadHandle, exc: AbiValue),
    /// Take the pending managed exception (`1` + writes `out_exc`, or `0` if none).
    pub take_exception:
        unsafe extern "C" fn(thread: ThreadHandle, out_exc: *mut AbiValue) -> u8,
    /// Record a managed throw at `throw_offset` (stack trace capture) and store pending exception.
    pub record_throw: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        exc: AbiValue,
        throw_offset: u32,
    ),
    /// Take the pending exception, record catch telemetry, and write the caught value (or `Null`).
    pub install_catch: unsafe extern "C" fn(
        thread: ThreadHandle,
        frames_unwound: u32,
        out_exc: *mut AbiValue,
    ),
    /// Check whether the pending exception matches `target` (`1` = match, `0` = no match).
    pub match_catch_type: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        target: AbiStr,
        key_ptr: *const c_void,
        mta: AbiOpaqueSpan,
        recv0: *const AbiValue,
    ) -> u8,
    /// Record optimizing-engine compile counts and microsecond duration on this thread's counter shard.
    pub record_compile_stats:
        unsafe extern "C" fn(thread: ThreadHandle, compiled_delta: u64, elapsed_us: u64),
    /// Probe attached debugger at `(block, instr)` when debugging is active.
    pub probe_debugger: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        block: u32,
        instr: u32,
    ),
    /// Combined baseline-frame prologue: stamps `caller_pc` (when `!= u32::MAX`) onto the
    /// caller's top frame, pushes the callee frame, checks the native stack guard, and probes
    /// whether a debugger is active (writing `out_dbg_depth` if active).
    /// Returns `0` = ok (no debugger), `1` = ok (debugger active), `2` = stack overflow
    /// (frame was pushed and must still be popped), `3` = invalid argument.
    pub enter_interp_frame: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        regs_buf: *const AbiRegBuffer,
        caller_pc: u32,
        out_dbg_depth: *mut usize,
    ) -> u8,
    /// Populate managed stack trace on a thrown exception object (idempotent).
    pub populate_stack_trace: unsafe extern "C" fn(
        thread: ThreadHandle,
        module: ModuleHandle,
        exc: AbiValue,
    ),
    /// Pair of `enter_interp_frame` when it returned `1`; calls `execution_finished` when `depth == 1`.
    pub debugger_leave: unsafe extern "C" fn(thread: ThreadHandle, depth: usize),
    /// Format an internal error with source location `(func, block, instr)` into the thread's pending fatal error.
    pub locate_error: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        block: u32,
        instr: u32,
        msg: AbiStr,
    ),
    /// Capture an async suspension frame (`__async_suspend` when `is_await_task == 0`, `__await_task` when `!= 0`).
    pub capture_suspend: unsafe extern "C" fn(
        thread: ThreadHandle,
        func: FuncHandle,
        block: u32,
        instr: u32,
        dst: u32,
        is_await_task: u8,
        args_ptr: *const u32,
        args_len: usize,
        regs_ptr: *const AbiValue,
        regs_len: usize,
        mta: AbiOpaqueSpan,
    ) -> ComponentStatus,
    /// Push or initialize a contiguous per-thread register-slab chunk with at least `min_slots`
    /// slots. Returns `0` when the base chunk was initialized (kept hot across top-level calls;
    /// caller must NOT call `pop_reg_slab_chunk`), `1` when an overflow chunk was stacked above
    /// an active chunk (caller MUST call `pop_reg_slab_chunk` on exit), or `2` on invalid thread.
    pub push_reg_slab_chunk: unsafe extern "C" fn(thread: ThreadHandle, min_slots: usize) -> u8,
    /// Restore the previous register-slab chunk stacked by `push_reg_slab_chunk` (return code `1`).
    pub pop_reg_slab_chunk: unsafe extern "C" fn(thread: ThreadHandle),
}
unsafe impl ComponentInterface for FrameService {
    const ID: InterfaceId = InterfaceId::from_ascii(b"z42.svc.frame.v1");
    const VERSION: u32 = 5;
}

