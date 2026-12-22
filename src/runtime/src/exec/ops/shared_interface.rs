//! Host calls through an interface referenced, but not defined, by a private module.
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Module, private_binding::{instance_method, matches_signature, slot}, private_dispatch};
use crate::object::{ObjRef, ReflectedTypeKey, TypeDesc, Value};
use crate::vm::VmContext;
use crate::zpkg::ir::CLASS_FLAG_INTERFACE;

#[inline]
pub(crate) fn is_plugin(ctx: &VmContext, obj: &ObjRef) -> bool {
    ctx.heap().has_private_instances()
        && matches!(obj.borrow().instance_identity(), Some(ReflectedTypeKey::Definition(_)))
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

pub(crate) fn implements(ctx: &VmContext, host: &Module, td: &TypeDesc, name: &str) -> bool {
    let Some((_, private)) = ctx.loader().private_type_owner(td) else { return false };
    let Some(interface) = contract(ctx, host, &private, td, name) else { return false };
    interface.iface_methods().iter().all(|sig| {
        let key = format!("{name}#{}", sig.name);
        let Some(target) = slot(td, &key) else { return false };
        instance_method(&private, td, target).is_ok_and(|(_, _, func)| matches_signature(sig, func))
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
    let (assembly, private) = ctx.loader().private_type_owner(td)
        .ok_or_else(|| anyhow::anyhow!("Missing interface owner for {key}"))?;
    let (name, member) = key.rsplit_once('#').ok_or_else(|| anyhow::anyhow!("Invalid interface slot"))?;
    let interface = contract(ctx, host, &private, td, name)
        .ok_or_else(|| anyhow::anyhow!("Unshared interface {name}"))?;
    let name = slot(td, key).ok_or_else(|| anyhow::anyhow!("Missing interface slot {key}"))?;
    let (decl, row, func) = instance_method(&private, td, name).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(func.param_count == params.len() + 1, "Invalid interface arity {key}");
    let (assembly, module) = decl.import.map_or((assembly, &private), |t| (t.assembly, &t.module));
    anyhow::ensure!(interface.iface_methods().iter().any(|sig| {
        sig.name == member && matches_signature(sig, func)
    }), "Incompatible interface slot {key}");
    private_dispatch::check_body(module, row).map_err(anyhow::Error::msg)?;
    let _sync = ctx.exec().enter_no_suspend();
    ctx.core().exec().engines.invoke_private(ctx, assembly, module, row, args)
}
