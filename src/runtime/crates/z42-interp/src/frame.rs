//! Interpreter activation records. The host supplies reusable registers,
//! reference kinds and the bindings for a particular value representation.
pub trait Pool {
    type Value: Copy;
    type Reference;
    type Error;
    type Bindings<'m, 'r>;
    fn bindings<'m, 'r>(args: &'m [String], receiver: Option<&'r Self::Value>) -> Self::Bindings<'m, 'r>;
    fn values(&self, count: usize, args: &[Self::Value]) -> Vec<Self::Value>;
    fn gather(&self, count: usize, receiver: Option<Self::Value>, regs: &[Self::Value], indices: &[u32])
        -> Result<Vec<Self::Value>, Self::Error>;
    fn next_frame_id(&self) -> u32;
    fn null() -> Self::Value;
    fn undefined(reg: u32) -> Self::Error;
}

pub struct Frame<'args, P: Pool> {
    pub regs: Vec<P::Value>,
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
    pub ref_writebacks: Vec<(u32, P::Reference)>,
    /// add-osr-loop-tiering: loop back-edges taken in THIS activation. When it
    /// reaches `JitRuntime::osr_threshold` (jit mode only), the running loop is
    /// hot enough to hand off to native code (OSR). Per-activation (reset each
    /// `Frame::new*`) so "called once, loops a lot" upgrades while "called a lot,
    /// loops a little" does not (that's the call-count path's job).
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

impl<'args, P: Pool> Frame<'args, P> {
    /// What this activation binds the type-parameter markers of its body to
    /// (`$mta:N` → `method_type_args`, `$cta:N@Owner` → the receiver in reg 0).
    pub fn type_param_env(&self) -> P::Bindings<'args, '_> {
        P::bindings(self.method_type_args, self.regs.first())
    }

    /// A frame whose first registers are `args`. The register file comes from
    /// the context's execution state; unused slots are `Null`. The
    /// frame's frame guard hands it back after popping the frame. A `Frame`
    /// dropped without ever being entered just frees it.
    #[inline]
    pub fn new(exec: &P, args: &[P::Value], max_reg: u32) -> Self {
        Self::from_registers(exec.values(args.len().max(max_reg as usize), args))
    }

    #[inline]
    pub fn new_from_regs(
        exec: &P, regs: &[P::Value], indices: &[u32], max_reg: u32,
    ) -> Result<Self, P::Error> {
        exec.gather(indices.len().max(max_reg as usize), None, regs, indices).map(Self::from_registers)
    }

    #[inline]
    pub fn new_from_receiver_regs(
        exec: &P, receiver: &P::Value, regs: &[P::Value], indices: &[u32], max_reg: u32,
    ) -> Result<Self, P::Error> {
        exec.gather((indices.len() + 1).max(max_reg as usize), Some(*receiver), regs, indices).map(Self::from_registers)
    }

    #[inline(always)]
    fn from_registers(regs: Vec<P::Value>) -> Self {
        Frame {
            regs,
            ref_writebacks: Vec::new(),
            back_edge_count: 0,
            id: std::cell::Cell::new(0),
            method_type_args: &[],
        }
    }

    /// This frame's id, taken from `exec` the first time it is asked for. Ask
    /// only when tagging a new arena slot / handle with it.
    #[inline]
    pub fn frame_id(&self, exec: &P) -> u32 {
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
    pub fn frame_id_if_taken(&self) -> u32 {
        self.id.get()
    }

    /// Write a register. The frame is pre-sized to `max_reg` at construction, so
    /// the in-bounds path is overwhelmingly hot — keep it inlinable into the exec
    /// loop (this is one of the two hottest interp functions, per profiling). The
    /// grow path (a reg beyond the pre-sized file, e.g. hand-built test functions)
    /// is `#[cold]` + out-of-line so it doesn't bloat the hot path.
    #[inline(always)]
    pub fn set(&mut self, reg: u32, val: P::Value) {
        let idx = reg as usize;
        if idx < self.regs.len() {
            self.regs[idx] = val;
        } else {
            self.set_grow(idx, val);
        }
    }

    #[cold]
    #[inline(never)]
    fn set_grow(&mut self, idx: usize, val: P::Value) {
        self.regs.resize(idx + 1, P::null());
        self.regs[idx] = val;
    }

    /// Read the raw register. Function entry handles ref parameter copy-in.
    #[inline(always)]
    pub fn get(&self, reg: u32) -> Result<&P::Value, P::Error> {
        let idx = reg as usize;
        if idx < self.regs.len() {
            Ok(&self.regs[idx])
        } else {
            Err(P::undefined(reg))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestPool;
    impl Pool for TestPool {
        type Value = u32;
        type Reference = ();
        type Error = u32;
        type Bindings<'m, 'r> = Option<u32>;
        fn bindings<'m, 'r>(_: &'m [String], receiver: Option<&'r u32>) -> Option<u32> {
            receiver.copied()
        }
        fn values(&self, count: usize, args: &[u32]) -> Vec<u32> {
            let mut values = vec![0; count];
            values[..args.len()].copy_from_slice(args);
            values
        }
        fn gather(&self, count: usize, receiver: Option<u32>, regs: &[u32], indices: &[u32])
            -> Result<Vec<u32>, u32> {
            let mut args: Vec<_> = receiver.into_iter().collect();
            for &index in indices {
                args.push(*regs.get(index as usize).ok_or(index)?);
            }
            Ok(self.values(count, &args))
        }
        fn next_frame_id(&self) -> u32 { 1 }
        fn null() -> u32 { 0 }
        fn undefined(reg: u32) -> u32 { reg }
    }

    #[test]
    fn receiver_and_indexed_args_survive_undersized_register_hint() {
        let mut frame = Frame::new_from_receiver_regs(&TestPool, &7, &[11, 12], &[1, 0], 1).unwrap();
        assert_eq!(frame.regs, [7, 12, 11]);
        assert_eq!(frame.type_param_env(), Some(7));
        assert_eq!(frame.get(4), Err(4));
        frame.set(4, 99);
        assert_eq!(frame.regs, [7, 12, 11, 0, 99]);
        assert!(matches!(Frame::new_from_regs(&TestPool, &[11], &[1], 4), Err(1)));
    }
}
