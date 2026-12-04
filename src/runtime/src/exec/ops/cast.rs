//! Type-test execution and on-demand resolution; pure predicates live in runtime/dispatch.
use crate::object::{TypeDesc, Value};
use crate::vm::VmContext;
use crate::metadata::dispatch::isa::*;
use crate::metadata::{ids::tokens::TypeKeyCell, Module};

/// A bound type name can differ on every invocation of a generic instruction.
/// Only the declared target may reuse the instruction's cached key.
fn resolve_target<'a>(
    declared: &'a str, site: &'a TypeKeyCell, bound: Option<&'a str>, fresh: &'a TypeKeyCell,
) -> (&'a str, &'a TypeKeyCell) {
    bound.map_or((declared, site), |name| (name, fresh))
}

/// Test a value against the instruction target after generic substitution.
pub fn is_instance(
    ctx: &VmContext, module: &Module, value: &Value, declared: &str, site: &TypeKeyCell, bound: Option<&str>,
) -> bool {
    let fresh = TypeKeyCell::new();
    let (target, key) = resolve_target(declared, site, bound, &fresh);
    let receiver;
    let value = if let Value::InterfaceRef(view) = value {
        if view.matches_target(target) { return true; }
        receiver = view.receiver();
        &receiver
    } else {
        value
    };
    if bound.is_some() && bound_param_extra_isa(ctx, &module.type_registry, value, target) {
        return true;
    }
    match value {
        Value::StructRef { idx, frame_id } => struct_ref_isa(ctx, &module.type_registry, *idx, *frame_id, target),
        Value::StructRefHeap { idx, frame_id } => struct_view_isa(ctx, &module.type_registry, *idx, *frame_id, target),
        Value::BoxedStruct(b) => is_object_root(target) || boxed_struct_exact_type(b, target)
            || isa_object(ctx, &module.type_registry, b.type_desc(), b.type_args_handle(), target, key),
        Value::Null => false,
        other => reference_or_primitive_matches(ctx, module, other, target, key),
    }
}

/// Cast a value for the current frame. Only materializing a struct copy needs the
/// destination frame ID. A type mismatch returns null; storage failures propagate.
pub fn as_cast(
    ctx: &VmContext, module: &Module, value: Value, declared: &str, site: &TypeKeyCell,
    bound: Option<&str>, frame_id: impl FnOnce() -> u32,
) -> anyhow::Result<Value> {
    let fresh = TypeKeyCell::new();
    let (target, key) = resolve_target(declared, site, bound, &fresh);
    let value = if let Value::InterfaceRef(view) = value {
        if is_object_root(target) || view.matches_target(target) { return Ok(value); }
        view.receiver()
    } else {
        value
    };
    if bound.is_some() && bound_param_extra_isa(ctx, &module.type_registry, &value, target) {
        return Ok(value);
    }
    match &value {
        Value::BoxedStruct(b) => {
            if boxed_struct_exact_type(b, target) {
                if let Some(scalar) = b.borrow().boxed_scalar() {
                    return Ok(scalar);
                }
                return super::structs::unbox_struct(ctx, frame_id(), b);
            }
            let matches = is_object_root(target)
                || isa_object(ctx, &module.type_registry, b.type_desc(), b.type_args_handle(), target, key);
            Ok(if matches { value } else { Value::Null })
        }
        Value::StructRefHeap { idx, frame_id: owner } =>
            super::structs::copy_struct_view_out(ctx, frame_id(), *idx, *owner),
        Value::StructRef { .. } | Value::Null => Ok(value),
        other if reference_or_primitive_matches(ctx, module, other, target, key) => Ok(value),
        _ => Ok(Value::Null),
    }
}

fn is_object_root(target: &str) -> bool {
    matches!(target, "Object" | "Std.Object")
}

fn reference_or_primitive_matches(
    ctx: &VmContext, module: &Module, value: &Value, target: &str, key: &TypeKeyCell,
) -> bool {
    match value {
        Value::Object(rc) => isa_object(ctx, &module.type_registry, rc.type_desc(), rc.type_args_handle(), target, key),
        Value::Array(rc) => array_isa_in_registry(ctx, Some(module), &rc.borrow().element_type(), target),
        other => crate::metadata::dispatch::receiver::prim_isa(other, target),
    }
}

/// Array type tests consult the declaring module and its loader only when a
/// mismatching bare name could be an erased type argument.
pub fn array_isa_in_registry(
    ctx: &VmContext,
    module: Option<&crate::metadata::Module>,
    elem: &str,
    target: &str,
) -> bool {
    array_isa_with_nominal_types(elem, target, |name| array_type_is_registered(ctx, module, name))
}

