//! Core-side implementations of the domain-scoped Engine → Core C ABI service tables
//! (`FrameService`, `ObjectService`, `ArrayService`, `StructService`, `DispatchService`,
//! `CodegenService`).
//!
//! All tables are stateless `'static` vtables: every operation receives the mutator's
//! `ThreadHandle` (`*const VmContext`) explicitly, avoiding per-VM allocations or
//! reference cycles. Access is granted exclusively to execution components through
//! `components::instance::get_service`.

mod array;
mod codegen;
mod dispatch;
mod frame;
mod object;
mod structs;

use z42_abi::component::{ApiHeader, ComponentInterface, ComponentStatus, InterfaceId};
use z42_rs::engine::services::{
    ArrayService, CodegenService, DispatchService, FrameService, ObjectService, StructService,
};
use z42_abi::types::{
    AbiCallArgs, AbiCallArgsKind, AbiExecOutcome, AbiOpaqueSpan, AbiStr, AbiValue, ModuleHandle,
    ThreadHandle,
};

use crate::exec::args::CallArgs;
use crate::exec::builtin_abi::Raised;
use crate::exec::ops::object::OpError;
use crate::exec::outcome::ExecOutcome;
use crate::metadata::Module;
use crate::object::Value;
use crate::vm::VmContext;

// Compile-time guarantee that `AbiValue` and Core `object::Value` share exact
// 16-byte size and 8-byte alignment for zero-copy C ABI register exchange.
const _: () = assert!(core::mem::size_of::<Value>() == core::mem::size_of::<AbiValue>());
const _: () = assert!(core::mem::align_of::<Value>() == core::mem::align_of::<AbiValue>());

/// Look up a domain execution service table by `(InterfaceId, version)`.
/// Called by `components::instance::get_service` only for authorized execution components.
pub(crate) fn lookup(id: InterfaceId, version: u32) -> Option<*const ApiHeader> {
    if id == FrameService::ID && version == FrameService::VERSION {
        Some(&frame::SERVICE.header)
    } else if id == ObjectService::ID && version == ObjectService::VERSION {
        Some(&object::SERVICE.header)
    } else if id == ArrayService::ID && version == ArrayService::VERSION {
        Some(&array::SERVICE.header)
    } else if id == StructService::ID && version == StructService::VERSION {
        Some(&structs::SERVICE.header)
    } else if id == DispatchService::ID && version == DispatchService::VERSION {
        Some(&dispatch::SERVICE.header)
    } else if id == CodegenService::ID && version == CodegenService::VERSION {
        Some(&codegen::SERVICE.header)
    } else {
        None
    }
}

#[cfg(test)]
pub(crate) fn dispatch_vcall_slow_hits() -> u64 {
    dispatch::vcall_slow_hits()
}

#[inline(always)]
pub(crate) fn val_to_abi(v: Value) -> AbiValue {
    match v {
        Value::I64(x) => AbiValue::from_i64(x),
        Value::F64(f) => AbiValue::from_f64(f),
        Value::Bool(b) => AbiValue::from_bool(b),
        Value::Char(c) => AbiValue::from_char(c),
        Value::Null => AbiValue::NULL,
        Value::FuncRef(id) => AbiValue {
            tag: z42_abi::types::value_tag::FUNC_REF,
            _pad: [0; 7],
            payload: u64::from(id.0),
        },
        other => {
            // SAFETY: every remaining `Value` variant has a full 8-byte initialized payload
            // at byte offset 8 and its `#[repr(C, u8)]` tag at byte offset 0. We deliberately
            // avoid reading padding bytes 1..8.
            let base = (&other as *const Value).cast::<u8>();
            let tag = unsafe { base.read() };
            let payload = unsafe { base.add(8).cast::<u64>().read() };
            AbiValue {
                tag,
                _pad: [0; 7],
                payload,
            }
        }
    }
}

#[inline(always)]
pub(crate) fn abi_to_val(v: AbiValue) -> Value {
    use z42_abi::types::value_tag;
    match v.tag {
        value_tag::I64 => Value::I64(v.payload as i64),
        value_tag::F64 => Value::F64(f64::from_bits(v.payload)),
        value_tag::BOOL => Value::Bool((v.payload as u8) != 0),
        value_tag::CHAR => Value::Char(char::from_u32(v.payload as u32).unwrap_or('\0')),
        value_tag::NULL => Value::Null,
        value_tag::FUNC_REF => Value::FuncRef(crate::object::tokens::FnId(v.payload as u32)),
        _ => {
            // SAFETY: remaining variants were produced by Core `val_to_abi` with valid
            // discriminant at offset 0 and 8-byte payload at offset 8.
            let mut slot = core::mem::MaybeUninit::<Value>::zeroed();
            let base = slot.as_mut_ptr().cast::<u8>();
            unsafe {
                base.write(v.tag);
                base.add(8).cast::<u64>().write(v.payload);
                slot.assume_init()
            }
        }
    }
}

