//! Generic native module dispatch. Provider implementation and state stay in its crate.
use crate::exec::outcome::ExecOutcome;
use crate::threads::safepoint::NativeParkGuard;
use crate::threads::safepoint::NativeUnparkGuard;
use super::{
    module::{self, ModuleInstance, NativeModule},
    native_value::{self, NativeValueArena, Owned},
};
use crate::exec::builtin_abi::{BuiltinError, CallResult};
use crate::{vm::VmContext, object::Value};
use std::{ffi::c_void, sync::Arc};
use z42_abi::module as abi;

struct Frame<'a> {
    // Each nested invocation has its own exception pin. Store before re-parking.
    exception: crate::gc::PersistentRoot<'a>,
    ctx: &'a VmContext,
    arguments: Vec<Owned>,
    arena: NativeValueArena,
    result: Option<Owned>,
    error: Option<BuiltinError>,
    blocking: bool,
    reenters: bool,
}

fn instance(ctx: &VmContext, module: Arc<NativeModule>) -> anyhow::Result<Arc<ModuleInstance>> {
    let state = super::native_resources::state(ctx)?;
    if let Some(instance) = state.instances.read().get(module.name).cloned() {
        return Ok(instance);
    }
    let name = module.name;
    // Provider constructors run outside registry locks. A race loser drops its own state.
    let created = Arc::new(ModuleInstance::create(module)?);
    let instance = {
        let mut instances = state.instances.write();
        instances
            .entry(name)
            .or_insert_with(|| created.clone())
            .clone()
    };
    // A race loser's native destructor runs only after releasing the registry lock.
    Ok(instance)
}

