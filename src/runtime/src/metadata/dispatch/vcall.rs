//! PIC probes, interface-slot keys and module-local virtual target lookup.
use anyhow::{bail, Result};
use crate::object::Value;
use crate::metadata::{Function, Module};
use crate::metadata::dispatch::ic::{vcall_ic_lookup, VCallIc};
use crate::object::tokens::{IMPORT_BASE, PRIM_TYPE_BASE, UNRESOLVED};
use crate::metadata::dispatch::receiver::value_synthetic_type_id;

/// PIC receiver key. Boxes and ordinary objects use distinct ranges because their
/// dispatch ladders differ, even when they carry the same type descriptor.
#[inline]
pub(crate) fn receiver_type_id(obj_val: &Value) -> Option<u32> {
    match obj_val {
        Value::Object(rc) => Some(rc.type_desc().id.0),
        Value::BoxedStruct(rc) => {
            let id = rc.type_desc().id.0;
            (id < PRIM_TYPE_BASE - IMPORT_BASE).then_some(id | IMPORT_BASE)
        }
        other => value_synthetic_type_id(other),
    }
}

/// PIC fast path shared by both engines: hit → the callee's `FnId` under the site's module
/// (resolve it with `functions::fn_by_id` / the backend slot table, both lock-free). `None` on
/// miss, on a non-cacheable receiver, or when the cached target is `UNRESOLVED`.
///
/// Publication: the PIC entry is read `Relaxed`. A lazily loaded `FnId` is only usable through
/// `FuncTable::get`, whose Acquire loads (published length, then the slot's function pointer)
/// pair with the registration's Release stores — that, not the IC, orders the slot contents.
/// A reader that sees the id before the registration is visible gets `None` from the table and
/// takes the slow path; it can never read a half-built slot.
#[inline]
pub fn vcall_ic_hit(ic: Option<&VCallIc>, obj_val: &Value) -> Option<usize> {
    let ic = ic?;
    let recv_type = receiver_type_id(obj_val)?;
    let fn_id = vcall_ic_lookup(ic, recv_type)?;
    if fn_id == UNRESOLVED { return None; }
    Some(fn_id as usize)
}

/// The interface method name of an interface-slot key (`Demo.IFoo<int>#Get` → `Get`);
/// `None` for an ordinary method key. `#` never occurs in a type name or a method key
/// (overload mangling uses `$`, specializations `:`, nested types `+`), so its presence is
/// the whole test.
#[inline]
pub(crate) fn iface_slot_method(method: &str) -> Option<&str> {
    method.rfind('#').map(|i| &method[i + 1..])
}

/// Split a qualified interface slot whose argument list depends on the caller's frame.
pub(crate) fn iface_slot_method_template(key: &str) -> Option<(&str, &str, &str)> {
    use crate::zpkg::index::type_param_markers::has_markers;

    let (owner, method) = key.rsplit_once('#')?;
    let (interface, arguments) = owner.strip_suffix('>')?.split_once("<@")?;
    has_markers(arguments).then_some((interface, arguments, method))
}

/// The erased form of an interface-slot key: type arguments dropped from the interface part
/// (`Demo.IFoo<int>#Get` → `Demo.IFoo#Get`). `None` when the key carries none. A class that
/// implements a generic interface whose arguments mention its own type parameters only
/// registers the erased key.
pub(crate) fn erased_iface_slot_key(key: &str) -> Option<String> {
    let hash = key.rfind('#')?;
    let lt = key[..hash].find('<')?;
    let mut erased = String::with_capacity(lt + (key.len() - hash));
    erased.push_str(&key[..lt]);
    erased.push_str(&key[hash..]);
    Some(erased)
}

/// Fallback linear walk used when TypeDesc is missing (e.g. stdlib stubs).
pub(crate) fn resolve_virtual<'m>(module: &'m Module, class_name: &str, method: &str) -> Result<&'m Function> {
    let mut cur = class_name;
    // At most one edge per local declaration, then one final probe for a
    // function whose owner is external and has no local class descriptor.
    for _ in 0..=module.classes.len() {
        let qualified = format!("{}.{}", cur, method);
        if let Some((_, f)) = module.function_row(qualified.as_str()) {
            return Ok(f);
        }
        match module.classes.iter().find(|c| c.name == cur).and_then(|c| c.base_class.as_deref()) {
            Some(base) => cur = base,
            None => break,
        }
    }
    bail!("VCall: no implementation of `{}` in hierarchy of `{}`", method, class_name)
}

/// The method key installed for one spelling of an interface slot.
#[inline]
pub(crate) fn iface_slot_implementation<'a>(
    td: &'a crate::object::TypeDesc, key: &str,
) -> Option<&'a str> {
    let slot = *td.vtable_index.get(key)?;
    td.vtable.get(slot).map(|(simple, _)| simple.as_str())
}
