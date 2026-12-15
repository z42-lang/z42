//! Native activation layout shared with generated code.
pub trait Host {
    type Value: Copy;
    type Arguments<'a>;
    type Bindings<'m, 'r>;
    type Pool;
    fn bindings<'m, 'r>(args: &'m [String], receiver: Option<&'r Self::Value>) -> Self::Bindings<'m, 'r>;
    fn null() -> Self::Value;
    fn values(&self, count: usize, args: &[Self::Value]) -> Vec<Self::Value>;
    fn prepare(pool: &Self::Pool, count: usize, args: Self::Arguments<'_>) -> anyhow::Result<Vec<Self::Value>>;
    fn recycle(&self, regs: Vec<Self::Value>);
}

/// Runtime stack frame for a JIT-compiled function.
/// Pure register machine — all variables use integer register IDs, no named slots.
///
/// `#[repr(C)]` because compiled code reads and writes two fields at fixed
/// offsets: the prologue loads `regs_ptr` (`JIT_FRAME_REGS_PTR_OFFSET`, pinned
/// to 0) and `Ret %r` stores into `ret` / `has_ret` (`JIT_FRAME_RET_OFFSET`,
/// `JIT_FRAME_HAS_RET_OFFSET`). Neither goes through a helper call.
#[repr(C)]
pub struct JitFrame<'a, H: Host> {
    /// `regs.as_mut_ptr()`, set by every constructor once `regs` is sized. The
    /// register file is never resized while the frame exists (sized to the
    /// function's `max_reg + 1` up front; JIT code and helpers only index it —
    /// and the one cross-frame resize, `exec::ops::references::store_thru_ref`, can't
    /// reach a JIT frame: `LoadLocalAddr` is JIT-unsupported, and a slot index
    /// is always `<= max_reg` anyway), so the buffer never moves and this stays
    /// valid until [`JitFrame::recycle`] hands `regs` back to the pool. Moving the
    /// `JitFrame` itself doesn't move the heap buffer.
    pub regs_ptr: *mut H::Value,
    /// Return value, written by compiled code at `Ret %r` (a 16-byte copy of the
    /// register slot — `H::Value` is `Copy`, no refcount / barrier). Meaningful only
    /// when `has_ret != 0`. Not a GC root: nothing reaches a safepoint between
    /// the store and `enter_compiled` taking it out.
    pub ret: H::Value,
    /// `1` once `Ret %r` stored `ret`; stays `0` for a void `Ret` — the
    /// `Returned(None)` vs `Returned(Some(Null))` distinction.
    pub has_ret: u8,
    /// Register file indexed by SSA register number.
    pub regs: Vec<H::Value>,
    /// This activation's id for arena slots it allocates (struct values),
    /// `0` until taken: `struct_ops::frame_id_of` takes one from
    /// `ThreadExecState::next_frame_id()` on first use, and an OSR hand-off inherits
    /// the interp frame's (taken or `0`). The id keys the arena staleness guard
    /// exactly like an interp frame's; the arena's LIFO truncation is driven by
    /// the `VmFrame` bases (push/pop_frame), not by the id.
    pub frame_id: u32,
    /// Bound method type arguments, borrowed for this synchronous activation.
    pub method_type_args: &'a [String],
}

impl<'a, H: Host> JitFrame<'a, H> {
    /// Bind at execution time: the same compiled entry serves many instantiations.
    #[inline]
    pub fn type_param_env(&self) -> H::Bindings<'a, '_> {
        H::bindings(self.method_type_args, self.regs.first())
    }

    /// Allocate a new frame with `max_reg + 1` register slots from `vm`'s register
    /// pool (all `Null`). The first `args.len()` registers are initialised with
    /// the call arguments.
    pub fn new(vm: &H, max_reg: usize, args: &[H::Value]) -> Self {
        Self::with_regs(vm.values(max_reg + 1, args))
    }

    /// add-osr-loop-tiering: build a JitFrame from an interpreter frame's live
    /// register file at an OSR hand-off. Interp and JIT share the exact same
    /// register model (`Vec<H::Value>` indexed by IR reg number), so this is a straight
    /// copy of the live state — the native OSR entry resumes the hot loop reading
    /// these values back through `regs_base`. Sized to the JIT function's
    /// `max_reg + 1`; interp slots beyond that are dropped (same function → same
    /// max_reg), missing ones stay `Null`.
    pub fn from_interp_regs(vm: &H, interp_regs: &[H::Value], max_reg: usize) -> Self {
        Self::new(vm, max_reg, interp_regs)
    }

    /// Fill a native frame directly from borrowed inputs, before publishing it.
    #[inline]
    pub fn prepare(
        exec: &H::Pool, max_reg: usize, args: H::Arguments<'_>,
    ) -> anyhow::Result<Self> {
        H::prepare(exec, max_reg + 1, args).map(Self::with_regs)
    }

    /// Wrap an already-sized, already-filled register file. `regs` must not be
    /// resized afterwards (see [`JitFrame::regs_ptr`]).
    #[inline]
    fn with_regs(mut regs: Vec<H::Value>) -> Self {
        JitFrame {
            regs_ptr: regs.as_mut_ptr(), ret: H::null(), has_ret: 0,
            regs, frame_id: 0, method_type_args: &[],
        }
    }

    /// The value `Ret %r` stored, or `None` after a void `Ret`.
    #[inline]
    pub fn take_ret(&self) -> Option<H::Value> {
        if self.has_ret != 0 { Some(self.ret) } else { None }
    }

    /// Hand the register file back to `vm`'s pool once the frame is popped.
    pub fn recycle(self, vm: &H) {
        vm.recycle(self.regs);
    }
}
