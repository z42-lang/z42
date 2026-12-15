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

use crate::components::jit_rt::runtime::frame::{FnEntry, JitFrame};
use crate::components::jit_rt::helpers::JitFn;

/// JIT helper return code indicating the current async frame captured its
/// continuation and must unwind out of compiled machine code past `catch` handlers.
pub(crate) const JIT_STATUS_SUSPEND: u8 = 2;

/// How a native call ended.
#[must_use]
pub(crate) enum NativeOutcome {
    /// Normal return; the value compiled `Ret %r` stored into the frame (`None`
    /// for a void `Ret`).
    Returned(Option<Value>),
    /// The callee suspended; its `Continuation` chain is pending in `VmContext`.
    Suspended,
    /// The callee threw. The exception is still **pending** on the `VmContext`
    /// (`set_exception`) — JIT callers propagate it by returning `1`, interp
    /// callers take it (see [`NativeOutcome::into_exec`]).
    Threw,
}

impl NativeOutcome {
    /// JIT-helper shape: store the return value (`Null` for void) into
    /// `regs[dst]` and report `0`, or report `1` with the exception left pending.
    pub(crate) fn store_into(self, regs: &mut [Value], dst: u32) -> u8 {
        match self {
            NativeOutcome::Returned(ret) => { regs[dst as usize] = ret.unwrap_or(Value::Null); 0 }
            NativeOutcome::Suspended => {
                if !matches!(regs.get(dst as usize), Some(Value::StructRef { .. })) {
                    regs[dst as usize] = Value::Null;
                }
                0
            }
            NativeOutcome::Threw => 1,
        }
    }

    /// Interpreter shape: a throw takes the pending exception off the context.
    pub(crate) fn into_exec(self, vm: &VmContext) -> crate::exec::outcome::ExecOutcome {
        match self {
            NativeOutcome::Returned(ret) => crate::exec::outcome::ExecOutcome::Returned(ret),
            NativeOutcome::Suspended => crate::exec::outcome::ExecOutcome::Suspended,
            NativeOutcome::Threw =>
                crate::exec::outcome::ExecOutcome::Thrown(vm.exec().take_exception().unwrap_or(Value::Null)),
        }
    }
}

/// Run compiled code `code` on the already-filled `frame`.
///
/// The frame is enrolled as a GC root + stack-trace row (one `VmFrame` for
/// `func`, the function `code` was compiled from) for exactly the duration of
/// the native call, then recycled.
/// Nothing between the caller building `frame` and the `push_frame` here may
/// reach a safepoint: until the push, the callee's arguments are reachable only
/// from `frame`. The stack-overflow check runs in the callee's prologue, i.e.
/// after the push, so a fatal report includes this frame.
///
/// `vm` is the calling thread's own context; it is the compiled code's context
/// parameter (frame stack, pending exception, safepoint counter, stack limit all
/// belong to this thread).
///
/// `func` is a plain pointer so interp callers can copy it out of the `FnEntry`
/// before the call (no borrow of the runtime's slot held across it).
///
/// # Safety
/// `code` must be a compiled `JitFn` of `vm`'s VM JIT (`VmCore::engines`), and `vm`
/// must be driven by the calling thread. `func` must stay alive for the call (an
/// `FnEntry`'s `func` always does — see [`FnEntry::func`]).
pub(crate) unsafe fn enter_compiled(
    vm: &VmContext, code: *const u8, func: *const Function, mut frame: JitFrame,
) -> NativeOutcome {
    let jit_fn: JitFn = unsafe { std::mem::transmute(code) };
    crate::exec::push_frame(vm, crate::exec::frames::VmFrame::new(func, &frame.regs as *const _));
    let r = unsafe { jit_fn(&mut frame, vm) };
    vm.exec().pop_frame();
    let outcome = if r == 0 {
        NativeOutcome::Returned(frame.take_ret())
    } else if r == JIT_STATUS_SUSPEND {
        NativeOutcome::Suspended
    } else {
        NativeOutcome::Threw
    };
    frame.recycle(vm);
    outcome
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