pub(crate) fn array_type_is_registered(ctx: &VmContext, module: Option<&crate::metadata::Module>, name: &str) -> bool {
    module.is_some_and(|m| m.type_registry.contains_key(name))
        || ctx.loader().try_lookup_type(name).is_some_and(|td| td.name.as_str() == name)
}

// ── Subclass check ───────────────────────────────────────────────────────────

/// Returns true if `derived` equals `target`, is a subclass, or (when `target`
/// is an interface) implements it — checked against the TypeDesc registry.
///
/// Name-only entry (reflection, debug assertions): finds `derived`'s descriptor (main module's
/// `type_registry` first, then `ctx.try_lookup_type`, so lazily loaded classes such as
/// `Std.TestFailure` in z42.harness participate) and answers through the same id-keyed caches as
/// [`isa_td`]; the target's key is looked up by name each call (cold path).
///
/// add-reflection-assignable-from: at each level the type's declared interfaces (FQ-named) are
/// compared against `target` — so `circle is IShape` / `as IShape` / `IsAssignableFrom` work for
/// interfaces; transitive interfaces too (`iface_reaches_td`).
pub fn is_subclass_or_eq_td(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    derived: &str,
    target: &str,
) -> bool {
    if derived == target {
        return true;
    }
    let Some(td) = registry.get(derived).cloned().or_else(|| ctx.loader().try_lookup_type(derived)) else {
        return constructed_name_isa(ctx, registry, derived, target);
    };
    if td.name != derived && derived.contains('<') {
        return constructed_name_isa(ctx, registry, derived, target);
    }
    if !td.id.is_resolved() {
        return is_subclass_or_eq_td_walk(ctx, registry, derived, target, &[]);
    }
    let key = target_key(ctx, registry, target);
    isa_keyed(ctx, registry, &td, target, key)
}

/// [`is_subclass_or_eq_td`] for a constructed name no package declares a descriptor for
/// (`Std.Collections.List<int>` — an imported generic instantiated elsewhere): the type an
/// instance carrying the definition's descriptor plus these arguments has, answered the way
/// [`isa_object`] answers for such an instance.
fn constructed_name_isa(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    derived: &str,
    target: &str,
) -> bool {
    let def = crate::zpkg::index::type_names::erased(derived);
    if def.len() == derived.len() {
        return false;
    }
    let args = crate::object::type_args_from_name(derived);
    if let Some(v) = erased_instance_matches(def, &args, target, |name| {
        registry.contains_key(name) || array_type_is_registered(ctx, None, name)
    }) {
        return v;
    }
    if target.contains('<') {
        let td = registry.get(def).cloned().or_else(|| ctx.loader().try_lookup_type(def));
        if td.is_some_and(|td| td.has_bound_ancestry_metadata()) {
            return is_subclass_or_eq_td_walk(ctx, registry, def, target, &args);
        }
    }
    is_subclass_or_eq_td(ctx, registry, def, target)
}

/// Type test for a **receiver descriptor** — the single entry used by interp `is` / `as` /
/// typed `catch` and their JIT helpers. `key` is the site's cached target key
/// ([`TypeKeyCell`](crate::metadata::ids::tokens::TypeKeyCell): instruction / exception-table row /
/// a `static`), resolved here on first use. Then: `ctx.runtime.isa_cache` keyed by
/// `(td.id, key)` (one load on a hit) → `subclass_memo` → base/interface chain walk.
///
/// Descriptors without an id (`UNRESOLVED`: transient fallbacks, native-handle singletons)
/// are answered by the walk and never cached.
#[inline]
pub fn isa_td(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    td: &TypeDesc,
    target: &str,
    key: &crate::metadata::ids::tokens::TypeKeyCell,
) -> bool {
    if !td.id.is_resolved() {
        return td.name == target || is_subclass_or_eq_td_walk(ctx, registry, &td.name, target, &[]);
    }
    let k = match key.get() {
        Some(k) => k,
        None => {
            let k = target_key(ctx, registry, target);
            key.set(k);
            k
        }
    };
    isa_keyed(ctx, registry, td, target, k)
}

