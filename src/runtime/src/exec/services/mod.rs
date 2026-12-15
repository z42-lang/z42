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
use z42_abi::services::{
    ArrayService, CodegenService, DispatchService, FrameService, ObjectService, StructService,
};
use z42_abi::types::{
    AbiCallArgs, AbiCallArgsKind, AbiExecOutcome, AbiStr, AbiValue, ModuleHandle, ThreadHandle,
};

use crate::exec::args::CallArgs;
use crate::exec::ops::object::OpError;
use crate::exec::outcome::ExecOutcome;
use crate::metadata::Module;
use crate::object::Value;
use crate::vm::VmContext;

#[cfg(all(test, feature = "jit"))]
pub(crate) use codegen::vm_layout;
#[cfg(feature = "jit")]
pub(crate) use codegen::{get_vm_layout, JIT_FRAME_REGS_PTR_OFFSET, JIT_FRAME_RET_OFFSET, JIT_FRAME_HAS_RET_OFFSET};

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

#[inline(always)]
pub(super) fn val_to_abi(v: Value) -> AbiValue {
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
pub(super) fn abi_to_val(v: AbiValue) -> Value {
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

/// Convert Core's [`ExecOutcome`] into [`AbiExecOutcome`].
#[inline]
pub(super) fn encode_outcome(outcome: ExecOutcome) -> AbiExecOutcome {
    match outcome {
        ExecOutcome::Returned(None) => AbiExecOutcome::VOID,
        ExecOutcome::Returned(Some(v)) => AbiExecOutcome::returned(val_to_abi(v)),
        ExecOutcome::Thrown(v) => AbiExecOutcome::thrown(val_to_abi(v)),
        ExecOutcome::Suspended => AbiExecOutcome::SUSPENDED,
    }
}

/// Convert an [`OpError`] into pending thread exception + [`ComponentStatus::THROWN`].
#[cold]
#[inline(never)]
pub(super) fn raise_op_error(
    ctx: &VmContext,
    module: Option<&Module>,
    err: OpError,
) -> ComponentStatus {
    let exc = match err.into_exception(ctx, module) {
        Ok(v) => v,
        Err(inner) => Value::Str(inner.to_string().into()),
    };
    ctx.exec().set_exception(exc);
    ComponentStatus::THROWN
}

/// Convert an internal `anyhow::Error` into fatal/pending thread error + [`ComponentStatus::ERROR`].
#[cold]
#[inline(never)]
pub(super) fn record_internal_error(ctx: &VmContext, err: anyhow::Error) -> ComponentStatus {
    let msg = err.to_string();
    let _ = crate::exec::stack_guard::fatal_error(ctx, &msg);
    ctx.exec().set_exception(Value::Str(msg.into()));
    ComponentStatus::ERROR
}

#[cfg(test)]
#[path = "services_tests.rs"]
mod services_tests;
