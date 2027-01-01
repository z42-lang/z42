//! Virtual-call resolution with loading and exception materialization.
//! The receiver ladder and candidate order are semantic. Pure PIC/slot/name
//! facts are queried through runtime/dispatch; a miss may load a package here.
//! The caller retains responsibility for invoking the resolved target.

use anyhow::{bail, Result};

use crate::metadata::dispatch::{vcall_ic_install, VCallIc};
use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;

use crate::metadata::dispatch::{
    erased_iface_slot_key, iface_slot_method, iface_slot_method_template, receiver_type_id, resolve_virtual,
};
use crate::metadata::dispatch::{primitive_class_name, value_synthetic_type_id};

/// What a virtual call resolved to. The engine decides how to run it.
pub enum VCallTarget<'a> {
    /// Result computed natively without invoking any z42 function (protocol intercepts on
    /// boxed receivers: `GetType` / `GetHashCode` / default struct `ToString`).
    Immediate(Value),
    /// add-value-auto-iequatable: boxed-struct `Equals` whose callee is the **float-free
    /// synthesized body** (reserved name `Equals$1$synth` — a user method cannot produce a
    /// double-`$` segment). The receiver rides in `this`; the single argument stays in the
    /// caller's registers and is compared natively at the invoke site (both engines):
    /// `struct_leaf::struct_value_eq` — no unbox, no IR walk. Not installed into the PIC
    /// (like `Immediate`, the answer is computed per call).
    StructValueEq,
    /// A z42 function — module-local or lazily loaded alike (P1-2 PR 4). `id` is its `FnId`
    /// under `module` (`exec_call::fn_by_id` reads it back; it is also the JIT slot id and the
    /// PIC payload). It is `None` only for a lazily loaded callee when `module` is not the VM's
    /// entry module (unit tests on a bare `VmContext`): such a target runs on the interpreter
    /// and is never cached.
    Local { func: &'a Function, id: Option<usize> },
    /// fix-call-arity-skew: resolution found a definition under the site's key, but its
    /// signature cannot take this call's arguments (primary bare key hit by a version skew).
    /// Carries the `MissingSymbolException` to throw; never installed into the PIC.
    Thrown(Value),
}

pub struct ResolvedVCall<'a> {
    pub target: VCallTarget<'a>,
    /// The `this` the callee receives: the unboxed scalar for a boxed primitive, otherwise the
    /// receiver value itself.
    pub this: Value,
}

/// fix-crosspkg-typeid-collision : tripwire for "the PIC handed back a callee
/// that does not belong to this receiver".
///
/// The PIC compares receiver types by a bare `u32` `TypeId`, so its correctness rests
/// entirely on that id being globally unique (see `tokens::alloc_type_id_block`). When it
/// was not, a hit silently ran another zpkg's method against this receiver's fields — no
/// crash at the call site, just wrong behaviour surfacing arbitrarily far away. This check
/// turns any future regression of that invariant into a panic *at the mis-dispatch*.
///
/// Debug builds only (`cargo test` carries it); compiled out of release, so the hot path
/// is unchanged.
#[cfg(debug_assertions)]
pub fn assert_pic_target(
    ctx: &VmContext, module: &Module, obj_val: &Value, method: &str, callee: &Function,
) {
    // This hierarchy assertion covers ordinary objects. Primitive and boxed
    // dispatch also has native targets and synthetic base-method fallbacks.
    let Value::Object(rc) = obj_val else { return };
    let td = rc.type_desc();
    let callee = callee.name.as_str();
    let Some(declaring) = crate::zpkg::index::type_names::last_top_dot(callee).map(|p| &callee[..p]) else { return };
    if crate::exec::ops::cast::is_subclass_or_eq_td(ctx, &module.type_registry, &td.name, declaring) {
        return;
    }
    panic!(
        "VCall PIC mis-dispatch: receiver `{}` (TypeId {}) calling `{}` resolved to `{}`, \
         declared on `{}` which is not in the receiver's hierarchy. This means two distinct \
         types share a TypeId — see tokens::alloc_type_id_block.",
        td.name, td.id.0, method, callee, declaring
    );
}

#[cfg(not(debug_assertions))]
#[inline(always)]
pub fn assert_pic_target(
    _ctx: &VmContext, _module: &Module, _obj_val: &Value, _method: &str, _callee: &Function,
) {}

