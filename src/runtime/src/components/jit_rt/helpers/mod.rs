/// `extern "C"` helper functions called by JIT-compiled code, plus the
/// shared utilities and helper-table registry.
///
/// Architecture
/// ------------
/// * Each `Instruction` category lives in its own submodule, mirroring
///   the interpreter's `interp/ops/exec_*.rs` split (see `docs/internals/src/runtime/vm-architecture.md`
///   §"JIT/EE helper 边界")
/// * `registry.rs` is the single source of truth for the helper set:
///   it owns `HelperIds` (one `FuncId` per helper) and the two registration
///   functions consumed by `jit/mod.rs` and `jit/translate.rs`
/// * `mod.rs` (this file) keeps the small set of cross-cutting utilities
///   that every helper needs (`vm_ctx_ref`, `set_exception`, ...) so
///   submodules can `use super::*;`
///
/// Convention
/// ----------
///   * Functions that can fail return `u8`: 0 = success, 1 = exception
///     (stored on `VmContext` via `set_exception`)
///   * Functions that cannot fail return `()`
///   * Every helper takes `frame: *mut JitFrame, ctx: *const VmContext`
///     as the first two parameters

pub mod arith;
pub mod array;
pub mod call;
#[cfg(feature = "interp")]
mod suspend;
pub mod closure;
pub mod control;
pub mod object;
pub mod object_field;
pub mod registry;
pub mod struct_ops;
pub mod value;
pub mod vcall;

pub(crate) use registry::helper_symbols;

use crate::exec::ops::scalar::reg_ref as argument;
use crate::metadata::Module;
use crate::object::Value;
use crate::vm::VmContext;

use crate::components::jit_rt::runtime::frame::{FnEntry, JitFrame};
use crate::components::jit_rt::runtime::invoke::{call_entry, NativeOutcome};
use crate::components::jit_rt::state::JitRuntime;

// ─── ABI version ────────────────────────────────────────────────────────────
//
// Bumped whenever the helper set or any helper signature changes. There is
// no runtime version check in the current single-JIT-implementation regime —
// this constant exists as a hook for future tier-up / multiple JIT backend
// scenarios (review.md Part 4 §4.2). When that arrives, the consumer will
// fail the JIT init if its compiled-against version doesn't match.

#[allow(dead_code)] // hook for future tier-up / multiple JIT backend version-mismatch detection
pub const VM_JIT_INTERFACE_VERSION: u32 = 3;

// ─── Context access ─────────────────────────────────────────────────────────
//
// Every JIT helper receives the running thread's `*const VmContext` as its 2nd
// parameter (after `*mut JitFrame`) — the same pointer the compiled caller got.
// Per-thread state (frame stack, pending exception, arenas, register pool,
// counters) is a field of it; the VM's shared JIT state is `crate::components::jit_rt::state::runtime(&vm)` (`VmCore::engines`,
// cached in the context's `JitHead`).

/// Borrow the running thread's context for the duration of the helper call.
///
/// SAFETY: `ctx` is the context parameter compiled code was called with
/// (`jit::runtime::invoke::enter_compiled`): non-null, live, driven by this thread. The
/// returned reference must not outlive the helper call.
#[inline(always)]
pub(super) unsafe fn vm_ctx_ref<'a>(ctx: *const VmContext) -> &'a VmContext {
    &*ctx
}

/// The VM's shared JIT runtime. Compiled code only exists once `jit::run`
/// installed it, so a helper always finds it.
///
/// SAFETY: as [`vm_ctx_ref`].
#[inline]
pub(super) unsafe fn jit_rt<'a>(ctx: *const VmContext) -> &'a JitRuntime {
    crate::components::jit_rt::state::runtime(&*ctx).expect("JIT helper called on a VM without the JIT installed")
}

/// The module the JIT's ids are relative to (the one compiled code executes
/// against).
///
/// SAFETY: as [`vm_ctx_ref`].
#[inline]
pub(super) unsafe fn jit_module<'a>(ctx: *const VmContext) -> &'a Module {
    jit_rt(ctx).module()
}

pub(super) fn set_exception(ctx: &VmContext, v: Value) {
    ctx.exec().set_exception(v);
}

/// 对象操作失败后写入 pending 槽并返回 1。共享的 `OpError::into_exception` 为内部错误
/// 记录致命标记，JIT 只用槽中的错误文本向上传递，派发时跳过托管处理器。
///
/// # Safety
/// `ctx` 是 helper 收到的线程 `VmContext` 指针（单测的最小 ctx 可能没装 JIT——回落到 VM 自己的 module）。
#[cold]
#[inline(never)]
pub(super) unsafe fn raise(ctx: *const VmContext, e: crate::exec::ops::object::OpError) -> u8 {
    let vm = vm_ctx_ref(ctx);
    let module = match crate::components::jit_rt::state::runtime(&vm) { Some(rt) => Some(rt.module()), None => vm.module().map(|m| &**m) };
    let exc = match e.into_exception(vm, module) {
        Ok(v) => v,
        Err(err) => Value::Str(err.to_string().into()),
    };
    set_exception(vm, exc);
    1
}

