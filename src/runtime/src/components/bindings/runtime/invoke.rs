//! The one native-call sequence: `push_frame` → run compiled code → `pop_frame` →
//! recycle the callee frame. Every place that runs a compiled function — the JIT
//! entry (`jit_rt::invoke_host`), the call helpers (`jit_call` / `jit_vcall` /
//! `jit_call_indirect` / `jit_obj_new` / `jit_to_str`) and the interpreter's
//! mixed-mode diverts (`try_native_exec` / OSR / `try_native_static_call` /
//! `try_native_method_call`) — goes through [`enter_compiled`]. What differs between
//! them (how the callee frame is filled, where the return value goes, whether the
//! exception stays pending or is taken) stays at the call site.

use crate::metadata::Function;
use crate::object::Value;
use crate::vm::VmContext;

use crate::components::bindings::runtime::frame::{FnEntry, JitFrame};
#[cfg(test)]
use z42_jit::client::invoke::JitFn;
pub(crate) use z42_jit::client::invoke::{enter_compiled, JIT_STATUS_SUSPEND};
pub(crate) type NativeOutcome = z42_jit::client::invoke::NativeOutcome<VmContext>;

impl z42_jit::client::invoke::Activation for VmContext {
    type Function = Function;
    type Outcome = crate::exec::outcome::ExecOutcome;

    unsafe fn push(&self, func: *const Function, regs: *const Vec<Value>) {
        crate::exec::push_frame(self, crate::exec::frames::VmFrame::new(func, regs));
    }
    unsafe fn pop(&self) { self.exec().pop_frame(); }
    fn is_struct_ref(value: &Value) -> bool { matches!(value, Value::StructRef { .. }) }
    fn complete(&self, result: NativeOutcome) -> Self::Outcome {
        match result {
            NativeOutcome::Returned(ret) => Self::Outcome::Returned(ret),
            NativeOutcome::Suspended => Self::Outcome::Suspended,
            NativeOutcome::Threw => Self::Outcome::Thrown(self.exec().take_exception().unwrap_or(Value::Null)),
        }
    }
}

/// [`enter_compiled`] for a borrowed compiled entry (the JIT helpers' case).
///
/// # Safety
/// As [`enter_compiled`]; `entry` must come from `vm`'s VM JIT.
#[inline]
pub(crate) unsafe fn call_entry(vm: &VmContext, entry: &FnEntry, frame: JitFrame) -> NativeOutcome {
    unsafe { enter_compiled(vm, entry.ptr, entry.func, frame) }
}

#[cfg(test)]
#[path = "invoke_tests.rs"]
mod invoke_tests;
