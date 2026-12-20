//! Isolated plugin execution. The worker owns every managed value, including
//! the pinned receiver. Its mailbox is owned by the host's collectible context.
use super::{invoke, make_type_object};
use crate::corelib::application;
use crate::exec::builtin_abi::{Blocking, BuiltinError, Then};
use crate::loader::contexts::{ContextId, PluginRequest};
use crate::object::Value;
use crate::vm::VmContext;
use std::sync::{Arc, mpsc};

pub(crate) fn start(
    ctx: &VmContext, id: ContextId, path: String, class: String,
) -> Result<Then<()>, BuiltinError> {
    let load = application::state(ctx)?.with_plugin;
    let vfs = Arc::clone(ctx.vfs());
    let libs = ctx.loader().plugin_libraries();
    let stack = ctx.core().vm_thread_stack_size;
    Ok(Blocking::new(move || {
        let (endpoint, input) = mpsc::channel();
        let (ready, result) = mpsc::channel();
        std::thread::Builder::new().name("z42-plugin".into()).stack_size(stack).spawn(move || {
            let outcome = load(&path, libs, &vfs, &mut |child| serve(child, &class, &ready, &input));
            if let Err(error) = outcome {
                let _ = ready.send(Err(error.to_string()));
            }
        })?;
        result.recv().map_err(|_| stopped())?.map_err(BuiltinError::InvalidOperation)?;
        Ok(endpoint)
    }).then(move |ctx, endpoint| {
        if !ctx.loader().attach_plugin(id, endpoint) {
            return Err(BuiltinError::InvalidOperation("Plugin context is inactive or occupied".into()));
        }
        Ok(())
    }))
}

fn stopped() -> BuiltinError {
    BuiltinError::InvalidOperation("Plugin worker stopped".into())
}

pub(crate) fn call(
    ctx: &VmContext, id: ContextId, input: String,
) -> Result<Blocking<String>, BuiltinError> {
    let endpoint = ctx.loader().plugin(id).ok_or_else(|| {
        BuiltinError::InvalidOperation("Plugin context is not active".into())
    })?;
    Ok(Blocking::new(move || {
        let (reply, result) = mpsc::channel();
        endpoint.send(PluginRequest { input, reply }).map_err(|_| stopped())?;
        result.recv().map_err(|_| stopped())?.map_err(BuiltinError::InvalidOperation)
    }))
}

fn serve(
    ctx: &VmContext, class: &str, ready: &mpsc::Sender<Result<(), String>>,
    input: &mpsc::Receiver<PluginRequest>,
) -> anyhow::Result<()> {
    let module = ctx.module().ok_or_else(|| anyhow::anyhow!("Missing plugin module"))?;
    let td = module.type_registry.get(class)
        .ok_or_else(|| anyhow::anyhow!("Unknown plugin class {class}"))?;
    let constructors = td.own_constructors();
    anyhow::ensure!(
        constructors.is_empty() || constructors.iter().any(|key| {
            module.function_row(key).is_some_and(|(_, ctor)| ctor.visibility == 0 && ctor.param_count == 1)
        }),
        "{class} needs a public parameterless constructor"
    );
    let method = format!("{class}.Invoke");
    let (_, function) = module.function_row(&method)
        .ok_or_else(|| anyhow::anyhow!("Missing plugin entry {method}"))?;
    let string = |tag: &str| matches!(tag, "string" | "Std.String");
    anyhow::ensure!(
        td.visibility == 0 && !function.is_static && function.visibility == 0
            && function.param_count == 2 && function.type_params().is_empty()
            && function.param_types().get(1).is_some_and(|tag| string(tag))
            && string(&function.ret_type),
        "Expected a public plugin class with public string Invoke(string)"
    );
    anyhow::ensure!(ctx.loader().try_lookup_type("Std.Type").is_some(), "Plugin requires z42.core");
    let mut roots = ctx.heap().pinned_roots();
    let ty = make_type_object(ctx, td.clone());
    roots.pin(ty);
    let instance = invoke::activator_create(ctx, &ty).map_err(|e| anyhow::anyhow!("{class}: {e}"))?;
    roots.pin(instance);
    if ready.send(Ok(())).is_err() { return Ok(()); }
    loop {
        let request = {
            let _park = crate::threads::safepoint::NativeParkGuard::enter(ctx);
            input.recv()
        };
        let Ok(request) = request else { break };
        let args = [instance, Value::Str(request.input.into())];
        let output = match invoke::invoke_function(ctx, function, &args, &[]) {
            Ok(Value::Str(text)) => Ok(text.to_string()),
            Ok(_) => Err(format!("{method} did not return a string")),
            Err(BuiltinError::Thrown(value)) => Err(crate::exec::exception::format_uncaught(&value, ctx, module)),
            Err(error) => Err(error.to_string()),
        };
        let _ = request.reply.send(output);
    }
    Ok(())
}
