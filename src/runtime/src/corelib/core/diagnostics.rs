//! Heap retention diagnostic builtins — backing `Std.Diagnostics.Heap`
//! (add-heap-retention-diagnostics).
//!
//! `DirectReferrers(obj)` (L1) / `RetainingRoots(obj)` (L2) resolve the target's
//! heap identity and delegate to the GC's reverse-graph query (which forces a
//! full GC first for accuracy). Results are projected into z42 `Retainer` /
//! `RootRef` objects. All three builtins are pure queries from the caller's
//! viewpoint — the world stop is an implementation detail, no z42 code runs.

use crate::exec::builtin_abi::BuiltinError;
use crate::gc::walk::RootKind;
use crate::object::NativeData;
use crate::object::Value;
use crate::vm::VmContext;

const STD_RETAINER: &str = "Std.Diagnostics.Retainer";
const STD_ROOTREF: &str = "Std.Diagnostics.RootRef";
/// expose-diagnostics-counters : return type of
/// `Std.Diagnostics.Runtime.Counters()` — 11 read-only auto-properties
/// (7 runtime counters + `allocations` + 3 generational GC fields).
const STD_RUNTIME_COUNTERS: &str = "Std.Diagnostics.RuntimeCounters";

/// Allocate a z42 class instance, writing named slots by `field_index`. A class the
/// caller's own package declares not being loaded is a loader / VM bug.
fn alloc_named(ctx: &VmContext, type_name: &str, named: &[(&str, Value)]) -> Result<Value, BuiltinError> {
    let td = ctx
        .loader().try_lookup_type(type_name)
        .ok_or_else(|| BuiltinError::Internal(format!(
            "diagnostics: {type_name} not loaded (z42.core missing?)")))?;
    let mut slots = vec![Value::Null; td.fields.len()];
    for (k, v) in named {
        if let Some(&i) = td.field_index.get(*k) {
            slots[i] = v.clone();
        }
    }
    Ok(ctx.heap().alloc_object(td, slots, NativeData::None))
}

fn unload_assembly(ctx: &VmContext, info: Option<&crate::diagnostics::UnloadAssembly>) -> Result<Value, BuiltinError> {
    let Some(info) = info else { return Ok(Value::Null); };
    alloc_named(ctx, "Std.Runtime.UnloadAssembly", &[
        ("__prop_ContextId", Value::I64(info.context.0.into())),
        ("__prop_AssemblyId", Value::I64(info.assembly.0.into())),
        ("__prop_ContextName", Value::Str(info.name.as_str().into())),
        ("__prop_PackageName", Value::Str(info.package.as_deref().unwrap_or_default().into())),
        ("__prop_PackageVersion", Value::Str(info.version.as_deref().unwrap_or_default().into())),
    ])
}

fn unload_step(ctx: &VmContext, step: &crate::diagnostics::UnloadStep) -> Result<Value, BuiltinError> {
    let mut pins = ctx.heap().pinned_roots();
    let source = unload_assembly(ctx, step.source.as_deref())?;
    pins.pin(source);
    let target = unload_assembly(ctx, step.target.as_deref())?;
    pins.pin(target);
    alloc_named(ctx, "Std.Runtime.UnloadStep", &[
        ("__prop_Kind", Value::Str(step.kind.into())),
        ("__prop_Name", Value::Str(step.name.as_str().into())),
        ("__prop_Source", source),
        ("__prop_Target", target),
    ])
}

// Build managed objects only after the heap pause. Keep each unfinished
// array's elements rooted across allocations, including nested projections.
pub(super) fn unload_report(ctx: &VmContext, report: crate::diagnostics::UnloadReport) -> Result<Value, BuiltinError> {
    let mut pins = ctx.heap().pinned_roots();
    let mut paths = Vec::new();
    for group in report.groups {
        for root in &group.roots {
            let mut step_pins = ctx.heap().pinned_roots();
            let mut steps = Vec::with_capacity(1 + group.tail.len());
            for step in std::iter::once(root).chain(&group.tail) {
                let value = unload_step(ctx, step)?;
                step_pins.pin(value);
                steps.push(value);
            }
            let steps = ctx.heap().alloc_array_typed("Std.Runtime.UnloadStep", steps);
            step_pins.pin(steps);
            let path = alloc_named(ctx, "Std.Runtime.UnloadPath", &[
                ("__prop_Steps", steps),
                ("__prop_Reason", Value::Str(group.reason.as_str().into())),
            ])?;
            pins.pin(path);
            paths.push(path);
        }
    }
    let paths = ctx.heap().alloc_array_typed("Std.Runtime.UnloadPath", paths);
    pins.pin(paths);
    alloc_named(ctx, "Std.Runtime.UnloadReport", &[
        ("__prop_Paths", paths),
        ("__prop_IsTruncated", Value::Bool(report.truncated)),
    ])
}

