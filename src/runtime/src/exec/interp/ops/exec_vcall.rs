/// Virtual dispatch (`VCall`): the interpreter's **invoke** side.
///
/// unify-vcall-resolution : *what* to call is decided by
/// `exec::ops::vcall::resolve_frame_vcall` (shared with `jit/helpers/vcall.rs::jit_vcall`);
/// this file only keeps the interpreter-specific pieces — the receiver-kind
/// helpers (`primitive_class_name` / `value_synthetic_type_id`),
/// the mixed-mode divert to an already-compiled native method, and running the
/// resolved target on an interpreter frame.

use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;
use anyhow::Result;

use crate::exec::ops::vcall::resolve_frame_vcall;
use crate::metadata::dispatch::{FieldICEntry, VCallIC};
use crate::metadata::dispatch::vcall_ic_hit;
use crate::exec::ops::vcall::VCallTarget;
use super::{ExecOutcome, Frame};

/// runtime-jit-tiering Phase 1.5 (mixed-mode): receiver-aware analogue of
/// `exec_call::try_native_static_call`. Counts method `id` (its JIT id / `FnId`)
/// toward its tier-up; once it is JIT-compiled, invoke it natively (receiver in reg 0 via `new_method_args_from`) and marshal the
/// result. `None` → no JIT installed / cold / untranslatable → caller stays interp.
#[cfg(feature = "jit")]
fn try_native_method_call(
    ctx: &VmContext, frame: &mut Frame, dst: u32, id: usize,
    receiver: &Value, args: &[u32], method_type_args: &[String],
) -> Option<Result<Option<Value>>> {
    let tier = crate::exec::current_tier(ctx)?;
    if matches!(receiver, Value::Ref { .. })
        || args.iter().any(|&r| matches!(frame.regs.get(r as usize), Some(Value::Ref { .. }))) { return None; }
    tier.invoke(ctx, crate::exec::TierTarget::Site(id),
        crate::exec::args::CallArgs::Receiver { receiver: receiver.clone(), regs: &frame.regs, indices: args }, method_type_args)
        .map(|result| result.map(|outcome| super::exec_call::native_result_to_dst(frame, dst, outcome)))
}

#[cfg(not(feature = "jit"))]
#[inline]
fn try_native_method_call(
    _ctx: &VmContext, _frame: &mut Frame, _dst: u32, _id: usize,
    _receiver: &Value, _args: &[u32], _method_type_args: &[String],
) -> Option<Result<Option<Value>>> {
    None
}

