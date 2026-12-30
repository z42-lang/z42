//! Core-side frame activation, safepoint, exception, and debugger probe service table.

use core::ffi::c_void;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus, InterfaceId};
use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiValue, FuncHandle, ModuleHandle, ThreadHandle};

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

/// Tag bit set on [`AbiVmFrame::regs`] when pointing at an engine-owned `*const AbiRegBuffer`
/// (bit 0 == 0 indicates a Core-owned `*const Vec<Value>` or null).
pub const ABI_FRAME_REGS_TAG: usize = 1;
/// Additional tag bit combined with [`ABI_FRAME_REGS_TAG`] when the pointer addresses a full
/// [`crate::engine::layout::NativeFrame`] (whose offset `0` is `regs: AbiRegBuffer` and whose
/// `gc_root_mask` selects which registers GC root scanning visits).
pub const ABI_FRAME_NATIVE_TAG: usize = 2;

/// Pure `#[repr(C)]` mirror of Core `VmFrame` (40 bytes on 64-bit, 8-byte aligned).
///
/// Arena bases (`stack_obj_base`/`stack_arr_base` at offset 24 and `struct_base`/`transient_base`
/// at offset 32) are 8-byte aligned so inline pushes copy all four bases in two 64-bit stores.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiVmFrame {
    pub func: FuncHandle,
    pub regs: *const c_void,
    pub pc: u32,
    pub arena_seq: u32,
    pub stack_obj_base: u32,
    pub stack_arr_base: u32,
    pub struct_base: u32,
    pub transient_base: u32,
}

impl AbiVmFrame {
    pub const SIZE: usize = core::mem::size_of::<Self>();
    pub const FUNC_OFFSET: i32 = core::mem::offset_of!(Self, func) as i32;
    pub const REGS_OFFSET: i32 = core::mem::offset_of!(Self, regs) as i32;
    pub const PC_OFFSET: i32 = core::mem::offset_of!(Self, pc) as i32;
    pub const ARENA_SEQ_OFFSET: i32 = core::mem::offset_of!(Self, arena_seq) as i32;
    pub const BASES0_OFFSET: i32 = core::mem::offset_of!(Self, stack_obj_base) as i32;
    pub const BASES1_OFFSET: i32 = core::mem::offset_of!(Self, struct_base) as i32;
}

/// Pure `#[repr(C)]` owner-thread call-frame stack header embedded inside Core's `FrameStack`
/// (exposed at `VmLayout::vm_frame_stack_offset`).
///
/// Enables engines (`z42-jit`, `z42-interp`) and JIT-compiled direct call fast paths to stamp
/// `pc`, push nested frames (`len > 0 && len < cap`), and pop arena-clean nested frames
/// (`len > 1 && arena_seq == popped.arena_seq`) inline without crossing `FrameService`.
/// Bottom frames (`len == 0` push / `len <= 1` pop), capacity growth (`len == cap`),
/// and arena-dirty pops always delegate to `FrameService`.
#[repr(C)]
pub struct AbiFrameStack {
    pub ptr: *mut AbiVmFrame,
    pub len: usize,
    pub cap: usize,
    pub depth: core::sync::atomic::AtomicUsize,
    pub stack_obj_base: u32,
    pub stack_arr_base: u32,
    pub struct_base: u32,
    pub transient_base: u32,
    pub arena_seq: u32,
    pub _pad: u32,
}

impl AbiFrameStack {
    pub const EMPTY: Self = Self {
        ptr: core::ptr::null_mut(),
        len: 0,
        cap: 0,
        depth: core::sync::atomic::AtomicUsize::new(0),
        stack_obj_base: 0,
        stack_arr_base: 0,
        struct_base: 0,
        transient_base: 0,
        arena_seq: 0,
        _pad: 0,
    };

    pub const PTR_OFFSET: i32 = core::mem::offset_of!(Self, ptr) as i32;
    pub const LEN_OFFSET: i32 = core::mem::offset_of!(Self, len) as i32;
    pub const CAP_OFFSET: i32 = core::mem::offset_of!(Self, cap) as i32;
    pub const DEPTH_OFFSET: i32 = core::mem::offset_of!(Self, depth) as i32;
    pub const BASES0_OFFSET: i32 = core::mem::offset_of!(Self, stack_obj_base) as i32;
    pub const BASES1_OFFSET: i32 = core::mem::offset_of!(Self, struct_base) as i32;
    pub const ARENA_SEQ_OFFSET: i32 = core::mem::offset_of!(Self, arena_seq) as i32;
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
        req: *const AbiCaptureSuspendReq,
    ) -> ComponentStatus,
    /// Push or initialize a contiguous per-thread register-slab chunk with at least `min_slots`
    /// slots. Returns `0` when the base chunk was initialized (kept hot across top-level calls;
    /// caller must NOT call `pop_reg_slab_chunk`), `1` when an overflow chunk was stacked above
    /// an active chunk (caller MUST call `pop_reg_slab_chunk` on exit), or `2` on invalid thread.
    pub push_reg_slab_chunk: unsafe extern "C" fn(thread: ThreadHandle, min_slots: usize) -> u8,
    /// Restore the previous register-slab chunk stacked by `push_reg_slab_chunk` (return code `1`).
    pub pop_reg_slab_chunk: unsafe extern "C" fn(thread: ThreadHandle),
    /// Publish the 128-bit GC root mask `[mask_lo, mask_hi]` computed for `Normal` JIT activations
    /// of `func` (`[u64::MAX; 2]` scans all `0..len`).
    pub set_jit_gc_root_mask: unsafe extern "C" fn(func: FuncHandle, mask_lo: u64, mask_hi: u64),
}

/// Request descriptor for [`FrameService::capture_suspend`], fitting the `extern "C"` call into 3 registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiCaptureSuspendReq {
    pub block: u32,
    pub instr: u32,
    pub dst: u32,
    pub is_await_task: u8,
    pub _pad: [u8; 3],
    pub args_ptr: *const u32,
    pub args_len: usize,
    pub regs_ptr: *const AbiValue,
    pub regs_len: usize,
    pub mta: AbiOpaqueSpan,
    pub refs: *const z42_abi::types::AbiRefWriteback,
    pub refs_len: usize,
}

unsafe impl ComponentInterface for FrameService {
    const ID: InterfaceId = InterfaceId::from_ascii(b"z42.svc.frame.v1");
    const VERSION: u32 = 7;
}

