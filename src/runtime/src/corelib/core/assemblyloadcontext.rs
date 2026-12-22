//! Load-context builtins — backing `Std.Runtime.AssemblyLoadContext`,
//! `Std.Reflection.Assembly`, and the `Std.Type` collectibility surface
//! (add-load-context-model).
//!
//! Mechanism:
//!   - `AssemblyLoadContext` / `Assembly` z42 objects carry a `ContextId` / `AssemblyId`
//!     in `NativeData` (like `Std.Type`'s `TypeHandle`). The builtins here read
//!     that handle and use `RuntimeLoader` to access reflection metadata.
//!   - `Std.Type.IsCollectible` / `.Assembly` resolve via the Type object's
//!     `__asmId` slot (Null / 0 ⇒ root ⇒ not collectible). `Assembly.GetTypes`
//!     stamps `__asmId` on each Type object it builds; `typeof(T)` leaves it
//!     Null (root). This keeps `TypeDesc` unmutated (design D5).
//!
//! Collectible contexts expose reflection identity and support GC-driven unloading.

use anyhow::{bail, Result};

use crate::exec::builtin_abi::BuiltinError;

use super::reflection::make_type_object;
use crate::loader::contexts::{AssemblyId, ContextId, ContextLoadError, UnloadOutcome};
use crate::object::{NativeData, Str, Value};
use crate::vm::VmContext;

const STD_LOADCONTEXT: &str = "Std.Runtime.AssemblyLoadContext";
const STD_ASSEMBLY: &str = "Std.Reflection.Assembly";
const ASM_ID_SLOT: &str = "__asmId";

// ── object builders ─────────────────────────────────────────────────────────

/// Allocate a native-handle-backed z42 object (no data slots written; the class
/// exposes everything via `[Native]` methods).
fn alloc_native(ctx: &VmContext, type_name: &str, native: NativeData) -> Result<Value> {
    let td = ctx.loader().try_lookup_type(type_name).ok_or_else(|| {
        anyhow::anyhow!("load-context: {type_name} not loaded (z42.core missing?)")
    })?;
    let slots = vec![Value::Null; td.fields.len()];
    Ok(ctx.heap().alloc_object(td, slots, native))
}

fn build_loadcontext(ctx: &VmContext, cid: ContextId) -> Result<Value> {
    alloc_native(ctx, STD_LOADCONTEXT, NativeData::LoadContextHandle(cid))
}

fn build_assembly(ctx: &VmContext, aid: AssemblyId) -> Result<Value> {
    alloc_native(ctx, STD_ASSEMBLY, NativeData::AssemblyHandle(aid))
}

// ── handle / arg readers ────────────────────────────────────────────────────

fn ctx_handle(args: &[Value]) -> Result<ContextId> {
    match args.first() {
        Some(Value::Object(rc)) => match &rc.borrow().native() {
            NativeData::LoadContextHandle(cid) => Ok(*cid),
            _ => bail!("expected a Std.Runtime.AssemblyLoadContext receiver"),
        },
        _ => bail!("expected a Std.Runtime.AssemblyLoadContext receiver"),
    }
}

fn asm_handle(args: &[Value]) -> Result<AssemblyId> {
    match args.first() {
        Some(Value::Object(rc)) => match &rc.borrow().native() {
            NativeData::AssemblyHandle(aid) => Ok(*aid),
            _ => bail!("expected a Std.Reflection.Assembly receiver"),
        },
        _ => bail!("expected a Std.Reflection.Assembly receiver"),
    }
}

/// Read the `__asmId` slot off a `Std.Type` object. Null / absent ⇒ root
/// (`typeof(T)` for a root type never stamps it).
pub(super) fn type_asm_id(args: &[Value]) -> AssemblyId {
    if let Some(Value::Object(rc)) = args.first() {
        let o = rc.borrow();
        if let Some(&i) = o.type_desc.field_index.get(ASM_ID_SLOT) {
            if let Value::I64(v) = o.field_value(i) {
                return AssemblyId(v as u32);
            }
        }
    }
    AssemblyId::ROOT
}

