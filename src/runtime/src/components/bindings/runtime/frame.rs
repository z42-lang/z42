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

pub type FnEntry = z42_jit::client::invoke::FnEntry<Function, crate::metadata::OwnerInitCell>;