/// Resolve a VCall miss using the caller's activation when the slot has a
/// class or method type parameter. Ordinary call sites need no name allocation.
pub fn resolve_frame_vcall<'a>(
    ctx: &'a VmContext, module: &'a Module, obj_val: &Value, method: &str, arity: usize,
    ic: Option<&VCallIc>, caller_type_args: &[std::sync::Arc<str>], caller_this: Option<&Value>,
) -> Result<ResolvedVCall<'a>> {
    if module.private.is_some() && !(method == "ToString" && arity == 0 && matches!(obj_val,
        Value::I64(_) | Value::F64(_) | Value::Char(_) | Value::Bool(_) | Value::Str(_)))
    {
        // Private rows belong to this assembly's interpreter plans. Never
        // publish one as a host FnId or fall back to host lookup on a miss.
        let host = ctx.module().map_or(module, |m| m.as_ref());
        let resolved = match obj_val {
            Value::Null => return null_receiver(ctx, host, method),
            Value::Object(obj) => crate::metadata::private_dispatch::instance_target(
                module, obj.type_desc(), method, arity,
            ),
            _ => Err(format!("Invalid collectible receiver for {method}")),
        };
        let target = match resolved {
            Ok((id, func)) => VCallTarget::Local { func, id: Some(id) },
            Err(message) => VCallTarget::Thrown(crate::exec::exception::make_stdlib_exception(
                ctx, host, "Std.InvalidOperationException", message,
            )?),
        };
        return Ok(ResolvedVCall { target, this: *obj_val });
    }
    if let Some((interface, arguments, member)) = iface_slot_method_template(method) {
        let env = crate::exec::type_param_env::TypeParamEnv::new(caller_type_args, caller_this);
        let bound = env.substituted(ctx, arguments);
        // What the callee is a fact of, besides this site: the type of the value dispatch
        // resolves against, and the spelling that selects the slot — the binding for an object;
        // for an interface reference, the interface it was projected through (its exact source
        // names the slot looked up). A view with a legacy spelling has a second fallback the
        // spelling decides, so it is resolved every time.
        let underlying;
        let source;
        let memory_key: Option<(&Value, &str)> = match obj_val {
            Value::InterfaceRef(view) => {
                underlying = view.receiver();
                source = view.source();
                if same_interface(source.as_str(), interface) {
                    matches!(view.legacy(), Value::Null).then(|| (&underlying as &Value, source.as_str()))
                } else {
                    Some((&underlying, bound.as_ref()))
                }
            }
            _ => Some((obj_val, bound.as_ref())),
        };
        let receiver = memory_key.and_then(|(subject, _)| receiver_type_id(subject));
        // A pair this site resolved before is answered without spelling out the slot key and
        // looking it up.
        if let Some((subject, select)) = memory_key {
            if let Some(id) = ic.and_then(|ic| receiver.and_then(|r| ic.template_hit(r, select))) {
                if let Some(func) = crate::metadata::dispatch::fn_by_id(ctx.funcs(), module, id as u32) {
                    return Ok(ResolvedVCall {
                        target: VCallTarget::Local { func, id: Some(id) },
                        this: subject.clone(),
                    });
                }
            }
        }
        let key = template_slot_key(interface, &bound, member);
        let resolved = resolve_vcall(ctx, module, obj_val, &key, arity, None)?;
        // Only a function that takes the resolved-against value itself is remembered: a throw,
        // a value computed here, or a scalar split out of a box is answered per call, as before.
        if let (Some(ic), Some(receiver), Some((subject, select)), VCallTarget::Local { id: Some(id), .. }) =
            (ic, receiver, memory_key, &resolved.target)
        {
            if is_receiver_itself(&resolved.this, subject) {
                ic.template_install(receiver, select, *id);
            }
        }
        return Ok(resolved);
    }
    resolve_vcall(ctx, module, obj_val, method, arity, ic)
}

/// Whether `this` is the receiver object handed through unchanged.
fn is_receiver_itself(this: &Value, obj_val: &Value) -> bool {
    match (this, obj_val) {
        (Value::Object(a), Value::Object(b)) => crate::object::ObjRef::ptr_eq(a, b),
        _ => false,
    }
}