pub(crate) fn invoke_export(
    ctx: &VmContext,
    provider: Option<&str>,
    name: &str,
    arguments: &[Value],
) -> Option<CallResult> {
    let state = match super::native_resources::state(ctx) {
        Ok(state) => state,
        Err(error) => return Some(Err(Box::new(BuiltinError::Internal(error.to_string())))),
    };
    let registry = state.providers;
    if let Some(provider) = provider {
        if let Some(id) = registry.resolve(provider, name) {
            return Some((registry.functions()[id.0 as usize].call_slice)(ctx, arguments));
        }
    }
    let module = match provider {
        Some(provider) => {
            let known = state.external_modules.read().get(provider).cloned()
                .or_else(|| registry.module(provider));
            match known {
                Some(module) => Some(module),
                None if registry.provider_functions(provider).is_some() => return None,
                None => match module::load_named(ctx, provider) {
                    Ok(module) => Some(module),
                    Err(error) => {
                        let message = format!("native module `{provider}` export `{name}` unavailable: {error:#}");
                        let failure = if error.is::<module::ModuleLookupFailure>() {
                            BuiltinError::Exception { class: "Std.MissingSymbolException", message }
                        } else {
                            BuiltinError::NotSupported(message)
                        };
                        return Some(Err(Box::new(failure)));
                    },
                },
            }
        },
        None => {
            if registry
                .functions()
                .iter()
                .any(|function| function.name == name)
            {
                return None;
            }
            let external = state.external_modules.read();
            let mut modules: Vec<_> = external
                .values()
                .filter(|module| module.function(name).is_some())
                .cloned()
                .collect();
            modules.extend(
                registry
                    .modules()
                    .filter(|module| {
                        !external.contains_key(module.name) && module.function(name).is_some()
                    })
                    .cloned(),
            );
            if modules.len() != 1 {
                return None;
            }
            modules.pop()
        }
    }?;
    let function = module.function(name)?;
    let name = match unsafe { module::text(function.name) } {
        Ok(name) => name,
        Err(error) => return Some(Err(Box::new(BuiltinError::Internal(error.to_string())))),
    };
    Some((|| -> CallResult {
        crate::exec::stack_guard::ensure_running(ctx)
            .map_err(|message| Box::new(BuiltinError::Internal(message)))?;
        if arguments.len() != function.parameters.len {
            return Err(Box::new(BuiltinError::arity(
                name,
                function.parameters.len,
                arguments.len(),
            )));
        }
        let parameters = unsafe { module::span(function.parameters.data, function.parameters.len) }
            .map_err(|error| Box::new(BuiltinError::Internal(error.to_string())))?;
        let arguments: Result<Vec<_>, _> = arguments
            .iter()
            .zip(parameters)
            .enumerate()
            .map(|(index, (value, &kind))| native_value::from_vm(value, kind, name, index))
            .collect();
        let arguments = arguments.map_err(Box::new)?;
        let module = module::materialize(ctx, module).map_err(|error| {
            Box::new(BuiltinError::NotSupported(format!(
                "native module `{name}` unavailable: {error:#}"
            )))
        })?;
        let function = module.function(name).ok_or_else(|| {
            Box::new(BuiltinError::Internal(
                "native implementation lost a validated export".into(),
            ))
        })?;
        let instance = if module.has_state() {
            Some(
                instance(ctx, module)
                    .map_err(|error| Box::new(BuiltinError::Internal(error.to_string())))?,
            )
        } else {
            None
        };
        let mut frame = Frame {
            exception: crate::gc::PersistentRoot::empty(ctx.heap()),
            ctx,
            arguments,
            arena: NativeValueArena::default(),
            result: None,
            error: None,
            blocking: function.flags & abi::Z42_NATIVE_FLAG_BLOCKING != 0,
            reenters: function.flags & abi::Z42_NATIVE_FLAG_REENTERS != 0,
        };
        let console = crate::pal::console::capabilities();
        let host = abi::Z42NativeHostApi {
            capabilities: HOST.capabilities
                | if console.input {
                    abi::Z42_NATIVE_CAP_CONSOLE_INPUT
                } else {
                    0
                }
                | if console.terminal {
                    abi::Z42_NATIVE_CAP_TERMINAL
                } else {
                    0
                },
            ..HOST
        };
        let mut call = abi::Z42NativeCall {
            host: &host,
            context: (&mut frame as *mut Frame<'_>).cast(),
            state: instance
                .as_ref()
                .map_or(std::ptr::null_mut(), |instance| instance.state),
        };
        let park = frame
            .blocking
            .then(|| NativeParkGuard::enter(ctx));
        let status = match function.invoke {
            Some(invoke) => unsafe { invoke(&mut call) },
            None => abi::Z42_NATIVE_STATUS_ERROR,
        };
        drop(park);
        // Native code can return OK even after a callback terminated the VM.
        crate::exec::stack_guard::ensure_running(ctx)
            .map_err(|message| Box::new(BuiltinError::Internal(message)))?;
        if status == abi::Z42_NATIVE_STATUS_THROWN {
            return Err(Box::new(match frame.exception.read() {
                Some(value) => BuiltinError::Thrown(value),
                None => BuiltinError::Internal(
                    "native module returned THROWN without a script exception".into(),
                ),
            }));
        }
        if status != abi::Z42_NATIVE_STATUS_OK {
            return Err(Box::new(frame.error.unwrap_or_else(|| {
                BuiltinError::Internal("native module failed without an error".into())
            })));
        }
        // Editing callbacks may deliberately swallow a script exception.
        let result = frame.result.ok_or_else(|| {
            Box::new(BuiltinError::Internal(
                "native module did not return a value or void".into(),
            ))
        })?;
        let kind = match &result {
            Owned::Void => abi::Z42_NATIVE_VALUE_VOID,
            Owned::Null => abi::Z42_NATIVE_VALUE_NULL,
            Owned::I64(_) => abi::Z42_NATIVE_VALUE_I64,
            Owned::F64(_) => abi::Z42_NATIVE_VALUE_F64,
            Owned::Bool(_) => abi::Z42_NATIVE_VALUE_BOOL,
            Owned::Str(_) => abi::Z42_NATIVE_VALUE_STR,
            Owned::Bytes(_) => abi::Z42_NATIVE_VALUE_BYTES,
            Owned::Strings(_) => abi::Z42_NATIVE_VALUE_STR_ARRAY,
        };
        let compatible = kind == function.result
            || function.result == abi::Z42_NATIVE_VALUE_OPT_STR && matches!(kind, abi::Z42_NATIVE_VALUE_NULL | abi::Z42_NATIVE_VALUE_STR)
            || kind == abi::Z42_NATIVE_VALUE_NULL && function.result == abi::Z42_NATIVE_VALUE_STR_ARRAY;
        if !compatible {
            return Err(Box::new(BuiltinError::Internal(format!(
                "native result kind {kind} does not match declared kind {}",
                function.result
            ))));
        }
        native_value::to_vm(ctx, result)
    })())
}

unsafe fn frame<'a>(call: *mut abi::Z42NativeCall) -> Option<&'a mut Frame<'a>> {
    let call = unsafe { call.as_ref()? };
    unsafe { call.context.cast::<Frame<'a>>().as_mut() }
}

unsafe extern "C" fn argument(call: *mut abi::Z42NativeCall, index: usize, output: *mut abi::Z42NativeValue) -> u32 {
    let (Some(frame), Some(output)) = (unsafe { frame(call) }, unsafe { output.as_mut() }) else {
        return abi::Z42_NATIVE_STATUS_ERROR;
    };
    match frame.arguments.get(index) {
        Some(value) => {
            *output = frame.arena.view(value);
            abi::Z42_NATIVE_STATUS_OK
        }
        None => {
            frame.error = Some(BuiltinError::ArgumentOutOfRange(
                "native argument index is out of range".into(),
            ));
            abi::Z42_NATIVE_STATUS_ERROR
        }
    }
}
unsafe extern "C" fn return_value(call: *mut abi::Z42NativeCall, value: *const abi::Z42NativeValue) -> u32 {
    let (Some(frame), Some(value)) = (unsafe { frame(call) }, unsafe { value.as_ref() }) else {
        return abi::Z42_NATIVE_STATUS_ERROR;
    };
    match unsafe { z42_rs::module::decode(value) } {
        Ok(value) => {
            frame.result = Some(value);
            frame.error = None;
            abi::Z42_NATIVE_STATUS_OK
        }
        Err(error) => {
            frame.error = Some(native_value::error(error));
            abi::Z42_NATIVE_STATUS_ERROR
        }
    }
}
unsafe extern "C" fn raise(call: *mut abi::Z42NativeCall, class: abi::Z42NativeText, message: abi::Z42NativeText) -> u32 {
    let Some(frame) = (unsafe { frame(call) }) else {
        return abi::Z42_NATIVE_STATUS_ERROR;
    };
    let error = match (unsafe { module::text(class) }, unsafe {
        module::text(message)
    }) {
        (Ok(class), Ok(message)) => BuiltinError::ExceptionOwned {
            class: class.to_owned(),
            message: message.to_owned(),
        },
        _ => BuiltinError::Internal("invalid native error text".into()),
    };
    if frame.error.is_none() {
        frame.error = Some(error);
    }
    abi::Z42_NATIVE_STATUS_ERROR
}

unsafe extern "C" fn invoke_script(
    call: *mut abi::Z42NativeCall,
    name: abi::Z42NativeText,
    arguments: *const abi::Z42NativeValue,
    count: usize,
    output: *mut abi::Z42NativeValue,
) -> u32 {
    let (Some(frame), Some(output)) = (unsafe { frame(call) }, unsafe { output.as_mut() }) else {
        return abi::Z42_NATIVE_STATUS_ERROR;
    };
    if !frame.reenters {
        frame.error = Some(BuiltinError::Internal(
            "native callback requires the reenters flag".into(),
        ));
        return abi::Z42_NATIVE_STATUS_ERROR;
    }
    let resume = frame
        .blocking
        .then(|| NativeUnparkGuard::exit(frame.ctx));
    let result =
        (|| -> Result<abi::Z42NativeValue, BuiltinError> {
            crate::exec::stack_guard::ensure_running(frame.ctx).map_err(BuiltinError::Internal)?;
            let name = unsafe { module::text(name) }
                .map_err(|error| BuiltinError::Argument(error.to_string()))?;
            let raw = unsafe { module::span(arguments, count) }
                .map_err(|error| BuiltinError::Argument(error.to_string()))?;
            let mut roots = frame.ctx.heap().pinned_roots();
            let mut values = Vec::new();
            for raw in raw {
                let owned = unsafe { z42_rs::module::decode(raw) }.map_err(native_value::error)?;
                let value = native_value::to_vm(frame.ctx, owned)
                    .map_err(|error| *error)?
                    .ok_or_else(|| BuiltinError::Argument("void callback argument".into()))?;
                roots.pin(value);
                values.push(value);
            }
            let module = frame.ctx.core().runtime().module.as_ref().ok_or_else(|| {
                BuiltinError::InvalidOperation("callback VM has no module".into())
            })?;
            let function = frame.ctx.loader().resolve_function(name).ok_or_else(|| {
                BuiltinError::Exception {
                    class: "Std.MissingSymbolException",
                    message: format!("native callback `{name}` not found"),
                }
            })?;
            let function = function.as_ref();
            if function.param_count != values.len() {
                return Err(BuiltinError::arity(
                    "native callback",
                    function.param_count,
                    values.len(),
                ));
            }
            let outcome = {
                let _no_suspend = frame.ctx.exec().enter_no_suspend();
                crate::exec::invoke(frame.ctx, module, function, &values)
                    .map_err(BuiltinError::from_exception)?
            };
            match outcome {
                ExecOutcome::Returned(value) => {
                    let owned = match value {
                        Some(value) => native_value::from_callback(&value)?,
                        None => Owned::Void,
                    };
                    Ok(frame.arena.insert(owned))
                }
                ExecOutcome::Thrown(value) => Err(BuiltinError::Thrown(value)),
                ExecOutcome::Suspended => {
                    crate::exec::outcome::discard_suspension(frame.ctx);
                    Err(BuiltinError::InvalidOperation(
                        "native callback cannot suspend".into(),
                    ))
                }
            }
        })();
    if let Err(BuiltinError::Thrown(value)) = &result {
        frame.exception.store(*value);
    }
    drop(resume);
    match result {
        Ok(value) => {
            *output = value;
            abi::Z42_NATIVE_STATUS_OK
        }
        Err(BuiltinError::Thrown(_)) => abi::Z42_NATIVE_STATUS_THROWN,
        Err(error) => {
            frame.error = Some(error);
            abi::Z42_NATIVE_STATUS_ERROR
        }
    }
}

unsafe extern "C" fn resolve_symbol(
    call: *mut abi::Z42NativeCall,
    library: abi::Z42NativeText,
    symbol: abi::Z42NativeText,
    output: *mut *mut c_void,
) -> u32 {
    let (Some(frame), Some(output)) = (unsafe { frame(call) }, unsafe { output.as_mut() }) else {
        return abi::Z42_NATIVE_STATUS_ERROR;
    };
    let result = (|| -> anyhow::Result<*mut c_void> {
        let library = unsafe { module::text(library)? };
        let symbol = unsafe { module::text(symbol)? };
        super::resolve_native_symbol(frame.ctx, library, symbol)
    })();
    match result {
        Ok(symbol) => {
            *output = symbol;
            abi::Z42_NATIVE_STATUS_OK
        }
        Err(error) => {
            frame.error = Some(BuiltinError::NotSupported(format!("{error:#}")));
            abi::Z42_NATIVE_STATUS_ERROR
        }
    }
}

static HOST: abi::Z42NativeHostApi = abi::Z42NativeHostApi {
    abi_version: abi::Z42_NATIVE_MODULE_ABI_VERSION,
    struct_size: std::mem::size_of::<abi::Z42NativeHostApi>() as u32,
    capabilities: (if crate::pal::dynlib::is_supported() {
        abi::Z42_NATIVE_CAP_LOADING
    } else {
        0
    }) | (if crate::pal::fs::HAS_FS {
        abi::Z42_NATIVE_CAP_FILESYSTEM
    } else {
        0
    }),
    argument,
    return_value,
    raise,
    invoke_script,
    resolve_symbol,
};

#[cfg(test)]
#[path = "module_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "native_call_tests.rs"]
mod native_call_tests;