/// Function ids in compiled code belong to the installed JIT module, which
/// can differ from the host's entry module.
#[inline]
fn formatting_module<'a>(vm: &'a VmContext, value: &Value) -> Option<&'a Module> {
    if !crate::exec::ops::stringify::needs_module(value) { return None; }
    crate::components::jit_rt::state::runtime(vm).map(|rt| rt.module()).or_else(|| vm.module().map(|m| &**m))
}

/// Read all operands before committing a scalar result, even if dst aliases a source.
#[inline]
unsafe fn scalar_op(
    frame: *mut JitFrame, ctx: *const VmContext, dst: u32,
    op: impl FnOnce(&[Value]) -> anyhow::Result<Value>,
) -> u8 {
    let regs = &mut (*frame).regs;
    let result = match op(regs) {
        Ok(value) => value,
        Err(error) => return raise(ctx, error.into()),
    };
    let Some(slot) = regs.get_mut(dst as usize) else {
        return raise(ctx, anyhow::anyhow!("undefined register %{dst}").into());
    };
    *slot = result;
    0
}

pub(super) fn take_exception(ctx: &VmContext) -> Option<Value> {
    ctx.exec().take_exception()
}


// ─── JIT function type alias ────────────────────────────────────────────────

pub type JitFn = unsafe extern "C" fn(frame: *mut JitFrame, ctx: *const VmContext) -> u8;

// ─── Shared numeric helpers ─────────────────────────────────────────────────
//
// converge-vm-arith-semantics (H3): the scalar rules formerly duplicated here
// (`int_binop_helper` / `int_bitop_helper` / `numeric_lt_helper` were verbatim
// copies of `interp/ops/mod.rs`) now live once in `crate::exec::ops::scalar`. Call sites in
// `arith.rs` use `crate::exec::ops::scalar::{int_binop, int_bitop, numeric_lt}` directly.

/// A name the translator baked into the code as `(ptr, len)` (`TxCtx::str_val`).
/// It points into a Rust `str` owned by the module's IR, which outlives the
/// compiled code — so it is valid UTF-8 by construction, and re-validating it
/// on every helper call (`from_utf8`) was measurable on field and type-test
/// hot paths.
///
/// # Safety
/// `(ptr, len)` must come from `TxCtx::str_val`.
#[inline(always)]
pub(crate) unsafe fn baked_str<'a>(ptr: *const u8, len: usize) -> &'a str {
    unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) }
}

/// Convert an interpreter result at the JIT boundary. Only managed throws
/// can reach a catch handler. Native and fallback calls share destination
/// handling, including preservation of a suspended struct return slot.
pub(super) fn store_fallback(
    vm: &VmContext, regs: &mut [Value], dst: u32,
    result: anyhow::Result<crate::exec::outcome::ExecOutcome>,
) -> u8 {
    fallback_outcome(vm, result).store_into(regs, dst)
}

fn fallback_outcome(
    vm: &VmContext, result: anyhow::Result<crate::exec::outcome::ExecOutcome>,
) -> NativeOutcome {
    use crate::exec::outcome::ExecOutcome;
    match result {
        Ok(ExecOutcome::Returned(value)) => NativeOutcome::Returned(value),
        Ok(ExecOutcome::Suspended) => NativeOutcome::Suspended,
        Ok(ExecOutcome::Thrown(value)) => {
            set_exception(vm, value);
            NativeOutcome::Threw
        }
        Err(error) => internal_failure(vm, error),
    }
}

#[cold]
fn internal_failure(vm: &VmContext, error: anyhow::Error) -> NativeOutcome {
    record_internal_failure(vm, error);
    NativeOutcome::Threw
}

#[cold]
fn record_internal_failure(vm: &VmContext, error: anyhow::Error) {
    let fatal = crate::exec::stack_guard::fatal_error(vm, &error.to_string());
    set_exception(vm, Value::Str(fatal.to_string().into()));
}

/// Fill the callee before entering native code. An invalid source register is
/// an internal failure and must bypass managed catches on the way out.
///
/// # Safety
/// As for `call_entry`, the entry must belong to this VM.
#[inline]
pub(super) unsafe fn call_with_args(
    vm: &VmContext, entry: &FnEntry, args: crate::exec::args::CallArgs<'_>, method_type_args: &[String],
) -> NativeOutcome {
    let mut frame = match JitFrame::prepare(vm.exec(), entry.max_reg, args) {
        Ok(frame) => frame,
        Err(error) => return internal_failure(vm, error),
    };
    frame.method_type_args = method_type_args;
    unsafe { call_entry(vm, entry, frame) }
}
