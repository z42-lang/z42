//! Shared activation records; raw function/register pointers live until the paired pop.
use std::cell::Cell;
use crate::object::Value;
use crate::metadata::Function;

/// One unified per-frame entry — single source of truth for
/// (a) GC root scanning, (b) stack-trace formatting, and (c) interp
/// `RefKind::Stack` cross-frame deref.
///
/// unify-frame-chain replaces three previously-parallel
/// vectors (`exec_stack`, `env_arena_stack`, `call_stack`) with a single
/// `Vec<VmFrame>`. Push and pop happen in lockstep — no caller can
/// "forget half" and leak a partial frame.
///
/// The frame is kept thin (40 B, no refcounted fields) because one is pushed
/// per call: it records only *which* function runs and *where* it is (`pc`).
/// The display name, file and line/column are derived from `func` when a
/// stack trace is built ([`VmFrame::snapshot`]), never on the call path.
///
/// # Safety / lifetime
///
/// `func` / `regs` are raw pointers. `regs` points into a `JitFrame` or
/// interp `Frame` on the Rust call stack; `func`
/// points at the executing `Function`, which the caller (interp) or the
/// JIT runtime (merged module or a lazily-loaded function kept
/// alive by its lazy slot) holds for at least the activation. All are valid
/// for the duration of the corresponding `exec_function` / native call —
/// RAII (`FrameGuard` for interp, `jit::runtime::invoke::enter_compiled` for JIT)
/// guarantees the pop runs before the owning frame's stack slot goes away.
///
/// `pc` is mutable via [`Cell`] so callers can stamp the current call-site
/// position just before invoking a callee, without re-borrowing the
/// surrounding `Vec<VmFrame>`.
#[repr(C)]
#[derive(Debug)]
pub struct VmFrame {
    /// The executing function — source of the frame's name, file and line table.
    pub func:      *const Function,
    /// Tagged pointer to the frame's register file:
    /// - bit 0 == 0: `*const Vec<Value>` (Core-owned frame, or null);
    /// - bit 0 == 1: `*const AbiRegBuffer` with tag bit set (C-ABI engine frame).
    /// Both targets have alignment >= 4, so bit 0 is always free and `VmFrame`
    /// stays at 40 bytes.
    pub regs:      *const Vec<Value>,
    /// add-offline-symbolication: packed code offset of the frame's current
    /// site, `Function::linear_offset(block, instr)` = `block << 16 | instr`.
    /// Stamped by the Call / VCall / CallIndirect sites and the throw path
    /// (both backends). [`PC_UNSET`] = never stamped. Line/column are resolved
    /// from it at snapshot time; a stripped frame (no line info) prints it as
    /// `+0x<offset>` — the offline-resolvable key for `z42d symbolicate`.
    pub pc:        Cell<u32>,
    /// Snapshot of `AbiFrameStack::arena_seq` when this frame was pushed.
    /// If unchanged at pop time, none of the four LIFO frame arenas grew during
    /// this activation so engines can pop inline without calling `FrameService::pop_frame`.
    pub(in crate::exec) arena_seq: u32,
    /// add-escape-analysis-stack-alloc: the per-context stack-arena lengths when
    /// this frame was pushed. `pop_frame` truncates the arena back to these,
    /// bulk-freeing this frame's stack-allocated objects/arrays (LIFO). Stamped
    /// by `push_frame` (not the `new()` call sites) → all frame kinds get it for
    /// free; JIT frames never stack-allocate so their truncate is a no-op.
    /// Arena slot indices are `u32`, so a length fits.
    pub(in crate::exec) stack_obj_base: u32,
    pub(in crate::exec) stack_arr_base: u32,
    /// add-struct-value-semantics: value-struct byte-arena length when this frame
    /// was pushed; `pop_frame` truncates back to it (LIFO-frees this frame's blobs).
    /// Stamped by `push_frame`.
    pub(in crate::exec) struct_base: u32,
    /// make-value-copy: transient-arena length when this frame was pushed; `pop_frame`
    /// truncates back to it (LIFO-frees this frame's Ref/PinnedView/StructRefHeap
    /// payloads). Stamped by `push_frame`.
    pub transient_base: u32,
}