/// Whether an interface reference's source is the interface `interface` (type arguments aside).
fn same_interface(source: &str, interface: &str) -> bool {
    let erased = crate::zpkg::index::type_names::erased;
    erased(source) == erased(interface)
}

/// Slow path (PIC miss): walk the receiver-kind ladder and resolve the callee. `arity` is the
/// explicit argument count (excluding `this`). Installs the PIC entry when possible.
/// Resolve a `VCall` target, then check the bound definition's signature against the call.
///
/// fix-call-arity-skew: the single choke point for **both** backends (`jit_vcall` shares it).
/// The check runs on every resolution, but resolution itself only happens on a PIC miss
/// (or for a target that cannot be cached: no receiver type id, or no `FnId`) — a PIC hit
/// never reaches here, so the steady-state hot path is unchanged. A mismatching target is
/// also refused by `install_ic`, so it can never be cached and bypass this check next time.
pub fn resolve_vcall<'a>(
    ctx: &'a VmContext, module: &'a Module, obj_val: &Value, method: &str, arity: usize,
    ic: Option<&VCallIc>,
) -> Result<ResolvedVCall<'a>> {
    if let Value::InterfaceRef(view) = obj_val {
        return resolve_interface_ref_vcall(ctx, module, *view, method, arity);
    }
    // Null receiver: never cached (`receiver_type_id(Null)` is `None`, so the PIC check above
    // this call already missed on the existing tag match) ⇒ the check costs the hit path
    // nothing. Catchable `NullReferenceException`, same text in both engines.
    if matches!(obj_val, Value::Null) {
        return null_receiver(ctx, module, iface_slot_method(method).unwrap_or(method));
    }
    // fix-interface-overload-dispatch: an interface call site names an interface *slot*
    // (`Demo.IFoo<string>#Get`). Translate it into the key of the method that implements the
    // slot on this receiver's type, then resolve that key exactly like a class call. Miss
    // (receiver type compiled without a slot table) → the bare method name, i.e. the
    // pre-slot behaviour.
    let slot_impl;
    let method: &str = match iface_slot_method(method) {
        None => method,
        Some(bare) => {
            slot_impl = resolve_iface_slot::<true>(ctx, module, obj_val, method);
            slot_impl.as_deref().unwrap_or(bare)
        }
    };
    resolve_checked_vcall(ctx, module, obj_val, method, arity, ic)
}

// Keep key construction out of the cached dispatch path.
#[inline(never)]
fn template_slot_key(interface: &str, bound: &str, member: &str) -> String {
    let closed = !crate::zpkg::index::type_param_markers::has_markers(bound);
    let extra = if closed { bound.len() + 3 } else { 0 };
    let mut key = String::with_capacity(interface.len() + extra + 1 + member.len());
    key.push_str(interface);
    if closed {
        key.push_str("<@");
        crate::zpkg::index::type_names::append_canonical_args(bound, &mut key);
        key.push('>');
    }
    key.push('#');
    key.push_str(member);
    key
}

/// Keep the member suffix (including '#') verbatim. A legacy retry can
/// reuse the buffer from a failed exact probe.
fn projected_slot_key<'a>(
    method: &'a str, interface: &str, source: &str, scratch: &'a mut String,
) -> &'a str {
    if source == interface {
        return method;
    }
    let suffix = &method[interface.len()..];
    scratch.clear();
    scratch.reserve(source.len() + suffix.len());
    scratch.push_str(source);
    scratch.push_str(suffix);
    scratch
}

#[cold]
fn resolve_interface_ref_vcall<'a>(
    ctx: &'a VmContext,
    module: &'a Module,
    view: crate::object::InterfaceRef,
    method: &str,
    arity: usize,
) -> Result<ResolvedVCall<'a>> {
    let receiver = view.receiver();
    if let Some((interface, _)) = method.rsplit_once('#') {
        let source = view.source();
        if same_interface(source.as_str(), interface) {
            let mut scratch = String::new();
            let key = projected_slot_key(method, interface, source.as_str(), &mut scratch);
            if let Some(implementation) = resolve_iface_slot::<false>(ctx, module, &receiver, key) {
                return resolve_checked_vcall(ctx, module, &receiver, &implementation, arity, None);
            }
            // Older and open generic implementers can have only the ordinary
            // source slot. Reuse its dispatch rules, keeping the target out of lookup.
            if let Value::Str(legacy) = view.legacy() {
                let legacy_key = projected_slot_key(method, interface, legacy.as_str(), &mut scratch);
                return resolve_vcall(ctx, module, &receiver, legacy_key, arity, None);
            }
            bail!("VCall: missing source interface slot `{key}`");
        }
    }
    resolve_vcall(ctx, module, &receiver, method, arity, None)
}

