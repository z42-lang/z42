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

use anyhow::Result;

use crate::exec::builtin_abi::BuiltinError;

use super::reflection::make_type_object;
use crate::loader::contexts::{AssemblyId, ContextId, ContextLoadError, Projection, UnloadOutcome};
use crate::object::{NativeData, Str, Value};
use crate::vm::VmContext;

const STD_LOADCONTEXT: &str = "Std.Runtime.AssemblyLoadContext";
const STD_ASSEMBLY: &str = "Std.Reflection.Assembly";
const ASM_ID_SLOT: &str = "__asmId";

// ── object builders ─────────────────────────────────────────────────────────

fn project(ctx: &VmContext, type_name: &str, native: NativeData) -> Result<Value> {
    let slot = ctx.loader().projection(&native)
        .ok_or_else(|| anyhow::anyhow!("Unknown {type_name}"))?;
    project_slot(ctx, type_name, native, &slot)
}

/// Publish one live managed object per registry identity. Allocation may run
/// GC, so release the slot lock first and check again before publishing.
fn project_slot(ctx: &VmContext, type_name: &str, native: NativeData, slot: &Projection) -> Result<Value> {
    let upgrade = |weak: &crate::gc::WeakRef| ctx.heap().upgrade_weak(weak);
    if let Some(value) = slot.lock().as_ref().and_then(upgrade) { return Ok(value); }
    let td = ctx.loader().try_lookup_type(type_name).ok_or_else(|| {
        anyhow::anyhow!("load-context: {type_name} not loaded (z42.core missing?)")
    })?;
    let slots = vec![Value::Null; td.fields.len()];
    let value = ctx.heap().alloc_object(td, slots, native);
    let weak = ctx.heap().make_weak(&value);
    let mut current = slot.lock();
    if let Some(existing) = current.as_ref().and_then(upgrade) { return Ok(existing); }
    *current = weak;
    Ok(value)
}

fn build_loadcontext(ctx: &VmContext, cid: ContextId) -> Result<Value> {
    project(ctx, STD_LOADCONTEXT, NativeData::LoadContextHandle(cid))
}

fn build_assembly(ctx: &VmContext, aid: AssemblyId) -> Result<Value> {
    project(ctx, STD_ASSEMBLY, NativeData::AssemblyHandle(aid))
}

// ── handle / arg readers ────────────────────────────────────────────────────

fn ctx_handle_of(this: &Value) -> Result<ContextId, BuiltinError> {
    if let Value::Object(obj) = this {
        let borrowed = obj.borrow();
        if let NativeData::LoadContextHandle(id) = borrowed.native() { return Ok(*id); }
        if let Some(&slot) = borrowed.type_desc.field_index.get("_handle") {
            if let Value::Object(inner) = borrowed.field_value(slot) {
                if let NativeData::LoadContextHandle(id) = inner.borrow().native() { return Ok(*id); }
            }
        }
    }
    Err(BuiltinError::Argument("Expected an AssemblyLoadContext receiver".into()))
}