/// Stamp the `__asmId` slot on a freshly-built `Std.Type` object so its
/// `IsCollectible` / `Assembly` resolve to this assembly.
pub(super) fn set_type_asm_id(tv: &Value, aid: AssemblyId) {
    if let Value::Object(rc) = tv {
        let o = rc.borrow();
        let idx = o.type_desc.field_index.get(ASM_ID_SLOT).copied();
        if let Some(i) = idx {
            o.set_field_value(i, &Value::I64(aid.0 as i64));
        }
    }
}

pub(super) fn copy_type_asm_id(source: &Value, target: &Value) {
    let aid = type_asm_id(std::slice::from_ref(source));
    if aid != AssemblyId::ROOT {
        set_type_asm_id(target, aid);
    }
}

fn ctx_handle_of(this: &Value) -> Result<ContextId, BuiltinError> {
    ctx_handle(std::slice::from_ref(this)).map_err(BuiltinError::from_exception)
}

fn asm_handle_of(this: &Value) -> Result<AssemblyId, BuiltinError> {
    asm_handle(std::slice::from_ref(this)).map_err(BuiltinError::from_exception)
}

// ── AssemblyLoadContext builtins ─────────────────────────────────────────────

/// `AssemblyLoadContext.Default` (static) → the永驻 root context.
pub(crate) fn lctx_default(ctx: &VmContext) -> Result<Value, BuiltinError> {
    build_loadcontext(ctx, ContextId::ROOT).map_err(BuiltinError::from_exception)
}

/// `AssemblyLoadContext.CreateCollectible(string name)` (static) → a new collectible context.
pub(crate) fn lctx_create_collectible(ctx: &VmContext, name: &Str) -> Result<Value, BuiltinError> {
    let name = name.as_ref();
    let cid = ctx.loader().create_collectible_context(name);
    build_loadcontext(ctx, cid).map_err(BuiltinError::from_exception)
}

/// `ctx.Load(string zpkgPath)` (instance) → the loaded `Assembly`.
/// Collectible code is reached through assembly-qualified reflection.
pub(crate) fn lctx_load(ctx: &VmContext, this: &Value, path: &Str) -> Result<Value, BuiltinError> {
    let cid = ctx_handle_of(this)?;
    let path = path.as_ref();
    let aid = ctx.loader().load_context_program(cid, path).map_err(|error| match error {
        ContextLoadError::Inactive => BuiltinError::InvalidOperation(
            "AssemblyLoadContext.Load: context is unloading (cannot load new assemblies)".into(),
        ),
        ContextLoadError::Decode(error) => {
            BuiltinError::from_exception(anyhow::anyhow!("AssemblyLoadContext.Load(\"{path}\"): {error}"))
        }
    })?;
    build_assembly(ctx, aid).map_err(BuiltinError::from_exception)
}

/// `ctx.__unload()` (instance) — mark this collectible context `Unloading`
/// (add-lazy-context-unload). Idempotent. Root is filtered in z42
/// (`Unload()` throws `InvalidOperationException` before reaching here);
/// `RootRejected` here is a defensive backstop. Actual arena reclamation is
/// GC-driven (see `ContextRegistry::reclaim`).
pub(crate) fn lctx_unload(ctx: &VmContext, this: &Value) -> Result<(), BuiltinError> {
    let cid = ctx_handle_of(this)?;
    match ctx.loader().unload_context(cid) {
        UnloadOutcome::Marked | UnloadOutcome::AlreadyUnloading => Ok(()),
        UnloadOutcome::RootRejected => Err(BuiltinError::InvalidOperation(
            "AssemblyLoadContext.Unload: the root context cannot be unloaded".into())),
        UnloadOutcome::NotFound => Err(BuiltinError::InvalidOperation(
            "AssemblyLoadContext.Unload: unknown context".into())),
    }
}

/// `ctx.Name` (instance getter).
pub(crate) fn lctx_name(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
    let cid = ctx_handle_of(this)?;
    let name = ctx.loader().context_name(cid).unwrap_or_default();
    Ok(Value::Str(name.into()))
}

/// `ctx.IsCollectible` (instance getter).
pub(crate) fn lctx_is_collectible(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
    let cid = ctx_handle_of(this)?;
    let b = ctx.loader().context_is_collectible(cid).unwrap_or(false);
    Ok(Value::Bool(b))
}