fn resolve_checked_vcall<'a>(
    ctx: &'a VmContext, module: &'a Module, obj_val: &Value, method: &str, arity: usize,
    ic: Option<&VCallIc>,
) -> Result<ResolvedVCall<'a>> {
    let resolved = resolve_vcall_unchecked(ctx, module, obj_val, method, arity, ic)?;
    let phys = arity + 1;   // + receiver
    let (name, sig) = match &resolved.target {
        VCallTarget::Local { func, .. } =>
            (func.name.as_str(), crate::metadata::dispatch::call_arity(func)),
        // StructValueEq 只在 arity==1 的 Equals 解析路产生（发射侧恒等），无需签名核对。
        VCallTarget::Immediate(_) | VCallTarget::Thrown(_) | VCallTarget::StructValueEq => return Ok(resolved),
    };
    if let Some(exc) = crate::exec::symbol_resolution::wrong_arity_exception(ctx, module, name, sig, phys) {
        return Ok(ResolvedVCall { target: VCallTarget::Thrown(exc), this: resolved.this });
    }
    Ok(resolved)
}

/// fix-interface-overload-dispatch: the vtable key of the method implementing interface slot
/// `key` on `obj_val`'s runtime type, from the slot aliases `merge_with_base` installed into
/// `vtable_index` (the compiler matched slot → implementation by signature). Probes the exact
/// key, then its erased form, on the receiver's type and then on its erased generic
/// definition (instantiations whose descriptor carries no table of its own). `None` when the
/// type has no matching slot.
fn resolve_iface_slot<const ALLOW_ERASED: bool>(
    ctx: &VmContext, module: &Module, obj_val: &Value, key: &str,
) -> Option<String> {
    use crate::metadata::dispatch::iface_slot_implementation;
    let lookup = |name: &str| ctx.loader().resolve_module_type(module, name);
    let probe_with_def = |td: &crate::object::TypeDesc| -> Option<String> {
        if let Some(hit) = iface_slot_implementation(td, key) {
            return Some(hit.to_owned());
        }
        // Build the erased spelling once on a miss and reuse it for the definition.
        let erased = if ALLOW_ERASED { erased_iface_slot_key(key) } else { None };
        let fallback = |ty| erased.as_deref().and_then(|k| iface_slot_implementation(ty, k));
        if let Some(hit) = fallback(td) { return Some(hit.to_owned()); }
        let def = lookup(crate::object::TypeDesc::erased_definition_name(&td.name)?)?;
        iface_slot_implementation(&def, key).or_else(|| fallback(&def)).map(str::to_owned)
    };
    match obj_val {
        Value::Object(rc) => probe_with_def(rc.type_desc()),
        Value::BoxedStruct(gc) => probe_with_def(gc.type_desc()),
        other => probe_with_def(&*lookup(primitive_class_name(other)?)?),
    }
}

/// `VCall` on a null receiver → `exec::ops::object::OpError::null_call`, materialised as the target's
/// `Thrown` (both engines already propagate that arm as a catchable throw). Without the stdlib
/// exception classes (bare-module unit tests) it is the shared `<class>: <msg>` internal error.
#[cold]
#[inline(never)]
fn null_receiver<'a>(ctx: &VmContext, module: &Module, method: &str) -> Result<ResolvedVCall<'a>> {
    let exc = crate::exec::ops::object::OpError::null_call(method).into_exception(ctx, Some(module))?;
    Ok(ResolvedVCall { target: VCallTarget::Thrown(exc), this: Value::Null })
}