fn asm_handle_of(this: &Value) -> Result<AssemblyId, BuiltinError> {
    if let Value::Object(obj) = this {
        if let NativeData::AssemblyHandle(id) = obj.borrow().native() { return Ok(*id); }
    }
    Err(BuiltinError::Argument("Expected an Assembly receiver".into()))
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

#[cfg(test)]
#[path = "assemblyloadcontext_tests.rs"]
mod assemblyloadcontext_tests;

#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;

    #[builtin(name = "__lctx_default")]
    pub(crate) fn lctx_default(ctx: &VmContext) -> Result<Value, BuiltinError> {
        build_loadcontext(ctx, ContextId::ROOT).map_err(BuiltinError::from_exception)
    }

    /// `AssemblyLoadContext.CreateCollectible(string name)` (static) → a new collectible context.
    #[builtin(name = "__lctx_create_collectible")]
    pub(crate) fn lctx_create_collectible(ctx: &VmContext, name: &Str) -> Result<Value, BuiltinError> {
        let name = name.as_ref();
        let cid = ctx.loader().create_collectible_context(name);
        build_loadcontext(ctx, cid).map_err(BuiltinError::from_exception)
    }

    #[builtin(name = "__lctx_create_automatic")]
    pub(crate) fn create_automatic(ctx: &VmContext, name: &Str) -> Result<Value, BuiltinError> {
        let handle = lctx_create_collectible(ctx, name)?;
        ctx.loader().enable_automatic(ctx_handle_of(&handle)?);
        Ok(handle)
    }

    /// Initialize a subclassed `AssemblyLoadContext` instance with a fresh collectible context.
    #[builtin(name = "__lctx_init")]
    pub(crate) fn lctx_init(ctx: &VmContext, this: &Value, name: &Str, automatic: bool) -> Result<(), BuiltinError> {
        let Value::Object(obj) = this else {
            return Err(BuiltinError::Argument("Expected an AssemblyLoadContext receiver".into()));
        };
        if ctx_handle_of(this).is_ok() {
            return Err(BuiltinError::InvalidOperation("AssemblyLoadContext is already initialized".into()));
        }
        let cid = ctx.loader().create_collectible_context(name.as_ref());
        if automatic {
            ctx.loader().enable_automatic(cid);
        }
        let native = NativeData::LoadContextHandle(cid);
        let td = ctx.loader().try_lookup_type(STD_LOADCONTEXT).ok_or_else(|| {
            BuiltinError::InvalidOperation("load-context: AssemblyLoadContext not loaded".into())
        })?;
        let slots = vec![Value::Null; td.fields.len()];
        let handle = ctx.heap().alloc_object(td, slots, native.clone());
        let handle_slot = obj.borrow().type_desc.field_index.get("_handle").copied().ok_or_else(|| {
            BuiltinError::InvalidOperation("AssemblyLoadContext missing _handle slot".into())
        })?;
        obj.borrow().set_field_value(handle_slot, &handle);
        if let Some(slot) = ctx.loader().projection(&native) {
            *slot.lock() = ctx.heap().make_weak(this);
        }
        Ok(())
    }

    #[builtin(name = "__lctx_automatic")]
    pub(crate) fn automatic(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        Ok(Value::Bool(ctx.loader().automatic_context(ctx_handle_of(this)?)))
    }

    #[builtin(name = "__lctx_unload")]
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

    #[builtin(name = "__lctx_name")]
    pub(crate) fn lctx_name(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let cid = ctx_handle_of(this)?;
        let name = ctx.loader().context_name(cid).unwrap_or_default();
        Ok(Value::Str(name.into()))
    }

    #[builtin(name = "__lctx_is_collectible")]
    pub(crate) fn lctx_is_collectible(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let cid = ctx_handle_of(this)?;
        let b = ctx.loader().context_is_collectible(cid).unwrap_or(false);
        Ok(Value::Bool(b))
    }

    #[builtin(name = "__lctx_assemblies")]
    pub(crate) fn lctx_assemblies(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let cid = ctx_handle_of(this)?;
        let Some(slots) = ctx.loader().assembly_projections(cid) else {
            return Ok(ctx.heap().alloc_array(Vec::new()));
        };
        assembly_array(ctx, slots.slots())
    }

    #[builtin(name = "__lctx_package_assembly")]
    pub(crate) fn package_assembly(ctx: &VmContext, this: &Value, name: &Str) -> Result<Value, BuiltinError> {
        let cid = ctx_handle_of(this)?;
        let Some(id) = ctx.loader().package_assembly(cid, name.as_ref()) else { return Ok(Value::Null); };
        build_assembly(ctx, id).map_err(BuiltinError::from_exception)
    }

    fn assembly_array(ctx: &VmContext, slots: &[(AssemblyId, Projection)]) -> Result<Value, BuiltinError> {
        let mut out = Vec::with_capacity(slots.len());
        let mut pins = ctx.heap().pinned_roots();
        for &(aid, ref slot) in slots {
            let assembly = project_slot(ctx, STD_ASSEMBLY, NativeData::AssemblyHandle(aid), slot)
                .map_err(BuiltinError::from_exception)?;
            pins.pin(assembly);
            out.push(assembly);
        }
        Ok(ctx.heap().alloc_array(out))
    }

    #[builtin(name = "__lctx_load_path", reenters)]
    pub(crate) fn load_path(
        ctx: &VmContext, this: &Value, path: &Str, siblings: bool, resolver: &Value, fresh: bool,
    ) -> Result<Value, BuiltinError> {
        let id = ctx_handle_of(this)?;
        let invalid = BuiltinError::InvalidOperation;
        if (siblings || fresh) && id == ContextId::ROOT {
            return Err(invalid("Linking local dependencies requires a collectible context".into()));
        }
        let callback = *resolver;
        let _pins = ctx.heap().pin_all([*this, callback]);
        let path = path.to_string();
        use crate::loader::package::DependencySource;
        use crate::metadata::private_imports::SharedTarget;
        let mut handles = ctx.heap().pinned_roots();
        let assembly = ctx.loader().load_context_program(id, &path, siblings, fresh, |requester, file| {
            if matches!(callback, Value::Null) { return Ok(None); }
            let selected = super::super::reflection::dependency::resolve_dependency(ctx, callback, requester, file)?;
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
            ContextLoadError::Conflict(message) => invalid(message),
            ContextLoadError::Inactive => invalid("AssemblyLoadContext.Load: context is unloading (cannot load new assemblies)".into()),
            ContextLoadError::Decode(error) if !siblings => {
                BuiltinError::from_exception(anyhow::anyhow!("AssemblyLoadContext.Load(\"{path}\"): {error}"))
            }
            ContextLoadError::Decode(error) => error.downcast::<BuiltinError>()
                .unwrap_or_else(|e| invalid(format!("Cannot load assembly {path}: {e:#}"))),
        })?;
        build_assembly(ctx, assembly).map_err(BuiltinError::from_exception)
    }

    #[builtin(name = "__lctx_id")]
    pub(crate) fn id(this: &Value) -> Result<Value, BuiltinError> {
        Ok(Value::I64(ctx_handle_of(this)?.0.into()))
    }

    #[builtin(name = "__lctx_active_ids")]
    pub(crate) fn active_ids(ctx: &VmContext) -> Value {
        let ids = ctx.loader().active_context_ids();
        ctx.heap().alloc_array_typed("long", ids.into_iter().map(|id| Value::I64(id.0.into())).collect())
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
        let assemblies = ctx.loader().clear_context_receivers(id)
            .ok_or_else(|| BuiltinError::InvalidOperation("Not a collectible context".into()))?;
        // Active calls hold their own Arc. Neither static values nor live
        // reflection handle identities are invalidated by trimming plans.
        ctx.core().exec().engines.reclaim_assembly_plans(&assemblies);
        Ok(())
    }

    use super::super::diagnostics::budgets;

    #[builtin(name = "__lctx_unload_report")]
    pub(crate) fn report(ctx: &VmContext, id: i64, max_paths: i64, max_nodes: i64) -> Result<Value, BuiltinError> {
        let (paths, nodes) = budgets(max_paths, max_nodes)?;
        let report = u32::try_from(id).map_or_else(|_| Default::default(), |id| {
            crate::diagnostics::unload_report(ctx, ContextId(id), nodes, paths)
        });
        super::super::diagnostics::retention_report(ctx, report)
    }

    #[builtin(name = "__lctx_paths")]
    pub(crate) fn paths(ctx: &VmContext, id: i64, max_paths: i64, max_nodes: i64) -> Result<Value, BuiltinError> {
        let (paths, nodes) = budgets(max_paths, max_nodes)?;
        let paths = u32::try_from(id).map_or_else(|_| Vec::new(), |id| {
            crate::diagnostics::unload_paths(ctx, ContextId(id), nodes, paths)
        });
        Ok(ctx.heap().alloc_array(paths.into_iter().map(|s| Value::Str(s.into())).collect()))
    }

    #[builtin(name = "__asm_name")]
    pub(crate) fn asm_name(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let aid = asm_handle_of(this)?;
        let name = ctx.loader().assembly_name(aid).unwrap_or_default();
        Ok(Value::Str(name.into()))
    }

    #[builtin(name = "__asm_is_collectible")]
    pub(crate) fn asm_is_collectible(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let aid = asm_handle_of(this)?;
        let b = ctx.loader().assembly_is_collectible(aid);
        Ok(Value::Bool(b))
    }

    #[builtin(name = "__asm_loadcontext")]
    pub(crate) fn asm_loadcontext(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let aid = asm_handle_of(this)?;
        let cid = ctx.loader().assembly_context(aid).unwrap_or(ContextId::ROOT);
        build_loadcontext(ctx, cid).map_err(BuiltinError::from_exception)
    }

    #[builtin(name = "__asm_get_types")]
    pub(crate) fn asm_get_types(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let aid = asm_handle_of(this)?;
        let tds = ctx.loader().assembly_types(aid);
        let resident = ctx.loader().resident_manifest(aid).is_some();
        let mut out = Vec::with_capacity(tds.len());
        let mut pins = ctx.heap().pinned_roots();
        for td in tds {
            let tv = make_type_object(ctx, td);
            if !resident { set_type_asm_id(&tv, aid); }
            pins.pin(tv);
            out.push(tv);
        }
        Ok(ctx.heap().alloc_array(out))
    }

    #[builtin(name = "__asm_get_functions")]
    pub(crate) fn asm_get_functions(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let aid = asm_handle_of(this)?;
        let names = ctx.loader().assembly_function_names(aid);
        let aid = if ctx.loader().resident_manifest(aid).is_some() { AssemblyId::ROOT } else { aid };
        let mut out = Vec::with_capacity(names.len());
        let mut pins = ctx.heap().pinned_roots();
        for q in &names {
            let simple = q.rsplit('.').next().unwrap_or(q);
            let method = super::super::reflection::build_free_function_info(ctx, simple, q, aid).map_err(BuiltinError::from_exception)?;
            pins.pin(method);
            out.push(method);
        }
        Ok(ctx.heap().alloc_array(out))
    }

    #[builtin(name = "__type_is_collectible")]
    pub(crate) fn type_is_collectible(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        Ok(Value::Bool(super::super::reflection::has_collectible_component(ctx, this)))
    }

    #[builtin(name = "__type_assembly")]
    pub(crate) fn type_assembly(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let aid = type_asm_id(std::slice::from_ref(this));
        let aid = if aid == AssemblyId::ROOT {
            super::super::reflection::type_handle_of(this)
                .and_then(|td| ctx.loader().resident_owner(td.id)).unwrap_or(aid)
        } else { aid };
        build_assembly(ctx, aid).map_err(BuiltinError::from_exception)
    }

    #[builtin(name = "__asm_package_name")]
    pub(crate) fn package_name(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let id = asm_handle_of(this)?;
        if let Some((name, _)) = ctx.loader().resident_manifest(id) { return Ok(Value::Str(name.into())); }
        let module = ctx.loader().assembly_module(id);
        let name = module.as_ref().and_then(|m| m.private.as_ref()).and_then(|p| p.imports.package.as_deref());
        Ok(Value::Str(name.unwrap_or_default().into()))
    }

    #[builtin(name = "__asm_package_version")]
    pub(crate) fn package_version(ctx: &VmContext, this: &Value) -> Result<Value, BuiltinError> {
        let id = asm_handle_of(this)?;
        if let Some((_, version)) = ctx.loader().resident_manifest(id) { return Ok(Value::Str(version.into())); }
        let module = ctx.loader().assembly_module(id);
        let version = module.as_ref().and_then(|m| m.private.as_ref()).and_then(|p| p.imports.version.as_deref());
        Ok(Value::Str(version.unwrap_or_default().into()))
    }
}