#[inline(always)]
pub(super) unsafe fn vm_ref<'a>(thread: ThreadHandle) -> Option<&'a VmContext> {
    thread.cast::<VmContext>().as_ref()
}

#[inline(always)]
pub(super) unsafe fn module_ref<'a>(module: ModuleHandle) -> Option<&'a Module> {
    module.cast::<Module>().as_ref()
}

#[inline(always)]
pub(super) unsafe fn abi_str<'a>(s: AbiStr) -> Option<&'a str> {
    unsafe { s.try_as_str() }
}

/// Zero-overhead borrow of an IR-baked UTF-8 string span (validated at `.zbin` load time).
#[inline(always)]
pub(super) unsafe fn baked_str<'a>(ptr: *const u8, len: usize) -> &'a str {
    if len == 0 || ptr.is_null() {
        ""
    } else {
        unsafe { core::str::from_utf8_unchecked(core::slice::from_raw_parts(ptr, len)) }
    }
}

/// Native callbacks without an explicit module must resolve local rows in
/// the executing private tier, even when a host entry module is installed.
#[inline(always)]
pub(super) fn active_module(ctx: &VmContext) -> Option<&Module> {
    // SAFETY: with_execution_context pins the private tier and its module
    // for the callback. Bare root contexts retain their installed tier.
    let tier_module = || crate::exec::current_tier(ctx)
        .and_then(crate::exec::ActiveTier::backend::<crate::exec::engine::OptimizingTier>)
        .map(|tier| unsafe { &*tier.module_ptr() });
    if ctx.exec().private_assembly().0 != 0 {
        if let Some(module) = tier_module() {
            return Some(module);
        }
    }
    ctx.module().map(|m| &**m)
        .or_else(|| ctx.exec().active_module_override())
        .or_else(tier_module)
}

#[inline(always)]
pub(super) unsafe fn native_regs<'a>(frame: *const z42_rs::engine::layout::NativeFrame) -> &'a [Value] {
    let buf = unsafe { (*frame).regs };
    if buf.ptr.is_null() || buf.len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(buf.ptr.cast::<Value>(), buf.len) }
    }
}

#[inline(always)]
pub(super) unsafe fn native_regs_mut<'a>(
    frame: *mut z42_rs::engine::layout::NativeFrame,
) -> &'a mut [Value] {
    let buf = unsafe { (*frame).regs };
    if buf.ptr.is_null() || buf.len == 0 {
        &mut []
    } else {
        unsafe { core::slice::from_raw_parts_mut(buf.ptr.cast::<Value>(), buf.len) }
    }
}

/// Pack Core's `&[Arc<str>]` into an [`AbiOpaqueSpan`] for [`opaque_mta`].
#[inline(always)]
pub(crate) fn opaque_mta_span(slice: &[std::sync::Arc<str>]) -> AbiOpaqueSpan {
    AbiOpaqueSpan {
        ptr: slice.as_ptr().cast::<core::ffi::c_void>(),
        len: slice.len(),
    }
}

/// Borrow Core's `&[Arc<str>]` passed opaquely through an [`AbiOpaqueSpan`].
#[inline(always)]
pub(super) unsafe fn opaque_mta<'a>(span: AbiOpaqueSpan) -> &'a [std::sync::Arc<str>] {
    if span.ptr.is_null() || span.len == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(span.ptr.cast::<std::sync::Arc<str>>(), span.len) }
    }
}

/// Invoke `func` from a compiled native frame: prefers tiered optimizing dispatch when `id`
/// is known and the optimizing tier is installed (without bumping `jit_native_from_interp`),
/// falling back to Core's baseline engine.
#[inline]
pub(super) fn invoke_from_jit_or_baseline(
    ctx: &VmContext,
    module: &Module,
    func: &crate::metadata::Function,
    id: Option<usize>,
    args: CallArgs<'_>,
    mta: &[std::sync::Arc<str>],
) -> anyhow::Result<ExecOutcome> {
    if let Some(res) = try_invoke_optimizing(ctx, module, id, &args, mta) {
        return res;
    }
    crate::exec::invoke_args(ctx, module, func, args, mta)
}