fn resolve_vcall_unchecked<'a>(
    ctx: &'a VmContext, module: &'a Module, obj_val: &Value, method: &str, arity: usize,
    ic: Option<&VCallIc>,
) -> Result<ResolvedVCall<'a>> {
    // ── 1. boxed primitive (add-primitive-value-boxing → unify Phase 2 R3) ────────────────
    // `boxed_scalar` splits the scalar back out; methods run against the primitive struct
    // body with `this = scalar` (same source as the unboxed primitive). GetType must keep the
    // box: unboxing would report the scalar's *default* class (I64 → Int32) and lose the
    // precise width (Std.Int64 …), so it goes straight to `builtin_obj_get_type`.
    if let Value::BoxedStruct(gc) = obj_val {
        if let Some(scalar) = gc.borrow().boxed_scalar() {
            if method == "GetType" && arity == 0 {
                let ty = (ctx.core().object_protocol().get_type)(ctx, &obj_val)?;
                return Ok(ResolvedVCall { target: VCallTarget::Immediate(ty), this: obj_val.clone() });
            }
            // make-enum-distinct-type 1.5: an enum box carries the enum's own TypeDesc, so
            // `ToString` resolves to the member name (C# `Enum.ToString`) off the existing
            // `enum_members` metadata. Without this arm the candidate walk below finds no
            // `Color.ToString`, falls back to `Std.Object.ToString` with `this = I64` and
            // dies in `__obj_to_str: expected an object`. Undefined value → the number,
            // same as C#.
            if let (Value::I64(bits), "ToString", 0) = (&scalar, method, arity) {
                if let Some(name) = gc.type_desc().enum_member_name(*bits) {
                    return Ok(ResolvedVCall {
                        target: VCallTarget::Immediate(Value::Str(name.into())),
                        this: obj_val.clone(),
                    });
                }
            }
            // make-enum-distinct-type 1.5: an enum declares no methods of its own, so the
            // remaining `Object` protocol (`Equals` / `GetHashCode`) has nothing to walk to
            // and used to land on `Std.Object.Equals` → `__obj_equals`, whose `_ => false`
            // arm answered **false even for `Color.Green.Equals(Color.Green)`**. Resolve
            // against the underlying type instead — z42 backs every enum with i64
            // (`z42.core/src/Type.z42`), and `Std.Int64.Equals(long)` is exactly the
            // value comparison wanted, the same method a boxed `long` would reach.
            // (`ToString` never gets here: the enum arm above returns the member name.)
            let class_name = gc.type_desc().name.clone();
            if gc.type_desc().class_flags & crate::zpkg::ir::CLASS_FLAG_ENUM != 0 {
                if let Some(target) = resolve_own_slot(ctx, module, &class_name, method, arity) {
                    return Ok(ResolvedVCall { target, this: scalar });
                }
                match resolve_by_candidates(ctx, module, "Std.Int64", method, arity, true, None, ic) {
                    Some(target) => return Ok(ResolvedVCall { target, this: scalar }),
                    None => bail!("VCall on boxed `{}`: method `{}` (arity {}) not found", class_name, method, arity),
                }
            }
            match resolve_by_candidates(ctx, module, &class_name, method, arity, true, None, ic) {
                Some(target) => return Ok(ResolvedVCall { target, this: scalar }),
                None => bail!("VCall on boxed `{}`: method `{}` (arity {}) not found", class_name, method, arity),
            }
        }
    }

    if let Value::BoxedStruct(b) = obj_val {
        if arity == 0 && method == "GetType" {
            let ty = (ctx.core().object_protocol().get_type)(ctx, obj_val)?;
            return Ok(ResolvedVCall { target: VCallTarget::Immediate(ty), this: *obj_val });
        }
        let name = &b.type_desc().name;
        if arity == 1 && method == "Equals" {
            let synth_key = format!("{name}.Equals$1$synth");
            if target_by_name(ctx, module, &synth_key).is_some() {
                return Ok(ResolvedVCall { target: VCallTarget::StructValueEq, this: *obj_val });
            }
        }
        use crate::zpkg::index::{STD_OBJECT, STD_VALUE_TYPE};
        let target = resolve_own_slot(ctx, module, name, method, arity)
            // Equal-layout instantiations share the definition's member bodies.
            .or_else(|| {
                let definition = crate::object::TypeDesc::erased_definition_name(name)?;
                resolve_own_slot(ctx, module, definition, method, arity)
            })
            .or_else(|| resolve_own_slot(ctx, module, STD_VALUE_TYPE, method, arity))
            .or_else(|| resolve_own_slot(ctx, module, STD_OBJECT, method, arity));
        let target = match target {
            Some(VCallTarget::Local { func, .. })
                if method == "Equals" && arity == 1
                    && (func.method_flags & crate::zpkg::ir::METHOD_FLAG_SHARED_FLOAT_STRUCT_EQUALS) != 0 =>
            {
                resolve_own_slot(ctx, module, STD_VALUE_TYPE, method, arity)
            }
            other => other,
        };
        return match target {
            Some(target) => {
                if let Some(key) = receiver_type_id(obj_val) {
                    install_ic(ic, arity, key, &target);
                }
                Ok(ResolvedVCall { target, this: *obj_val })
            }
            None => bail!("VCall on boxed struct `{name}`: method `{method}` (arity {arity}) not found"),
        };
    }

    // ── 3. primitive-as-struct (L3-G4b) ───────────────────────────────────────────────────
    // Primitives dispatch through their stdlib struct's method (`Value::I64.CompareTo` →
    // `Std.Int32.CompareTo`). The IR may carry the unmangled name when the static receiver
    // type is `object`, while IrGen emits overloads with a `$<arity>` suffix — both spellings
    // are probed. `Std.Object.{m}` is the fallback for protocol methods a primitive does not
    // override (notably `GetType`). A primitive that resolves nothing falls through to the
    // object rung, which reports the non-object receiver (unchanged diagnostics).
    if let Some(class_name) = primitive_class_name(obj_val) {
        let synth = value_synthetic_type_id(obj_val);
        if let Some(target) = resolve_by_candidates(ctx, module, class_name, method, arity, false, synth, ic) {
            return Ok(ResolvedVCall { target, this: obj_val.clone() });
        }
    }

    // ── 4. object: vtable → resolve_virtual → lazy hierarchy walk ─────────────────────────
    let type_desc = match obj_val {
        Value::Object(rc) => rc.clone_type_desc(),
        other => bail!("VCall: expected object, got {:?} (method `{}`)", other, method),
    };
    let recv_type = type_desc.id.0;

    // GetType belongs to the host Object protocol. A private base chain
    // cannot be walked through the host's nominal registry.
    if method == "GetType" && arity == 0 && module.private.is_none()
        && matches!(obj_val, Value::Object(obj) if super::shared_interface::is_plugin(ctx, obj))
    {
        let target = target_by_name(ctx, module, "Std.Object.GetType")
            .ok_or_else(|| anyhow::anyhow!("Missing Std.Object.GetType"))?;
        return Ok(ResolvedVCall { target, this: *obj_val });
    }

    // A specialization embeds offsets for one declaration. Its inherited slot
    // may still point to a base body after the ordinary method was overridden.
    if let Some((ordinary, arguments)) = method.split_once(':') {
        // Name lookup also sees static functions. Like vtable construction,
        // exclude them even when their arity happens to accept the receiver.
        let instance = |name: &str| target_by_name(ctx, module, name)
            .filter(|target| matches!(target, VCallTarget::Local { func, .. } if !func.is_static));
        let probe = |owner: &str| instance(&format!("{owner}.{method}"));
        let target = probe(&type_desc.name)
            .or_else(|| crate::object::TypeDesc::erased_definition_name(&type_desc.name).and_then(probe))
            .or_else(|| {
                // An unoverridden method still belongs to its declaring base.
                let slot = *type_desc.vtable_index.get(ordinary)?;
                let (_, declaration) = type_desc.vtable.get(slot)?;
                instance(&format!("{declaration}:{arguments}"))
            })
            .ok_or_else(|| anyhow::anyhow!("VCall: function `{}.{method}` not found", type_desc.name))?;
        install_ic(ic, arity, recv_type, &target);
        return Ok(ResolvedVCall { target, this: *obj_val });
    }

    // 4a. vtable_index (fastest; pre-built descriptor). fix-jit-vcall-overload-dispatch: this
    //     is consulted FIRST because it maps a (possibly overloaded) method name to the exact
    //     override slot the compiler bound the site to; `resolve_virtual`'s `Class.method`
    //     string walk would pick whichever same-named function it hits first.
    if let Some(&slot) = type_desc.vtable_index.get(method) {
        let n = type_desc.vtable[slot].1.as_str();
        if let Some(target) = target_by_name(ctx, module, n) {
            install_ic(ic, arity, recv_type, &target);
            return Ok(ResolvedVCall { target, this: obj_val.clone() });
        }
    }
    // 4b. module class hierarchy (`<class>.<method>` at each level, intra-zpkg).
    if let Ok(f) = resolve_virtual(module, &type_desc.name, method) {
        if let Some(target) = target_by_name(ctx, module, &f.name) {
            install_ic(ic, arity, recv_type, &target);
            return Ok(ResolvedVCall { target, this: obj_val.clone() });
        }
    }
    // 4c. lazy hierarchy walk: base chain via `module.classes` first, then the global type
    //     registry for cross-zpkg bases (e.g. `Stream` in z42.io, subclass in z42.net;
    //     `Std.Object.GetType` reached through a `Std.TestFailure` receiver).
    let mut cur = type_desc.name.clone();
    // Lazy bases can cross packages, so the local declaration count is not
    // a bound. Keep only names already traversed on this fallback path.
    let mut visited = rustc_hash::FxHashSet::default();
    loop {
        let candidate = format!("{}.{}", cur, method);
        if let Some(target) = target_by_name(ctx, module, &candidate) {
            install_ic(ic, arity, recv_type, &target);
            return Ok(ResolvedVCall { target, this: obj_val.clone() });
        }
        // complete-generic-class-identity P1: the erased-name retry must happen at **every** level
        // of the chain, not only at the receiver's own. "Identity is per-instantiation, code is
        // shared" holds at each level: `class DInt : GBox<int> {}` has an *instantiation* as its
        // base, whose members only exist under the erased spelling `GBox.Tag`. The retry used to
        // live after the loop and only looked at `type_desc.name`, so an instantiation appearing
        // as a *base* was unreachable ⇒ `VCall: function Demo.DInt.Tag not found` (measured).
        //
        // Doing it per level also fixes the ordering: an override on the receiver's own erased
        // definition now wins over a same-named method on a *base*, which the post-loop placement
        // got backwards.
        if let Some(r) = try_erased_level(ctx, module, &cur, method, obj_val) {
            return Ok(r);
        }
        let next = module.classes.iter()
            .find(|c| c.name == cur)
            .and_then(|c| c.base_class.clone())
            .or_else(|| {
                if cur == type_desc.name {
                    type_desc.nominal_base_name().map(str::to_owned)
                } else {
                    ctx.loader().resolve_module_type(module, &cur)
                        .and_then(|td| td.nominal_base_name().map(str::to_owned))
                }
            });
        let Some(base) = next else { break };
        visited.insert(cur);
        if visited.contains(&base) { break; }
        cur = base;
    }
    bail!("VCall: function `{}.{}` not found", type_desc.name, method)
}