/// `ctx.GetAssemblies()` (instance) → the assemblies loaded into this context.
pub(crate) fn lctx_assemblies(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
    let cid = ctx_handle_of(this)?;
    let aids = ctx.loader().context_assemblies(cid);
    let mut out = Vec::with_capacity(aids.len());
    for aid in aids {
        out.push(build_assembly(ctx, aid).map_err(BuiltinError::from_exception)?);
    }
    Ok(ctx.heap().alloc_array(out))
}

// ── Assembly builtins ────────────────────────────────────────────────────────

/// `asm.Name` (instance getter).
pub(crate) fn asm_name(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
    let aid = asm_handle_of(this)?;
    let name = ctx.loader().assembly_name(aid).unwrap_or_default();
    Ok(Value::Str(name.into()))
}

/// `asm.IsCollectible` (instance getter).
pub(crate) fn asm_is_collectible(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
    let aid = asm_handle_of(this)?;
    let b = ctx.loader().assembly_is_collectible(aid);
    Ok(Value::Bool(b))
}

/// `asm.LoadContext` (instance getter) → the owning context.
pub(crate) fn asm_loadcontext(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
    let aid = asm_handle_of(this)?;
    let cid = ctx.loader().assembly_context(aid).unwrap_or(ContextId::ROOT);
    build_loadcontext(ctx, cid).map_err(BuiltinError::from_exception)
}

/// `asm.GetTypes()` (instance) → the types defined by this assembly, each
/// stamped with its `__asmId` so `IsCollectible` / `Assembly` resolve.
pub(crate) fn asm_get_types(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
    let aid = asm_handle_of(this)?;
    let tds = ctx.loader().assembly_types(aid);
    let mut out = Vec::with_capacity(tds.len());
    for td in tds {
        let tv = make_type_object(ctx, td);
        set_type_asm_id(&tv, aid);
        out.push(tv);
    }
    Ok(ctx.heap().alloc_array(out))
}

/// `Assembly.GetFunctions()` → the assembly's free (top-level) functions as `MethodInfo[]`
/// (sorted by qualified name). Each `MethodInfo` is resolved by qualified name against the
/// live VM, so its attributes / signature / `Invoke` are available once the module is also
/// loaded executable (`Std.Runtime.ModuleLoader.Load`); a reflect-only projection still
/// lists the names.
pub(crate) fn asm_get_functions(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
    let aid = asm_handle_of(this)?;
    let names = ctx.loader().assembly_function_names(aid);
    let mut out = Vec::with_capacity(names.len());
    for q in &names {
        let simple = q.rsplit('.').next().unwrap_or(q);
        out.push(super::reflection::build_free_function_info(ctx, simple, q, aid).map_err(BuiltinError::from_exception)?);
    }
    Ok(ctx.heap().alloc_array(out))
}

// ── Type collectibility builtins ─────────────────────────────────────────────

/// `Type.IsCollectible` (instance getter).
pub(crate) fn type_is_collectible(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
    Ok(Value::Bool(super::reflection::has_collectible_component(ctx, this)))
}

/// `Type.Assembly` (instance getter) → the assembly that defines this type.
pub(crate) fn type_assembly(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
    let aid = type_asm_id(std::slice::from_ref(this));
    build_assembly(ctx, aid).map_err(BuiltinError::from_exception)
}

#[cfg(test)]
#[path = "assemblyloadcontext_tests.rs"]
mod assemblyloadcontext_tests;

