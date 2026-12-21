//! Host calls through an interface referenced, but not defined, by a private module.
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Module, private_dispatch};
use crate::object::{ObjRef, ReflectedTypeKey, TypeDesc, Value};
use crate::vm::VmContext;
use crate::zpkg::{ir::CLASS_FLAG_INTERFACE, index::type_names::builtin_keyword};

#[inline]
pub(crate) fn is_plugin(ctx: &VmContext, obj: &ObjRef) -> bool {
    ctx.heap().has_private_instances()
        && matches!(obj.borrow().instance_identity(), Some(ReflectedTypeKey::Definition(_)))
}

fn same_type(expected: &str, actual: &str) -> bool {
    (expected == "void" && actual == "void")
        || builtin_keyword(expected).is_some_and(|kw| builtin_keyword(actual) == Some(kw))
}

fn contract(
    ctx: &VmContext, host: &Module, private: &Module, td: &TypeDesc, name: &str,
) -> Option<std::sync::Arc<TypeDesc>> {
    if private.type_registry.contains_key(name) || !td.interfaces().iter().any(|i| &**i == name) {
        return None;
    }
    let contract = ctx.loader().resolve_module_type(host, name)?;
    if contract.class_flags & CLASS_FLAG_INTERFACE == 0 || contract.visibility != 0
        || !contract.type_params().is_empty() || !contract.interfaces().is_empty()
        || contract.iface_methods().is_empty() || !td.type_params().is_empty()
    {
        return None;
    }
    Some(contract)
}

fn matches_signature(sig: &crate::zpkg::ir::IfaceMethodSig, func: &crate::metadata::Function) -> bool {
    !sig.is_static && !func.is_static && func.visibility == 0 && func.type_params().is_empty()
        && func.param_count == sig.param_types.len() + 1 && func.param_types().len() == func.param_count
        && same_type(&sig.ret_type, &func.ret_type)
        && sig.param_types.iter().zip(&func.param_types()[1..]).all(|(a, b)| same_type(a, b))
}

pub(crate) fn implements(ctx: &VmContext, host: &Module, td: &TypeDesc, name: &str) -> bool {
    let Some((_, private)) = ctx.loader().private_interface_owner(td) else { return false };
    let Some(interface) = contract(ctx, host, &private, td, name) else { return false };
    interface.iface_methods().iter().all(|sig| {
        let key = format!("{name}#{}", sig.name);
        let Some((_, target)) = td.vtable_index.get(&key).and_then(|&i| td.vtable.get(i)) else { return false };
        private.function_row(target).is_some_and(|(_, func)| matches_signature(sig, func))
    })
}

pub(crate) fn invoke(
    ctx: &VmContext, host: &Module, key: &str, args: &[Value],
) -> anyhow::Result<ExecOutcome> {
    let Some((Value::Object(receiver), params)) = args.split_first() else {
        anyhow::bail!("Missing interface receiver for {key}");
    };
    let td = receiver.type_desc();
    let _pins = ctx.heap().pin_all(args.iter().copied());
    let (assembly, private) = ctx.loader().private_interface_owner(td)
        .ok_or_else(|| anyhow::anyhow!("Missing interface owner for {key}"))?;
    let (name, member) = key.rsplit_once('#').ok_or_else(|| anyhow::anyhow!("Invalid interface slot"))?;
    let interface = contract(ctx, host, &private, td, name)
        .ok_or_else(|| anyhow::anyhow!("Unshared interface {name}"))?;
    let (row, func) = private_dispatch::instance_target(&private, td, key, params.len())
        .map_err(anyhow::Error::msg)?;
    anyhow::ensure!(interface.iface_methods().iter().any(|sig| {
        sig.name == member && matches_signature(sig, func)
    }), "Incompatible interface slot {key}");
    let _sync = ctx.exec().enter_no_suspend();
    ctx.core().exec().engines.invoke_private(ctx, assembly, &private, row, args)
}