/// The optimizing-tier half of [`invoke_from_jit_or_baseline`]: `None` when `id` is unknown,
/// no matching optimizing tier is installed, or the tier declines the call.
#[inline]
pub(super) fn try_invoke_optimizing(
    ctx: &VmContext,
    module: &Module,
    id: Option<usize>,
    args: &CallArgs<'_>,
    mta: &[std::sync::Arc<str>],
) -> Option<anyhow::Result<ExecOutcome>> {
    let fn_id = id?;
    use crate::exec::engine::OptimizingTier;
    let tier = crate::exec::current_tier(ctx)?.backend::<OptimizingTier>()?;
    if std::ptr::eq(tier.module_ptr(), module) {
        return tier.try_invoke_by_id(ctx, fn_id, args, mta);
    }
    // A private caller can resolve a host constructor or virtual method.
    // Its row is local to the host, as are callbacks from the compiled body.
    let root = ctx.core().exec().engines.tier()?;
    let host = root.backend::<OptimizingTier>()?;
    if !std::ptr::eq(host.module_ptr(), module) {
        return None;
    }
    ctx.exec().with_execution_context(None, Some(root), || {
        host.try_invoke_by_id(ctx, fn_id, args, mta)
    })
}

/// Whether the active tier is the optimizing tier (the precondition of [`try_invoke_optimizing`]).
#[inline]
pub(super) fn has_optimizing_tier(ctx: &VmContext) -> bool {
    crate::exec::current_tier(ctx)
        .and_then(crate::exec::ActiveTier::backend::<crate::exec::engine::OptimizingTier>)
        .is_some()
}

/// Lazily assign (and write back) an engine frame's monotonic struct-arena id.
#[inline]
pub(super) unsafe fn lazy_frame_id(ctx: &VmContext, frame_id_ptr: *mut u32) -> u32 {
    let Some(slot) = (unsafe { frame_id_ptr.as_mut() }) else {
        return ctx.exec().next_frame_id();
    };
    if *slot == 0 {
        *slot = ctx.exec().next_frame_id();
    }
    *slot
}

/// Convert a borrowed [`AbiCallArgs`] view into Core's [`CallArgs`].
#[inline]
pub(super) unsafe fn decode_call_args<'a>(args: *const AbiCallArgs) -> Option<CallArgs<'a>> {
    let args = unsafe { args.as_ref()? };
    let values: &'a [Value] = if args.values_len == 0 {
        &[]
    } else {
        if args.values_ptr.is_null() {
            return None;
        }
        unsafe { core::slice::from_raw_parts(args.values_ptr.cast::<Value>(), args.values_len) }
    };
    let indices: &'a [u32] = if args.indices_len == 0 {
        &[]
    } else {
        if args.indices_ptr.is_null() {
            return None;
        }
        unsafe { core::slice::from_raw_parts(args.indices_ptr, args.indices_len) }
    };
    Some(match args.kind {
        AbiCallArgsKind::Values => CallArgs::Values(values),
        AbiCallArgsKind::Registers => CallArgs::Registers { regs: values, indices },
        AbiCallArgsKind::Receiver => CallArgs::Receiver {
            receiver: abi_to_val(args.receiver),
            regs: values,
            indices,
        },
    })
}

/// Convert Core's [`CallArgs`] into a borrowed [`AbiCallArgs`] view.
#[inline]
pub(crate) fn encode_call_args(args: CallArgs<'_>) -> AbiCallArgs {
    match args {
        CallArgs::Values(values) => {
            AbiCallArgs::values(values.as_ptr().cast::<AbiValue>(), values.len())
        }
        CallArgs::Registers { regs, indices } => AbiCallArgs::registers(
            regs.as_ptr().cast::<AbiValue>(),
            regs.len(),
            indices.as_ptr(),
            indices.len(),
        ),
        CallArgs::Receiver {
            receiver,
            regs,
            indices,
        } => AbiCallArgs::receiver(
            val_to_abi(receiver),
            regs.as_ptr().cast::<AbiValue>(),
            regs.len(),
            indices.as_ptr(),
            indices.len(),
        ),
    }
}

/// Convert Core's [`ExecOutcome`] into [`AbiExecOutcome`].
#[inline]
pub(crate) fn encode_outcome(outcome: ExecOutcome) -> AbiExecOutcome {
    match outcome {
        ExecOutcome::Returned(None) => AbiExecOutcome::VOID,
        ExecOutcome::Returned(Some(v)) => AbiExecOutcome::returned(val_to_abi(v)),
        ExecOutcome::Thrown(v) => AbiExecOutcome::thrown(val_to_abi(v)),
        ExecOutcome::Suspended => AbiExecOutcome::SUSPENDED,
    }
}

