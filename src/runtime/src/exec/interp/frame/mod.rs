//! Interpreter register frames and ref writeback bookkeeping.
//! Reference location access is owned by the shared execution operations.

use crate::exec::{args::CallArgs, ThreadExecState};
use crate::object::Value;
use anyhow::Result;

pub(crate) struct Frame<'args> {
    pub regs: Vec<Value>,
    /// Spec impl-ref-out-in-runtime (Decision R2 architecture E):
    /// `(param_reg, original_ref_kind)` pairs. When the function was called
    /// with a `ref`/`out`/`in` argument, the entry path deref'd the Ref
    /// (storing the underlying value into `regs[param_reg]` so all
    /// instruction handlers see a normal value) and stashed the original
    /// `RefKind` here. At function exit, every entry's final `regs[param_reg]`
    /// value is stored back through the corresponding Ref to the caller's
    /// lvalue. Net semantic: caller sees the post-call value of its
    /// `ref`/`out` lvalue, identical to true cross-frame refs but without
    /// requiring 80+ instruction handlers to be deref-aware.
    pub ref_writebacks: Vec<(u32, crate::object::RefKind)>,
    /// add-osr-loop-tiering: loop back-edges taken in THIS activation. When it
    /// reaches `JitRuntime::osr_threshold` (jit mode only), the running loop is
    /// hot enough to hand off to native code (OSR). Per-activation (reset each
    /// `Frame::new*`) so "called once, loops a lot" upgrades while "called a lot,
    /// loops a little" does not (that's the call-count path's job).
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub back_edge_count: u32,
    /// This activation's id, taken lazily (see [`Frame::frame_id`]); `0` until
    /// then. `ObjNew`/`ArrayNew` with `stack_alloc`, `Ref`s, `PinnedView`s
    /// and struct values tag their arena slots with it, and the
    /// handle carries it, so a stale access (after this frame truncated the
    /// arena) is caught by the id mismatch. Most frames never allocate there and
    /// never take one.
    id: std::cell::Cell<u32>,
    /// add-generic-methods: resolved concrete FQ type-argument names for the
    /// generic method call that created this frame (from `CallInsn::method_type_args`).
    /// Empty for non-generic calls. Read by `MethodTypeArg` / `MethodDefault` in the
    /// body to materialize `typeof(T)` / `new T()` / `default(T)`. Mirrors the
    /// class-level `Object.type_args` carrier, but on the frame (static methods have
    /// no `this`). The caller keeps the instruction or resolved arguments alive
    /// for the duration of the activation.
    pub method_type_args: &'args [String],
}

impl<'args> Frame<'args> {
    /// What this activation binds the type-parameter markers of its body to
    /// (`$mta:N` → `method_type_args`, `$cta:N@Owner` → the receiver in reg 0).
    pub(crate) fn type_param_env(&self) -> crate::exec::type_param_env::TypeParamEnv<'_, '_> {
        crate::exec::type_param_env::TypeParamEnv::new(self.method_type_args, self.regs.first())
    }

    /// A frame whose first registers are `args`. The register file comes from
    /// the context's execution state; unused slots are `Null`. The
    /// frame's [`FrameGuard`] hands it back after popping the frame. A `Frame`
    /// dropped without ever being entered just frees it.
    #[inline]
    pub fn new(exec: &ThreadExecState, args: &[Value], max_reg: u32) -> Self {
        Self::prepare(exec, max_reg, args.len(), CallArgs::Values(args))
            .expect("contiguous arguments have no register indices")
    }

    #[inline]
    pub fn new_from_regs(
        exec: &ThreadExecState, regs: &[Value], indices: &[u32], max_reg: u32,
    ) -> Result<Self> {
        Self::prepare(exec, max_reg, indices.len(), CallArgs::Registers { regs, indices })
    }

    #[inline]
    pub fn new_from_receiver_regs(
        exec: &ThreadExecState, receiver: &Value, regs: &[Value], indices: &[u32], max_reg: u32,
    ) -> Result<Self> {
        Self::prepare(exec, max_reg, indices.len() + 1, CallArgs::Receiver { receiver: *receiver, regs, indices })
    }

    #[inline(always)]
    fn prepare(exec: &ThreadExecState, max_reg: u32, count: usize, args: CallArgs<'_>) -> Result<Self> {
        let need = count.max(max_reg as usize);
        let regs = exec.prepare_registers(need, args)?;
        #[cfg(test)]
        super::call_probe::frame(count, need);
        Ok(Frame {
            regs,
            ref_writebacks: Vec::new(),
            back_edge_count: 0,
            id: std::cell::Cell::new(0),
            method_type_args: &[],
        })
    }

    /// This frame's id, taken from `exec` the first time it is asked for. Ask
    /// only when tagging a new arena slot / handle with it.
    #[inline]
    pub fn frame_id(&self, exec: &ThreadExecState) -> u32 {
        let id = self.id.get();
        if id != 0 {
            return id;
        }
        let id = exec.next_frame_id();
        self.id.set(id);
        id
    }

    /// The id as it stands, `0` if none was taken yet (OSR hands it on as is).
    #[inline]
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    pub fn frame_id_if_taken(&self) -> u32 {
        self.id.get()
    }

    /// Write a register. The frame is pre-sized to `max_reg` at construction, so
    /// the in-bounds path is overwhelmingly hot — keep it inlinable into the exec
    /// loop (this is one of the two hottest interp functions, per profiling). The
    /// grow path (a reg beyond the pre-sized file, e.g. hand-built test functions)
    /// is `#[cold]` + out-of-line so it doesn't bloat the hot path.
    #[inline]
    pub fn set(&mut self, reg: u32, val: Value) {
        let idx = reg as usize;
        if idx < self.regs.len() {
            self.regs[idx] = val;
        } else {
            self.set_grow(idx, val);
        }
    }

    #[cold]
    #[inline(never)]
    fn set_grow(&mut self, idx: usize, val: Value) {
        self.regs.resize(idx + 1, Value::Null);
        self.regs[idx] = val;
    }

    /// Read the raw register. Function entry handles ref parameter copy-in.
    #[inline(always)]
    pub fn get(&self, reg: u32) -> Result<&Value> {
        let idx = reg as usize;
        if idx < self.regs.len() {
            Ok(&self.regs[idx])
        } else {
            anyhow::bail!("undefined register %{reg}")
        }
    }
}

#[cfg(all(test, z42_test_facade))]
#[path = "frame_tests.rs"]
mod frame_tests;