#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;

    #[builtin(name = "__lctx_default")]
    pub(crate) fn default_ctx(ctx: &VmContext) -> Result<Value, BuiltinError> { lctx_default(ctx) }

    #[builtin(name = "__lctx_create_collectible")]
    pub(crate) fn create_collectible(ctx: &VmContext, name: &Str) -> Result<Value, BuiltinError> {
        lctx_create_collectible(ctx, name)
    }

    #[builtin(name = "__lctx_load", reenters)]
    pub(crate) fn load(ctx: &VmContext, this: &Value, path: &Str) -> Result<Value, BuiltinError> {
        lctx_load(ctx, this, path)
    }

    #[builtin(name = "__lctx_unload")]
    pub(crate) fn unload(ctx: &VmContext, this: &Value) -> Result<(), BuiltinError> { lctx_unload(ctx, this) }

    #[builtin(name = "__lctx_load_linked", reenters)]
    pub(crate) fn load_linked(ctx: &VmContext, this: &Value, path: &Str) -> Result<Value, BuiltinError> {
        let id = ctx_handle_of(this)?;
        if id == ContextId::ROOT {
            return Err(BuiltinError::InvalidOperation("Linking local dependencies requires a collectible context".into()));
        }
        let assembly = ctx.loader().load_private(id, path.as_ref(), true)
            .map_err(|e| BuiltinError::InvalidOperation(format!("Cannot load assembly {path}: {e:?}")))?;
        build_assembly(ctx, assembly).map_err(BuiltinError::from_exception)
    }

    #[builtin(name = "__lctx_load_resolved", reenters)]
    pub(crate) fn load_resolved(
        ctx: &VmContext, this: &Value, path: &Str, resolver: &Value,
    ) -> Result<Value, BuiltinError> {
        let id = ctx_handle_of(this)?;
        let invalid = BuiltinError::InvalidOperation;
        if id == ContextId::ROOT {
            return Err(invalid("Linking local dependencies requires a collectible context".into()));
        }
        let callback = *resolver;
        let _pins = ctx.heap().pin_all([*this, callback]);
        let path = path.to_string();
        use crate::loader::package::DependencySource;
        use crate::metadata::private_imports::SharedTarget;
        let mut handles = ctx.heap().pinned_roots();
        let assembly = ctx.loader().load_private_resolving(id, &path, true, |requester, file| {
            let selected = super::super::reflection::plugin::resolve_dependency(ctx, callback, requester, file)?;
            anyhow::ensure!(ctx.loader().context_active(id), "Context unloaded during dependency resolution");
            match selected {
                Value::Null => Ok(None),
                Value::Str(path) => Ok(Some(DependencySource::Path(path.to_string()))),
                handle => {
                    handles.pin(handle);
                    let assembly = asm_handle_of(&handle)?;
                    let module = ctx.loader().active_plugin_module(assembly)
                        .ok_or_else(|| invalid("Expected an active collectible dependency".into()))?;
                    Ok(Some(DependencySource::Shared(SharedTarget { assembly, module }, handle)))
                }
            }
        }).map_err(|error| match error {
            ContextLoadError::Inactive => invalid("Inactive context".into()),
            ContextLoadError::Decode(error) => error.downcast::<BuiltinError>()
                .unwrap_or_else(|e| invalid(format!("Cannot load assembly {path}: {e:#}"))),
        })?;
        build_assembly(ctx, assembly).map_err(BuiltinError::from_exception)
    }

    #[builtin(name = "__lctx_activate_plugin", reenters)]
    pub(crate) fn start_plugin(
        ctx: &VmContext, assembly: &Value, class: &Str,
    ) -> Result<Value, BuiltinError> {
        super::super::reflection::plugin::start(ctx, assembly, asm_handle_of(assembly)?, class)
    }

    #[builtin(name = "__lctx_invoke_plugin", reenters)]
    pub(crate) fn invoke_plugin(
        ctx: &VmContext, assembly: &Value, receiver: &Value, input: &Value,
    ) -> Result<Value, BuiltinError> {
        super::super::reflection::plugin::call(ctx, asm_handle_of(assembly)?, receiver, input)
    }

    #[builtin(name = "__lctx_id")]
    pub(crate) fn id(this: &Value) -> Result<Value, BuiltinError> {
        Ok(Value::I64(ctx_handle_of(this)?.0.into()))
    }

    #[builtin(name = "__lctx_diagnostics")]
    pub(crate) fn diagnostics(ctx: &VmContext, id: i64) -> String {
        u32::try_from(id).map_or_else(|_| "Unknown".into(), |id| ctx.loader().context_diagnostics(ContextId(id)))
    }

    #[builtin(name = "__lctx_path")]
    pub(crate) fn path(ctx: &VmContext, id: i64, max_nodes: i64) -> Result<Value, BuiltinError> {
        let limit = usize::try_from(max_nodes).ok().filter(|&n| n > 0)
            .ok_or_else(|| BuiltinError::ArgumentOutOfRange("maxNodes must be positive".into()))?;
        let path = u32::try_from(id).map_or_else(|_| Vec::new(), |id| {
            crate::diagnostics::unload_path(ctx, ContextId(id), limit)
        });
        Ok(ctx.heap().alloc_array(path.into_iter().map(|s| Value::Str(s.into())).collect()))
    }

    #[builtin(name = "__lctx_active")]
    pub(crate) fn active(ctx: &VmContext, this: &Value) -> Result<bool, BuiltinError> {
        Ok(ctx.loader().context_active(ctx_handle_of(this)?))
    }

    #[builtin(name = "__lctx_drop_plans")]
    pub(crate) fn drop_plans(ctx: &VmContext, this: &Value) -> Result<(), BuiltinError> {
        let id = ctx_handle_of(this)?;
        if ctx.loader().context_is_collectible(id) != Some(true) {
            return Err(BuiltinError::InvalidOperation("Not a collectible context".into()));
        }
        // Active calls hold their own Arc. Neither static values nor live
        // reflection handle identities are invalidated by trimming plans.
        let assemblies = ctx.loader().context_assemblies(id);
        for &assembly in &assemblies {
            if let Some(module) = ctx.loader().assembly_module(assembly) {
                if let Some(private) = &module.private { private.imports.clear_receivers(); }
            }
        }
        ctx.core().exec().engines.reclaim_assembly_plans(&assemblies.into_iter().collect());
        Ok(())
    }

    #[builtin(name = "__lctx_paths")]
    pub(crate) fn paths(ctx: &VmContext, id: i64, max_paths: i64, max_nodes: i64) -> Result<Value, BuiltinError> {
        let positive = |n: i64| usize::try_from(n).ok().filter(|&n| n > 0)
            .ok_or_else(|| BuiltinError::ArgumentOutOfRange("path and node budgets must be positive".into()));
        let (paths, nodes) = (positive(max_paths)?, positive(max_nodes)?);
        let paths = u32::try_from(id).map_or_else(|_| Vec::new(), |id| {
            crate::diagnostics::unload_paths(ctx, ContextId(id), nodes, paths)
        });
        Ok(ctx.heap().alloc_array(paths.into_iter().map(|s| Value::Str(s.into())).collect()))
    }

    #[builtin(name = "__lctx_name")]
    pub(crate) fn name(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> { lctx_name(ctx, this) }

    #[builtin(name = "__lctx_is_collectible")]
    pub(crate) fn is_collectible(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        lctx_is_collectible(ctx, this)
    }

    #[builtin(name = "__lctx_assemblies")]
    pub(crate) fn assemblies(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        lctx_assemblies(ctx, this)
    }

    #[builtin(name = "__asm_name")]
    pub(crate) fn asm_name_of(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> { asm_name(ctx, this) }

    #[builtin(name = "__asm_package_name")]
    pub(crate) fn package_name(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let module = ctx.loader().assembly_module(asm_handle_of(this)?);
        let name = module.as_ref().and_then(|m| m.private.as_ref()).and_then(|p| p.imports.package.as_deref());
        Ok(Value::Str(name.unwrap_or_default().into()))
    }

    #[builtin(name = "__asm_package_version")]
    pub(crate) fn package_version(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let module = ctx.loader().assembly_module(asm_handle_of(this)?);
        let version = module.as_ref().and_then(|m| m.private.as_ref()).and_then(|p| p.imports.version.as_deref());
        Ok(Value::Str(version.unwrap_or_default().into()))
    }

    #[builtin(name = "__asm_is_collectible")]
    pub(crate) fn asm_is_coll(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> { asm_is_collectible(ctx, this) }

    #[builtin(name = "__asm_loadcontext")]
    pub(crate) fn asm_lctx(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> { asm_loadcontext(ctx, this) }

    #[builtin(name = "__asm_get_types")]
    pub(crate) fn asm_types(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> { asm_get_types(ctx, this) }

    #[builtin(name = "__asm_get_functions")]
    pub(crate) fn asm_fns(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> { asm_get_functions(ctx, this) }

    #[builtin(name = "__type_is_collectible")]
    pub(crate) fn type_is_coll(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        type_is_collectible(ctx, this)
    }

    #[builtin(name = "__type_assembly")]
    pub(crate) fn type_asm(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> { type_assembly(ctx, this) }
}