const ABI_REGS_TAG: usize = z42_rs::engine::services::ABI_FRAME_REGS_TAG;
const ABI_NATIVE_TAG: usize = z42_rs::engine::services::ABI_FRAME_NATIVE_TAG;
const ABI_TAG_MASK: usize = ABI_REGS_TAG | ABI_NATIVE_TAG;
const _: () = assert!(core::mem::align_of::<Vec<Value>>() >= 4);
const _: () = assert!(core::mem::align_of::<z42_rs::engine::services::AbiRegBuffer>() >= 4);
const _: () = assert!(core::mem::align_of::<z42_rs::engine::layout::NativeFrame>() >= 4);
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    use z42_rs::engine::services::AbiVmFrame;
    assert!(size_of::<VmFrame>() == size_of::<AbiVmFrame>());
    assert!(align_of::<VmFrame>() == align_of::<AbiVmFrame>());
    assert!(offset_of!(VmFrame, func) == offset_of!(AbiVmFrame, func));
    assert!(offset_of!(VmFrame, regs) == offset_of!(AbiVmFrame, regs));
    assert!(offset_of!(VmFrame, pc) == offset_of!(AbiVmFrame, pc));
    assert!(offset_of!(VmFrame, arena_seq) == offset_of!(AbiVmFrame, arena_seq));
    assert!(offset_of!(VmFrame, stack_obj_base) == offset_of!(AbiVmFrame, stack_obj_base));
    assert!(offset_of!(VmFrame, stack_arr_base) == offset_of!(AbiVmFrame, stack_arr_base));
    assert!(offset_of!(VmFrame, struct_base) == offset_of!(AbiVmFrame, struct_base));
    assert!(offset_of!(VmFrame, transient_base) == offset_of!(AbiVmFrame, transient_base));
};

/// [`VmFrame::pc`] value of a frame that has not stamped a site yet.
pub const PC_UNSET: u32 = u32::MAX;

// SAFETY (add-multithreading-foundation Phase 3):
// `VmFrame` holds raw pointers (`func` / `regs`) valid for the
// frame's lifetime, which is enclosed by `FrameGuard` RAII / `enter_compiled`.
// The GC scanner is the only cross-thread reader (mark phase invoked from a
// possible GC worker thread); it only ever reads these pointers while the
// owning thread is paused at a safepoint. The `Cell<u32>` `pc` is covered by
// the same single-writer invariant.
unsafe impl Send for VmFrame {}
unsafe impl Sync for VmFrame {}

impl VmFrame {
    pub fn new(func: *const Function, regs: *const Vec<Value>) -> Self {
        debug_assert_eq!(regs.addr() & ABI_TAG_MASK, 0);
        Self {
            func, regs,
            pc: Cell::new(PC_UNSET),
            arena_seq: 0,
            // Arena bases are overwritten by push_frame.
            stack_obj_base: 0, stack_arr_base: 0,
            struct_base: 0, transient_base: 0,
        }
    }

    pub(crate) fn new_abi(
        func: *const Function,
        abi_regs: *const z42_rs::engine::services::AbiRegBuffer,
    ) -> Self {
        let tagged = if abi_regs.is_null() {
            std::ptr::null()
        } else {
            debug_assert_eq!(abi_regs.addr() & ABI_REGS_TAG, 0);
            abi_regs.cast::<Vec<Value>>().map_addr(|a| a | ABI_REGS_TAG)
        };
        Self {
            func,
            regs: tagged,
            pc: Cell::new(PC_UNSET),
            arena_seq: 0,
            stack_obj_base: 0,
            stack_arr_base: 0,
            struct_base: 0,
            transient_base: 0,
        }
    }

    /// Core-owned `*const Vec<Value>`, or null if this frame has no registers or
    /// is backed by an engine-owned `AbiRegBuffer`.
    #[cfg(test)]
    #[inline]
    pub(crate) fn regs_vec_ptr(&self) -> *const Vec<Value> {
        if (self.regs.addr() & ABI_REGS_TAG) != 0 {
            std::ptr::null()
        } else {
            self.regs
        }
    }