/// Type test for an **object** receiver: [`isa_td`] plus the one thing a descriptor alone cannot
/// answer — the per-instance type arguments of an *erased* generic instance.
///
/// A generic instantiated in its own package gets an identity descriptor (`Demo.Box<Demo.Entry>`)
/// and [`isa_td`] compares names. A generic **imported** from another package (`new List<Entry>()`
/// in user code) has no such descriptor: the object carries the definition's descriptor
/// (`Std.Collections.List`) plus its type arguments (`["Demo.Entry"]`) on the instance. The test
/// `o is List<Entry>` (target `Std.Collections.List<Demo.Entry>`) must read those arguments, or
/// it is false for every instantiation — `o as List<Entry>` was always null.
#[inline]
pub fn isa_object(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    td: &TypeDesc,
    inst_args: crate::object::TypeArgs,
    target: &str,
    key: &crate::metadata::ids::tokens::TypeKeyCell,
) -> bool {
    if inst_args.is_empty() {
        return isa_td(ctx, registry, td, target, key);
    }
    // A generic definition id is shared by every imported instantiation, so the descriptor
    // cache cannot hold these verdicts. For concrete arguments the answer is a fact of
    // (definition, arguments, target): memoised by ids, the name walk runs only the first time.
    if td.id.is_resolved() && inst_args.is_concrete() {
        let k = match key.get() {
            Some(k) => k,
            None => {
                let k = target_key(ctx, registry, target);
                key.set(k);
                k
            }
        };
        let memo = (td.id.0, inst_args.id(), k);
        if let Some(v) = ctx.runtime.inst_isa_memo.lock().get(&memo) {
            return *v;
        }
        let v = instance_isa(ctx, registry, td, &inst_args, target, key);
        ctx.runtime.inst_isa_memo.lock().insert(memo, v);
        return v;
    }
    instance_isa(ctx, registry, td, &inst_args, target, key)
}

#[inline(never)]
fn instance_isa(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    td: &TypeDesc,
    inst_args: &[String],
    target: &str,
    key: &crate::metadata::ids::tokens::TypeKeyCell,
) -> bool {
    if let Some(v) = erased_instance_matches(&td.name, inst_args, target, |name| {
        registry.contains_key(name) || array_type_is_registered(ctx, None, name)
    }) {
        return v;
    }
    if target.contains('<') && !td.name.contains('<') && td.has_bound_ancestry_metadata() {
        return is_subclass_or_eq_td_walk(ctx, registry, &td.name, target, inst_args);
    }
    isa_td(ctx, registry, td, target, key)
}

/// Match the exact type for unboxing; imported boxes carry arguments on the instance.
pub fn boxed_struct_exact_type(boxed: &crate::object::ObjRef, target: &str) -> bool {
    let args = boxed.type_args();
    if boxed.type_desc().name == target {
        return true;
    }
    if args.is_empty() {
        return false;
    }
    use crate::zpkg::index::type_names::{canonical, constructed};
    constructed(&boxed.type_desc().name, args) == canonical(target)
}

/// The extra matches a type test against a **bound type parameter** gives (`o is T` / `(T)o` in a
/// shared generic body, target substituted from the activation) — values whose runtime form does
/// not carry the type the parameter is bound to, so the ordinary test would answer "no" for a value
/// that *is* a `T`:
/// - a callable, `T` bound to a delegate type ([`callable_isa`]);
/// - an integer, `T` bound to an enum type ([`integer_as_enum_isa`]).
///
/// `false` = no extra match; the ordinary test decides.
pub fn bound_param_extra_isa(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    v: &Value,
    class_name: &str,
) -> bool {
    match v {
        Value::Closure(_) | Value::FuncRef(_) => callable_isa(ctx, registry, class_name),
        Value::I64(_) => integer_as_enum_isa(ctx, registry, class_name),
        Value::BoxedStruct(b) => b.borrow().boxed_prim_i64().is_some() && integer_as_enum_isa(ctx, registry, class_name),
        _ => false,
    }
}

/// A callable (`Closure` / `FuncRef`) against a **type parameter** bound to some type
/// (`(TD)closure` in `WeakRef<TD>`; see [`bound_param_extra_isa`]). A callable carries no delegate type — converting a lambda or
/// method group to `Action<int>` is erased — so which delegate type it is cannot be decided; it is
/// answered like the erased test: a match unless the bound type is a known non-delegate type
/// (a primitive, an array, a registered class / struct / interface that is not a delegate).
fn callable_isa(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    class_name: &str,
) -> bool {
    if class_name == "Std.Object" || class_name == "Object" {
        return true;
    }
    // feat/delegate-base-class: every callable is-a the delegate family base. Must be
    // special-cased before the registry lookup below — `Std.Delegate` is a real registered
    // class whose `is_delegate()` bit is **false** (the bit marks delegate *types* like
    // `Action<T>`, not the base), so the lookup would answer `false`.
    if class_name == "Std.Delegate" || class_name == "Delegate" {
        return true;
    }
    if class_name.ends_with("[]") || crate::zpkg::index::type_names::builtin_fqn(class_name).is_some() {
        return false;
    }
    let erased = class_name.split('<').next().unwrap_or(class_name);
    match registry.get(erased).cloned().or_else(|| ctx.loader().try_lookup_type(erased)) {
        Some(td) => td.is_delegate(),
        None => true,
    }
}

