//! Shared cold call/function-reference binding, including loading and exceptions.
use anyhow::Result;
use super::object::OpError;
use std::sync::Arc;
use crate::object::Value;
use crate::metadata::{Function, Module};
use crate::object::tokens::FnId;
use crate::metadata::dispatch::lazy_call_id;
use crate::vm::VmContext;

#[cold]
pub(crate) fn unregistered_target(id: FnId) -> OpError {
    OpError::internal(format!("CallIndirect: function id {} is not registered in this VM", id.0))
}

/// A closure shares its frozen environment with each invocation. Null is a
/// managed failure; a non-callable value indicates an invalid instruction.
#[inline]
pub(crate) fn indirect_target(callee: &Value) -> Result<(FnId, Option<Value>), OpError> {
    match callee {
        Value::FuncRef(id) => Ok((*id, None)),
        Value::Closure(c) => {
            let data = crate::object::closure_data_of(c);
            Ok((data.fn_id, Some(Value::Array(data.env))))
        }
        Value::Null => Err(OpError::throw(super::scalar::NULL_REF_EXC, super::scalar::null_invoke_msg())),
        other => Err(OpError::internal(format!("CallIndirect: expected FuncRef / Closure, got {other:?}"))),
    }
}

/// The cold half of [`call`]: bind `fname` by name — this module's `func_index` first,
/// then the lazy loader (which may load the defining package) — check the signature,
/// and store the binding into the site's token. Returns the callee and its JIT id
/// (`None` only for a lazily loaded callee that has no id under `module`). `Err`
/// carries the exception to throw. Shared with `jit_call`'s by-name tier.
///
/// fix-call-arity-skew：首次绑定点。resolver 预填时已拒绝过签名对不上的站点，所以它们每次都会
/// 走到这里 —— 判定在此抛，且**不写回**（写回就等于把错的绑定缓存下来）。判定先于 cctor 屏障
/// （fix-crosspkg-static-call-cctor 的顺序）：签名对不上的调用本身非法，不应触发类型初始化。
#[inline(never)]
pub fn bind_callee<'a>(
    ctx: &'a VmContext, module: &'a Module, fname: &str, argc: usize,
    method_token: Option<&std::sync::atomic::AtomicU32>,
    holder: &'a mut Option<Arc<Function>>,
) -> Result<(&'a Function, Option<usize>), Value> {
    bind_target(ctx, module, fname, argc, method_token, holder)?.ok_or_else(|| {
        crate::exec::exception::make_missing_symbol_exception(
            ctx, module, format!("undefined function `{fname}`"))
    })
}