/// Convert an [`AbiExecOutcome`] returned by an external engine back into Core's `Result<ExecOutcome>`.
#[inline]
pub(crate) fn decode_outcome(ctx: &VmContext, outcome: AbiExecOutcome) -> anyhow::Result<ExecOutcome> {
    use z42_abi::types::AbiOutcomeKind;
    match outcome.kind {
        AbiOutcomeKind::ReturnedVoid => Ok(ExecOutcome::Returned(None)),
        AbiOutcomeKind::ReturnedValue => Ok(ExecOutcome::Returned(Some(abi_to_val(outcome.value)))),
        AbiOutcomeKind::Thrown => Ok(ExecOutcome::Thrown(abi_to_val(outcome.value))),
        AbiOutcomeKind::Suspended => Ok(ExecOutcome::Suspended),
        AbiOutcomeKind::InternalError => {
            let msg = match ctx.exec().take_exception() {
                Some(Value::Str(s)) => s.as_str().to_owned(),
                _ => "execution engine internal error".to_owned(),
            };
            Err(anyhow::anyhow!(msg))
        }
    }
}

/// Borrow register `r` from a native frame slice or return an internal error.
#[inline]
pub(super) fn reg_ref(regs: &[Value], r: u32) -> anyhow::Result<&Value> {
    regs.get(r as usize)
        .ok_or_else(|| anyhow::anyhow!("undefined register %{r}"))
}

/// Snapshot registers before a shared call can reenter the VM. Constructors
/// reserve the receiver with Null and replace it after allocation.
#[inline]
fn with_shared_args<R>(
    regs: &[Value],
    indices: &[u32],
    receiver: Option<Value>,
    invoke: impl FnOnce(&mut [Value]) -> R,
) -> Result<R, u32> {
    const INLINE: usize = 5;
    let first = usize::from(receiver.is_some());
    let len = indices.len() + first;
    if len == 0 {
        return Ok(invoke(&mut []));
    }
    let mut local;
    let mut heap;
    let args = if len <= INLINE {
        local = [Value::Null; INLINE];
        &mut local[..len]
    } else {
        heap = vec![Value::Null; len];
        heap.as_mut_slice()
    };
    if let Some(value) = receiver {
        args[0] = value;
    }
    for (dst, &index) in args[first..].iter_mut().zip(indices) {
        *dst = *regs.get(index as usize).ok_or(index)?;
    }
    Ok(invoke(args))
}

/// Map a `ComponentStatus` into the compact `u8` return code used by direct-bound `*_frame`
/// helpers (`0 = ok, 1 = thrown, 2 = suspended, 4 = fatal/raw internal error`).
#[inline(always)]
pub(super) fn status_to_frame_rc(status: ComponentStatus) -> u8 {
    match status {
        ComponentStatus::OK => 0,
        ComponentStatus::THROWN => 1,
        ComponentStatus::SUSPENDED => 2,
        _ => 4,
    }
}

/// Convert an [`OpError`] into pending thread exception + [`ComponentStatus::THROWN`],
/// or a non-catchable error text + [`ComponentStatus::ERROR`] when the error is internal
/// or the stdlib exception class is unavailable.
#[cold]
#[inline(never)]
pub(super) fn raise_op_error(
    ctx: &VmContext,
    module: Option<&Module>,
    err: OpError,
) -> ComponentStatus {
    match err.into_exception(ctx, module) {
        Ok(v) => {
            ctx.exec().set_exception(v);
            ComponentStatus::THROWN
        }
        Err(inner) => {
            ctx.exec().set_exception(Value::Str(inner.to_string().into()));
            ComponentStatus::ERROR
        }
    }
}

/// Convert a builtin [`Raised`] error into pending thread exception + [`ComponentStatus::THROWN`],
/// or non-catchable error text + [`ComponentStatus::ERROR`] for fatal/raw errors.
#[cold]
#[inline(never)]
pub(super) fn raised_into_status(ctx: &VmContext, r: Raised) -> ComponentStatus {
    match r {
        Raised::Throw(v) => {
            ctx.exec().set_exception(v);
            ComponentStatus::THROWN
        }
        Raised::Fatal(e) | Raised::Raw(e) => {
            ctx.exec().set_exception(Value::Str(e.to_string().into()));
            ComponentStatus::ERROR
        }
    }
}

/// Convert an internal `anyhow::Error` into fatal/pending thread error + [`ComponentStatus::ERROR`].
#[cold]
#[inline(never)]
pub(super) fn record_internal_error(ctx: &VmContext, err: anyhow::Error) -> ComponentStatus {
    let msg = err.to_string();
    let fatal = crate::exec::stack_guard::fatal_error(ctx, &msg);
    ctx.exec().set_exception(Value::Str(fatal.to_string().into()));
    ComponentStatus::ERROR
}

#[cfg(test)]
#[path = "services_tests.rs"]
mod services_tests;

#[cfg(test)]
#[path = "array_tests.rs"]
mod array_tests;

#[cfg(test)]
#[path = "object_field_tests.rs"]
mod object_field_tests;

#[cfg(test)]
#[path = "struct_ops_tests.rs"]
mod struct_ops_tests;