/// `Std.Diagnostics.Heap.DirectReferrers(object target)` (static) → `Retainer[]`.
pub(crate) fn heap_direct_referrers(ctx: &VmContext, target: &Value) -> Result<Value, BuiltinError> {
    let referrers = crate::diagnostics::retention::direct_referrers(ctx, target)
        .map_err(|error| BuiltinError::NotSupported(format!("profiler unavailable: {error:#}")))?;
    let mut out = Vec::with_capacity(referrers.len());
    for r in referrers {
        out.push(alloc_named(
            ctx,
            STD_RETAINER,
            &[
                ("TypeName", Value::Str(r.type_name.into())),
                ("Id", Value::I64(r.id as i64)),
            ],
        )?);
    }
    Ok(ctx.heap().alloc_array(out))
}

/// `Std.Diagnostics.Heap.RetainingRoots(object target)` (static) → `RootRef[]`.
pub(crate) fn heap_retaining_roots(ctx: &VmContext, target: &Value) -> Result<Value, BuiltinError> {
    let roots = crate::diagnostics::retention::retaining_roots(ctx, target)
        .map_err(|error| BuiltinError::NotSupported(format!("profiler unavailable: {error:#}")))?;
    let mut out = Vec::with_capacity(roots.len());
    for r in roots {
        // `RootRef.Kind` is a z42 `RootKind` enum, i64-backed; the discriminant
        // matches the Rust `RootKind` repr (StaticField=0 … Pinned=3).
        out.push(alloc_named(
            ctx,
            STD_ROOTREF,
            &[("Kind", Value::I64(root_kind_ord(r.kind)))],
        )?);
    }
    Ok(ctx.heap().alloc_array(out))
}

/// `Std.Diagnostics.Runtime.Counters()` (static) → `RuntimeCounters`.
///
/// expose-diagnostics-counters (script-profiling P1c): surfaces the
/// runtime counter snapshot + heap-derived numbers to z42 scripts. Same two
/// sources `diagnostics/exit_report.rs` merges into its `ProfileSnapshot` for `--stats`
/// (`RuntimeCounters::snapshot` + `HeapStats`), so a script reading these fields
/// sees values consistent with the exit JSON (modulo the natural sampling-instant
/// skew). `allocations` reuses `HeapStats.allocations` (the SoT) — never
/// re-counted on the hot path.
pub(crate) fn diag_counters(ctx: &VmContext) -> Result<Value, BuiltinError> {
    let (c, h) = crate::diagnostics::capture_counters(ctx);
    alloc_named(
        ctx,
        STD_RUNTIME_COUNTERS,
        &[
            ("__prop_BuiltinCalls", Value::I64(c.builtin_calls as i64)),
            ("__prop_NativeCalls", Value::I64(c.native_calls as i64)),
            ("__prop_JitMethodsCompiled", Value::I64(c.jit_methods_compiled as i64)),
            ("__prop_JitCompileUsTotal", Value::I64(c.jit_compile_us_total as i64)),
            ("__prop_JitNativeFromInterp", Value::I64(c.jit_native_from_interp as i64)),
            ("__prop_ExceptionsThrown", Value::I64(c.exceptions_thrown as i64)),
            ("__prop_ExceptionsCaught", Value::I64(c.exceptions_caught as i64)),
            ("__prop_AsyncSuspensions", Value::I64(c.async_suspensions as i64)),
            ("__prop_TasksSpawned", Value::I64(c.tasks_spawned as i64)),
            ("__prop_WorkSteals", Value::I64(c.work_steals as i64)),
            ("__prop_CarrierCompensations", Value::I64(c.carrier_compensations as i64)),
            ("__prop_Allocations", Value::I64(h.allocations as i64)),
            ("__prop_MinorCollections", Value::I64(h.minor_collections as i64)),
            ("__prop_MajorCollections", Value::I64(h.major_collections as i64)),
            ("__prop_ReclaimedBytes", Value::I64(h.reclaimed_bytes as i64)),
        ],
    )
}

fn root_kind_ord(k: RootKind) -> i64 {
    match k {
        RootKind::StaticField => 0,
        RootKind::StackFrame => 1,
        RootKind::Pinned => 2,
    }
}

/// 堆滞留诊断 / 计数器投影迁 builtin ABI v2(P1-8 批次 12b)。两个 retention 查询
/// 停世界但不执行 z42 代码;非堆目标按 lenient 约定回空数组。
#[z42_rs::builtins]
pub(crate) mod typed {
    use super::*;

    #[builtin(name = "__heap_direct_referrers")]
    pub(crate) fn direct_referrers(ctx: &VmContext, target: &Value) -> Result<Value, BuiltinError> {
        heap_direct_referrers(ctx, target)
    }

    #[builtin(name = "__heap_retaining_roots")]
    pub(crate) fn retaining_roots(ctx: &VmContext, target: &Value) -> Result<Value, BuiltinError> {
        heap_retaining_roots(ctx, target)
    }

    #[builtin(name = "__diag_counters")]
    pub(crate) fn diag_counters(ctx: &VmContext) -> Result<Value, BuiltinError> {
        super::diag_counters(ctx)
    }
}

#[cfg(test)]
#[path = "diagnostics_tests.rs"]
mod diagnostics_tests;