/// An integer (raw `I64` or an integer wrapper box) against a **type parameter** bound to an enum
/// type. z42 backs every enum by an `i64`, and the enum APIs hand values out as plain integers
/// (`Enum.Parse` / `GetValues` return `long`), so generic code that holds an enum value that way
/// (`CliOption<Plat>.Value` over a parsed option) has no other spelling of it: a match, as integer
/// widths already are for a raw integer (`prim_isa`).
fn integer_as_enum_isa(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    class_name: &str,
) -> bool {
    registry.get(class_name).cloned().or_else(|| ctx.loader().try_lookup_type(class_name)).is_some_and(|td| td.is_enum())
}

/// An **unboxed** value struct (`StructRef` — a `T`-typed value in a generic body, a struct that
/// reached an `object` slot unboxed) against a target: its precise type comes from the arena slot,
/// the rest of the answer from that type's descriptor (interfaces, `Std.Object`).
pub fn struct_ref_isa(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<crate::object::TypeDesc>>,
    idx: u32, frame_id: u32, class_name: &str,
) -> bool {
    if class_name == "Std.Object" || class_name == "Object" {
        return true;
    }
    let Ok(name) = ctx.exec().with_struct_slot(idx, frame_id, |slot| slot.type_name.clone()) else { return false };
    &*name == class_name || is_subclass_or_eq_td(ctx, registry, &name, class_name)
}

/// Test a projected struct value using the type of the viewed storage.
pub fn struct_view_isa(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    idx: u32, frame_id: u32, class_name: &str,
) -> bool {
    let Ok(name) = super::structs::struct_view_type_name(ctx, idx, frame_id) else { return false };
    class_name == "Std.Object" || class_name == "Object"
        || &*name == class_name || is_subclass_or_eq_td(ctx, registry, &name, class_name)
}

/// Front cache, then the memo / walk. `td.id` is resolved; `key` is `target`'s key.
#[inline]
fn isa_keyed(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    td: &TypeDesc,
    target: &str,
    key: u32,
) -> bool {
    match ctx.runtime.isa_cache.get(td.id.0, key) {
        Some(v) => v,
        None => isa_slow(ctx, registry, td, target, key),
    }
}

#[inline(never)]
fn isa_slow(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    td: &TypeDesc,
    target: &str,
    key: u32,
) -> bool {
    let recv = td.id.0;
    let pair = crate::metadata::dispatch::isa_cache::pair_key(recv, key);
    // optimize-subclass-check: the (type, target) verdict is a global, monotonic fact — a
    // loaded type's base/interface chain never changes and lazy loading only ADDs types — so it
    // is memoised. Cleared on explicit module (re)load (REPL) — see `load_module_*`.
    let memo = ctx.runtime.subclass_memo.lock().get(&pair).copied();
    let v = match memo {
        Some(v) => v,
        None => {
            // `recv == key`: the key is the target's own TypeId and `td` is (a version of) it.
            let v = recv == key || td.name == target
                || is_subclass_or_eq_td_walk(ctx, registry, &td.name, target, &[]);
            ctx.runtime.subclass_memo.lock().insert(pair, v);
            v
        }
    };
    ctx.runtime.isa_cache.put(recv, key, v);
    v
}

/// The type-test key for target name `target` (cold: once per site, see `TypeKeyCell`): the
/// `TypeId` of the type it names if one is registered (main module first, then the lazy
/// loader — without loading anything), else the id the VM's `TypeTable` reserves for the name.
pub(crate) fn target_key(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    target: &str,
) -> u32 {
    if let Some(td) = registry.get(target).filter(|td| td.id.is_resolved()) {
        return td.id.0;
    }
    if let Some(id) = ctx.loader().loaded_type_id(target) {
        return id.0;
    }
    ctx.types().name_key(target)
}

/// Base and interface chain walk backing [`isa_td`] / [`is_subclass_or_eq_td`]: the walk
/// itself is `metadata::types::chain_reaches`; this supplies this VM's type registries
/// as its resolver (the entry module's, then the lazy loader's). The caller has already
/// handled `derived == target` and the caches.
fn is_subclass_or_eq_td_walk(
    ctx: &VmContext,
    registry: &rustc_hash::FxHashMap<String, std::sync::Arc<TypeDesc>>,
    derived: &str,
    target: &str,
    instance_args: &[String],
) -> bool {
    let resolve = |name: &str| registry.get(name).cloned()
        .or_else(|| ctx.loader().try_lookup_type(name));
    crate::metadata::types::chain_reaches(derived, target, instance_args, &resolve)
}


#[cfg(all(test, z42_test_facade))]
#[path = "cast_tests.rs"]
mod cast_tests;