/// generic-struct-erased-slot-value-copy: **identity is per-instantiation, code is shared.**
///
/// Every used instantiation gets its own TypeDesc (`MyList<int>`), but members are only
/// re-emitted for instantiations whose *layout* differs from the definition. For the rest the
/// definition's `MyList.Add` is the one and only body, so a miss on an instantiated name must
/// retry under the erased base name. Same shape as `try_struct_backed`'s "full name first,
/// erased second" — and it only runs on the miss path, so hot dispatch is untouched.
///
/// Returns `None` for a non-instantiated name (no `<`), which is the common case.
fn try_erased_level<'a>(
    ctx: &'a VmContext,
    module: &'a Module,
    cur: &str,
    method: &str,
    obj_val: &Value,
) -> Option<ResolvedVCall<'a>> {
    let lt = cur.find('<')?;
    let erased = &cur[..lt];
    if let Ok(f) = resolve_virtual(module, erased, method) {
        if let Some(target) = target_by_name(ctx, module, &f.name) {
            return Some(ResolvedVCall { target, this: obj_val.clone() });
        }
    }
    let direct = format!("{}.{}", erased, method);
    let target = target_by_name(ctx, module, &direct)?;
    Some(ResolvedVCall { target, this: obj_val.clone() })
}

/// Probe the `{class}.{method}` candidate spellings for a non-object receiver, in order:
/// `{c}.{m}$arity` / `{c}.{m}` (or the reverse when `arity_first == false`, the primitive path's
/// historical order), then the bare canonical slot when the operand is a resolved full key
/// (`Name$arity$types`, stabilize-instance-dispatch-keys PR-1 — inert while operands carry no
/// `$`), then the same three against `Std.Object`. Each spelling probes the module then
/// the lazy loader before advancing. An eligible hit from either source installs the PIC.
fn resolve_by_candidates<'a>(
    ctx: &'a VmContext, module: &'a Module, class_name: &str, method: &str, arity: usize,
    arity_first: bool, ic_key: Option<u32>, ic: Option<&VCallIc>,
) -> Option<VCallTarget<'a>> {
    use crate::zpkg::index::STD_OBJECT;
    use std::fmt::Write;

    // One scratch key per miss. Reserve the separator and a typical `$NN` suffix.
    let mut name = String::with_capacity(class_name.len().max(STD_OBJECT.len()) + method.len() + 4);
    let bare = method.split_once('$').map(|(slot, _)| (slot, false));
    for cls in [class_name, STD_OBJECT] {
        name.clear();
        name.push_str(cls);
        name.push('.');
        let prefix_len = name.len();
        let spellings = [(method, arity_first), (method, !arity_first)];
        for (slot, suffix) in spellings.into_iter().chain(bare) {
            name.truncate(prefix_len);
            name.push_str(slot);
            if suffix {
                write!(name, "${arity}").expect("writing to a String cannot fail");
            }
            if let Some(target) = target_by_name(ctx, module, &name) {
                if let Some(key) = ic_key { install_ic(ic, arity, key, &target); }
                return Some(target);
            }
        }
    }
    None
}