    /// Return raw `(ptr, len)` to this frame's live register buffer, handling both
    /// Core `Vec<Value>` frames and C-ABI engine `AbiRegBuffer` / `NativeFrame` frames.
    ///
    /// # Safety
    /// Caller must hold owner-thread access while the owning activation remains alive.
    #[inline]
    pub(crate) unsafe fn regs_ptr_len(&self) -> (*mut Value, usize) {
        let raw = self.regs;
        if raw.is_null() {
            return (std::ptr::null_mut(), 0);
        }
        if (raw.addr() & ABI_REGS_TAG) != 0 {
            let abi_ptr = raw
                .map_addr(|a| a & !ABI_TAG_MASK)
                .cast::<z42_rs::engine::services::AbiRegBuffer>();
            let buf = unsafe { &*abi_ptr };
            if !buf.ptr.is_null() && buf.len > 0 {
                return (buf.ptr.cast::<Value>(), buf.len);
            }
            return (std::ptr::null_mut(), 0);
        }
        let vec = unsafe { &mut *raw.cast_mut() };
        (vec.as_mut_ptr(), vec.len())
    }

    /// Borrow this frame's live register slice for GC root scanning.
    ///
    /// # Safety
    /// Caller must hold owner-thread access or a GC safepoint pause while the
    /// owning activation remains alive.
    #[inline]
    pub(crate) unsafe fn regs_slice(&self) -> &[Value] {
        let (ptr, len) = unsafe { self.regs_ptr_len() };
        if ptr.is_null() || len == 0 {
            &[]
        } else {
            // SAFETY: `AbiValue` is asserted bit-identical in size/alignment/layout to `Value`.
            unsafe { std::slice::from_raw_parts(ptr, len) }
        }
    }

    /// Visit GC root slots of this frame. For `Normal` JIT activations tagged with
    /// [`ABI_NATIVE_TAG`] whose `Function::jit_gc_root_mask() != [u64::MAX; 2]` and `len <= 128`,
    /// only register indices whose bit is set are visited, skipping uninitialized slots.
    ///
    /// # Safety
    /// Same contract as [`Self::regs_slice`].
    #[inline]
    pub(crate) unsafe fn visit_gc_roots(&self, mut visit: impl FnMut(&Value)) {
        let raw = self.regs;
        if (raw.addr() & ABI_TAG_MASK) == ABI_TAG_MASK && !self.func.is_null() {
            let [m0, m1] = unsafe { (*self.func).jit_gc_root_mask() };
            if (m0 & m1) != u64::MAX {
                let slice = unsafe { self.regs_slice() };
                if slice.len() <= 128 {
                    let mut lo = m0;
                    while lo != 0 {
                        let r = lo.trailing_zeros() as usize;
                        if r < slice.len() {
                            visit(&slice[r]);
                        }
                        lo &= lo - 1;
                    }
                    let mut hi = m1;
                    while hi != 0 {
                        let r = 64 + hi.trailing_zeros() as usize;
                        if r < slice.len() {
                            visit(&slice[r]);
                        }
                        hi &= hi - 1;
                    }
                    return;
                }
            }
        }
        for value in unsafe { self.regs_slice() } {
            visit(value);
        }
    }

    /// The executing function.
    #[inline]
    pub fn func(&self) -> &Function {
        // SAFETY: see the type-level note — `func` outlives the frame.
        unsafe { &*self.func }
    }

    /// Source `(line, column)` of the frame's current site, `(0, 0)` when no
    /// site was stamped or the function carries no line info. No allocation
    /// (the crash-signal handler calls it).
    pub fn line_col(&self) -> (u32, u32) {
        let pc = self.pc.get();
        if pc == PC_UNSET { return (0, 0); }
        crate::zpkg::debug::resolve_line(self.func().line_table(), pc >> 16, pc & 0xffff)
    }


}