/// Shared cold path for Call and ObjNew. A miss can be a valid ctorless allocation.
/// Check the physical signature before publishing a token, including for lazy packages.
pub(super) fn bind_target<'a>(
    ctx: &'a VmContext, module: &'a Module, name: &str, argc: usize,
    token: Option<&std::sync::atomic::AtomicU32>,
    holder: &'a mut Option<Arc<Function>>,
) -> Result<Option<(&'a Function, Option<usize>)>, Value> {
    use crate::exec::symbol_resolution::wrong_arity_exception;
    use crate::metadata::dispatch::call_arity;
    let (func, id) = if let Some((idx, func)) = module.function_row(name) {
        (func, Some(idx))
    } else {
        let Some(lazy) = ctx.loader().try_lookup_function(name) else { return Ok(None) };
        let id = lazy_call_id(ctx.funcs(), module, &lazy);
        (&**holder.insert(lazy), id)
    };
    if let Some(exc) = wrong_arity_exception(ctx, module, name, call_arity(func), argc) {
        return Err(exc);
    }
    if let (Some(slot), Some(id)) = (token, id) {
        slot.store(id as u32, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(Some((func, id)))
}



/// The target id a `LoadFn` / `MkClos` site creates its value with: the site's token
/// (`ResolvedTokens::fn_ref_tokens`) when bound — one relaxed load, no hashing — else
/// [`bind_fn_ref`]. `Err` carries the exception to throw.
#[inline]
pub fn fn_ref_id(
    ctx: &VmContext, module: &Module, name: &str, token: Option<&std::sync::atomic::AtomicU32>,
) -> Result<FnId, Value> {
    if let Some(t) = token {
        let id = t.load(std::sync::atomic::Ordering::Relaxed);
        if id != crate::object::tokens::UNRESOLVED { return Ok(FnId(id)); }
    }
    bind_fn_ref(ctx, module, name, token)
}



/// Link the exact function carried by a compiled witness. This uses the same
/// function table and loader as a direct function reference.
pub fn load_method_witness(
    ctx: &VmContext, module: &Module, payload: &[String], slot: usize,
) -> Result<Value, Value> {
    let target = payload.get(slot)
        .and_then(|entry| entry.strip_prefix("$witness:"))
        .filter(|name| !name.is_empty());
    let Some(name) = target else {
        return Err(crate::exec::exception::make_missing_symbol_exception(
            ctx, module, format!("missing method witness in slot {slot}")));
    };
    let id = bind_fn_ref(ctx, module, name, None)?;
    let target = crate::metadata::dispatch::fn_by_id(ctx.funcs(), module, id.0)
        .ok_or_else(|| crate::exec::exception::make_missing_symbol_exception(
            ctx, module, format!("undefined function `{name}`")))?;
    ctx.initialization().ensure_module_inits(Some(name))
        .and_then(|()| ctx.initialization().ensure_callee_owner_init(name, &target.owner_init))
        .map_err(|msg| crate::exec::make_type_init_exception(ctx, module, &msg))?;
    Ok(Value::FuncRef(id))
}

/// The cold half of [`fn_ref_id`]: resolve a function reference's target by name, once,
/// when the value is created — this module's `func_index` first, then the lazy loader
/// (which loads the defining package) — and store the id into the site's token. The same
/// precedence `CallIndirect` used to apply on every call, and the same id space as `Call`
/// tokens ([`fn_by_id`] reads it back).
///
/// Errors surface here, at creation, instead of at the first invocation (runtime-audit
/// §7 P1-2 decision): an unknown name throws a catchable `MissingSymbolException`
/// (`undefined function `…``, the `Call` path's wording) where `CallIndirect` used to
/// fail with an internal error. A lazily loaded target is only representable when
/// `module` is the `FuncTable`'s entry module (every production run); against any
/// other module (unit tests on a bare `VmContext`) it throws instead.
#[inline(never)]
pub fn bind_fn_ref(
    ctx: &VmContext, module: &Module, name: &str, token: Option<&std::sync::atomic::AtomicU32>,
) -> Result<FnId, Value> {
    let id = match module.function_row(name) {
        Some((idx, _)) => idx as u32,
        _ => {
            let Some(lazy) = ctx.loader().try_lookup_function(name) else {
                return Err(crate::exec::exception::make_missing_symbol_exception(
                    ctx, module, format!("undefined function `{name}`")));
            };
            match lazy_call_id((ctx).funcs(), module, &lazy) {
                Some(id) => id as u32,
                None => {
                    let msg = format!(
                        "cannot reference `{name}`: a lazily loaded function has no id outside the VM's entry module");
                    return Err(crate::exec::exception::make_stdlib_exception(ctx, module, "Std.Exception", msg.clone())
                        .unwrap_or_else(|_| Value::Str(msg.into())));
                }
            }
        }
    };
    if let Some(t) = token { t.store(id, std::sync::atomic::Ordering::Relaxed); }
    Ok(FnId(id))
}

/// Allocate a closure: the captured environment as a frozen array, then the closure
/// block. Under a strict heap limit either allocation returns `Null`, which becomes
/// `Std.OutOfMemoryException`.
pub fn make_closure(
    ctx: &VmContext, module: &Module, fn_name: &str, fn_id: FnId, captured: Vec<Value>,
) -> Result<Value, OpError> {
    let env = crate::object::ArrayObj::alloc_frozen(ctx.heap(), &captured);
    finish_closure(ctx, module, fn_name, fn_id, env)
}

/// Both engines capture directly from the current frame. Validate before
/// allocating so the unpublished array initializer only copies values.
pub(crate) fn make_closure_from_regs(
    ctx: &VmContext,
    module: &Module,
    fn_name: &str,
    fn_id: FnId,
    regs: &[Value],
    captures: &[u32],
) -> Result<Value, OpError> {
    for &reg in captures {
        if reg as usize >= regs.len() {
            return Err(OpError::Internal(anyhow::anyhow!(
                "undefined register %{reg}"
            )));
        }
    }
    let env = crate::object::ArrayObj::alloc_frozen_from(ctx.heap(), captures.len(), |i| {
        regs[captures[i] as usize]
    });
    finish_closure(ctx, module, fn_name, fn_id, env)
}

fn finish_closure(
    ctx: &VmContext,
    module: &Module,
    fn_name: &str,
    fn_id: FnId,
    env: Value,
) -> Result<Value, OpError> {
    use crate::exec::exception::make_oom_exception;
    let env = match env {
        Value::Array(env) => env,
        Value::Null => return Err(OpError::Thrown(make_oom_exception(ctx, module,
            format!("cannot allocate closure `{fn_name}` env: heap limit exceeded")))),
        other => return Err(OpError::Internal(anyhow::anyhow!(
            "make_closure: alloc_array returned {other:?}"))),
    };
    let value = ctx.heap().alloc_closure(crate::object::ClosureData { env, fn_id });
    if matches!(value, Value::Null) {
        return Err(OpError::Thrown(make_oom_exception(ctx, module,
            format!("cannot allocate closure `{fn_name}`: heap limit exceeded"))));
    }
    Ok(value)
}

/// Resolve a named callback in the caller's id space. A foreign module's
/// local indices must never be interpreted as this VM's lazy function ids.
pub(crate) fn callback_id(ctx: &VmContext, module: &Module, name: &str) -> Option<usize> {
    if let Some((index, _)) = module.function_row(name) {
        return Some(index);
    }
    let funcs = ctx.funcs();
    if !funcs.is_entry(module) { return None; }
    if let Some(id) = funcs.lazy_id(name) { return Some(id.0 as usize); }
    let loaded = ctx.loader().try_lookup_function(name)?;
    lazy_call_id(funcs, module, &loaded)
}