/// Probe a single declaring type before continuing up the value type base chain.
fn resolve_own_slot<'a>(
    ctx: &'a VmContext, module: &'a Module, class_name: &str, method: &str, arity: usize,
) -> Option<VCallTarget<'a>> {
    let names = [format!("{}.{}${}", class_name, method, arity), format!("{}.{}", class_name, method)];
    names.iter().find_map(|name| target_by_name(ctx, module, name))
}

/// Bind one candidate name: this module's `func_index` first, then the lazy loader (which may
/// load the defining package) — the precedence every rung has always used. The result carries
/// the callee's `FnId` under `module` (P1-2 PR 4), so a lazily loaded target is cached and
/// dispatched exactly like a module-local one.
fn target_by_name<'a>(ctx: &'a VmContext, module: &'a Module, name: &str) -> Option<VCallTarget<'a>> {
    if let Some((idx, func)) = module.function_row(name) {
        return Some(VCallTarget::Local { func, id: Some(idx) });
    }
    let lazy = ctx.loader().try_lookup_function(name)?;
    // Every function the loader hands out is registered in the VM's `FuncTable` (it is the
    // loader's registry), whose slot keeps it alive for the VM's lifetime — so borrow it from
    // there instead of carrying the `Arc`.
    let id = lazy.id.get();
    let func = id.and_then(|id| ctx.funcs().get(id)).filter(|g| std::ptr::eq(*g, &*lazy));
    debug_assert!(func.is_some(), "VCall: lazily loaded `{name}` is not registered in the FuncTable");
    let func = func?;
    Some(VCallTarget::Local { func, id: crate::metadata::dispatch::lazy_call_id((ctx).funcs(), module, func) })
}

/// Install a PIC entry — **only** for a target with a `FnId` under the site's module and whose
/// signature takes this call's arguments (fix-call-arity-skew): a cached mismatch would be
/// dispatched straight from the PIC on every later call, bypassing the check in
/// [`resolve_vcall`].
#[inline]
fn install_ic(ic: Option<&VCallIc>, arity: usize, recv_type: u32, target: &VCallTarget<'_>) {
    let (Some(ic), VCallTarget::Local { func, id: Some(id) }) = (ic, target) else { return };
    if crate::metadata::dispatch::call_arity(func).accepts(arity + 1) {
        vcall_ic_install(ic, recv_type, *id as u32);
    }
}

#[cfg(test)]
#[path = "vcall_tests.rs"]
mod vcall_tests;