pub(crate) fn vcall(
    ctx: &VmContext, module: &Module, frame: &mut Frame,
    dst: u32, obj: u32, method: &str, args: &[u32],
    // vcall_ic: per-site polymorphic inline cache (TypeId → callee FnId), populated by
    // `resolve_frame_vcall` on a miss; hits go straight to the callee.
    vcall_ic: Option<&VCallIC>,
    // add-generic-methods: resolved FQ type-arg names for a generic instance-method
    // call (empty for non-generic). Threaded into the callee frame's method_type_args.
    method_type_args: &[String],
) -> Result<Option<Value>> {
    // add-generic-activator: resolve method-type-arg forwarding markers `$mta:N`
    // against the caller frame before threading to the callee (see exec_call::call
    // and interp::run::exec_support::resolve_forwarded_mta). No alloc unless a marker is present.
    let fwd_storage;
    let method_type_args: &[String] = if super::has_forwarded_mta(method_type_args) {
        fwd_storage = super::resolve_forwarded_mta(ctx, frame, method_type_args);
        &fwd_storage
    } else {
        method_type_args
    };

    let obj_val = frame.get(obj)?.clone();
    // A template-key site never has a reader installed, so its probe simply misses.
    let reader_site = if args.is_empty() && method_type_args.is_empty() {
        vcall_ic.map(|ic| &ic.field_reader)
    } else {
        None
    };
    if let (Some(site), Value::Object(object)) = (reader_site, obj_val) {
        if let Some(loc) = site.reader_location(object.type_desc().id.0) {
            let object = object.borrow();
            if let Some(access) = object.access_at(loc) {
                frame.set(dst, object.load_access(access));
                return Ok(None);
            }
        }
    }

    // ── PIC hit: straight to the callee by `FnId` (no name work at all) ─────────────
    // Module-local and lazily loaded callees alike (P1-2 PR 4). `fn_by_id` is `None` only
    // while another thread's registration of the cached id is not yet visible here (see
    // `vcall_ic_hit`) — then the slow path below resolves by name, as on a miss.
    if let Some(id) = vcall_ic_hit(vcall_ic, &obj_val) {
        if let Some(func) = crate::metadata::dispatch::fn_by_id((ctx).funcs(), module, id as u32) {
            crate::exec::ops::vcall::assert_pic_target(ctx, module, &obj_val, method, func);
            return invoke(ctx, module, frame, dst, func, Some(id), &obj_val, args, method_type_args, reader_site);
        }
    }

    // ── PIC miss: shared resolution ladder (installs the PIC for next time) ─────────
    // perf-vm-iteration Phase 1 (Decision 3): no `collect_args` on any path — every
    // target below is invoked by filling the callee frame directly from the caller's
    // registers (`exec_function_from_receiver_regs`), zero args Vec.
    let resolved = resolve_frame_vcall(ctx, module, &obj_val, method, args.len(), vcall_ic, frame.method_type_args, frame.get(0).ok())?;
    match resolved.target {
        VCallTarget::Immediate(v) => { frame.set(dst, v); Ok(None) }
        // add-value-auto-iequatable：float-free 合成 Equals 的原生比较——实参仍在 caller
        // 寄存器（arity 1 由解析路保证），与 receiver（resolved.this，装箱）做 payload 级比较。
        VCallTarget::StructValueEq => {
            let other = frame.get(args[0])?.clone();
            let eq = crate::exec::ops::object::struct_value_eq(ctx, &resolved.this, &other)?;
            frame.set(dst, Value::Bool(eq));
            Ok(None)
        }
        // fix-call-arity-skew: signature mismatch under the site's key → catchable throw.
        VCallTarget::Thrown(exc) => Ok(Some(exc)),
        VCallTarget::Local { func, id } => {
            let reader_site = reader_site.filter(|_| id.is_some() && vcall_ic_hit(vcall_ic, &obj_val) == id);
            invoke(ctx, module, frame, dst, func, id, &resolved.this, args, method_type_args, reader_site)
        }
    }
}

/// Run `func` with `this` in reg 0. With a `FnId` (module-local and lazily loaded callees
/// alike) it counts toward its tier-up and goes native once compiled (mixed-mode divert)
/// with the same bound method type arguments used by the interpreter fallback.
#[allow(clippy::too_many_arguments)]
fn invoke(
    ctx: &VmContext, module: &Module, frame: &mut Frame, dst: u32,
    func: &Function, id: Option<usize>,
    this: &Value, args: &[u32], method_type_args: &[String], reader_site: Option<&FieldICEntry>,
) -> Result<Option<Value>> {
    if method_type_args.is_empty() {
        if args.is_empty() {
            if let Some(value) = crate::exec::forward::try_field_read_cached(ctx, func, this, reader_site) {
                frame.set(dst, value);
                return Ok(None);
            }
        }
        // runtime-audit P1-8: a `[Native]` forwarder (`string.Length`, `s[i]`) runs its
        // builtin directly, the receiver passed alongside the registers.
        if let Some(res) = super::exec_call::try_fold(ctx, module, frame, dst, func, Some(*this), args) {
            return res;
        }
    }
    if let Some(id) = id {
        if let Some(res) = try_native_method_call(ctx, frame, dst, id, this, args, method_type_args) {
            return res;
        }
    }
    let outcome = super::exec_function_from_receiver_regs(
        ctx, module, func, this, &frame.regs, args, method_type_args)?;
    finish(frame, dst, outcome)
}

#[inline]
fn finish(frame: &mut Frame, dst: u32, outcome: ExecOutcome) -> Result<Option<Value>> {
    match outcome {
        ExecOutcome::Returned(ret) => { frame.set(dst, ret.unwrap_or(Value::Null)); Ok(None) }
        ExecOutcome::Suspended => {
            if !matches!(frame.regs.get(dst as usize), Some(Value::StructRef { .. })) {
                frame.set(dst, Value::Null);
            }
            Ok(None)
        }
        ExecOutcome::Thrown(val) => Ok(Some(val)),
    }
}
