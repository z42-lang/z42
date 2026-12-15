/// JIT frame and compiled-entry types.
///
/// `JitFrame` is the runtime stack frame passed (as a raw pointer) to every
/// JIT-compiled function, next to the running thread's `VmContext`.
/// `FnEntry` is one compiled function as the shared JIT runtime
/// (`crate::components::bindings::state::JitRuntime`) hands it out.

use crate::metadata::Function;
use crate::object::Value;
use crate::vm::VmContext;
use crate::exec::args::CallArgs;

pub type JitFrame<'a> = z42_jit::client::frame::JitFrame<'a, VmContext>;

impl z42_jit::client::frame::Host for VmContext {
    type Value = Value;
    type Arguments<'a> = CallArgs<'a>;
    type Bindings<'m, 'r> = crate::exec::type_param_env::TypeParamEnv<'m, 'r>;
    type Pool = crate::exec::ThreadExecState;

    fn bindings<'m, 'r>(args: &'m [String], receiver: Option<&'r Value>) -> Self::Bindings<'m, 'r> {
        crate::exec::type_param_env::TypeParamEnv::new(args, receiver)
    }
    fn null() -> Value { Value::Null }
    fn values(&self, count: usize, args: &[Value]) -> Vec<Value> {
        self.exec().prepare_registers(count, CallArgs::Values(args))
            .expect("contiguous arguments have no register indices")
    }
    fn prepare(pool: &Self::Pool, count: usize, args: CallArgs<'_>) -> anyhow::Result<Vec<Value>> {
        pool.prepare_registers(count, args)
    }
    fn recycle(&self, regs: Vec<Value>) { self.exec().recycle_registers(regs); }
}

/// Byte offset of [`JitFrame::regs_ptr`] (loaded by every compiled prologue).
pub const JIT_FRAME_REGS_PTR_OFFSET: usize = std::mem::offset_of!(JitFrame, regs_ptr);
/// Byte offset of [`JitFrame::ret`] (stored by compiled `Ret %r`).
pub const JIT_FRAME_RET_OFFSET: usize = std::mem::offset_of!(JitFrame, ret);
/// Byte offset of [`JitFrame::has_ret`] (set to 1 by compiled `Ret %r`).
pub const JIT_FRAME_HAS_RET_OFFSET: usize = std::mem::offset_of!(JitFrame, has_ret);
const _: () = assert!(JIT_FRAME_REGS_PTR_OFFSET == 0, "regs_ptr must be JitFrame's first field");
const _: () = assert!(std::mem::size_of::<Value>() == 16 && JIT_FRAME_RET_OFFSET % 8 == 0,
    "Ret copies a Value as two aligned 8-byte words");

// ── FnEntry ──────────────────────────────────────────────────────────────────

/// A compiled native function entry inside the JIT module.
///
/// `Clone` (not `Copy`) because of the shared `owner_init` cell.
#[derive(Clone)]
pub struct FnEntry {
    /// Pointer to the native machine code of the function.
    pub ptr:     *const u8,
    /// Size of the register file needed by this function (`max_reg`).
    pub max_reg: usize,
    /// The function this code was compiled from — the `VmFrame` the call
    /// pushes points at it, stack traces derive name / file / line from it, and
    /// `jit_call`'s barriers read its name. Valid for the whole run: an entry
    /// function lives in the module, a lazily loaded one is kept alive by its
    /// `FuncTable` slot.
    pub func:    *const Function,
    /// The function's `owner_init` cell (shared, see `Function::owner_init`),
    /// so `jit_call`'s cctor barrier needs no name-based owner lookup.
    pub owner_init: crate::metadata::OwnerInitCell,
    /// `Some(fold token)` when the function is a pure `[Native]` extern wrapper
    /// (`exec::call::forward::forward_of`); the call helpers then skip the activation and
    /// dispatch the builtin directly (see [`crate::components::bindings::runtime::forward`]).
    pub forward: Option<u32>,
}

// Raw pointers — the code is owned by the VM's `JitRuntime` (which holds this
// entry), `func` by the module / `FuncTable`; both outlive every reader.
unsafe impl Send for FnEntry {}
unsafe impl Sync for FnEntry {}
