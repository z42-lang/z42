//! Diagnostics emitted when an application run finishes or exits the process.
use crate::vm::VmContext;
use std::path::Path;
use std::sync::OnceLock;

struct Options {
    print_stats: bool,
    stats_json: bool,
}

#[derive(Default)]
pub(super) struct ExitReport {
    options: OnceLock<Options>,
    emitted: OnceLock<()>,
}

pub(crate) fn configure_exit_report(ctx: &VmContext, print_stats: bool, stats_json: bool) {
    let _ = ctx.core().diagnostics().exit_report.options.set(Options {
        print_stats,
        stats_json,
    });
}

/// Emit the end-of-run counter snapshot (when requested) and flush the sampling
/// profiler. Called on the normal return path by `run_app` and, before the process
/// dies, by `Environment.Exit`. Low-level embedded VMs can flush sampling
/// without configuring a counter report.
pub(crate) fn report_on_exit<'a>(
    ctx: &VmContext,
    sampling_paths: impl FnOnce() -> (&'a Path, Option<&'a Path>),
) {
    let exit = &ctx.core().diagnostics().exit_report;
    exit.emitted
        .get_or_init(|| emit_report(ctx, exit.options.get(), sampling_paths));
}

fn emit_report<'a>(
    ctx: &VmContext,
    report: Option<&Options>,
    sampling_paths: impl FnOnce() -> (&'a Path, Option<&'a Path>),
) {
    let diagnostics = ctx.core().diagnostics();
    // Capture only on request, after vm.run (even on error). Keep stdout for the application.
    if let Some(report) = report.filter(|report| report.print_stats) {
        eprintln!("{}", render_stats(&capture_stats(ctx), report.stats_json));
    }
    #[cfg(feature = "interp")]
    if crate::config::runtime_config().task_dump {
        eprintln!("{}", ctx.core().exec().task_runtime.format_task_dump());
    }

    // Sampling output is independent of counter reporting.
    if diagnostics.sampler.enabled() {
        // Several applications can target the same output paths.
        static OUTPUT: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        let _output = OUTPUT.lock();
        let (folded_path, trace_path) = sampling_paths();
        let folded_path = folded_path.to_string_lossy();
        match diagnostics.sampler.flush_folded(&folded_path) {
            Ok(()) => eprintln!(
                "z42: sampling profiler → folded stacks: {folded_path}  \
                 (flamegraph: `inferno-flamegraph < {folded_path} > flame.svg`)"
            ),
            Err(e) => eprintln!("z42: failed to write sample folded stacks to {folded_path}: {e}"),
        }
        if let Some(trace_path) = trace_path {
            let trace_path = trace_path.to_string_lossy();
            match diagnostics.sampler.flush_trace(&trace_path) {
                Ok(()) => eprintln!(
                    "z42: sampling profiler → perfetto trace: {trace_path}  \
                     (open at https://ui.perfetto.dev)"
                ),
                Err(e) => eprintln!("z42: failed to write sample trace to {trace_path}: {e}"),
            }
        }
    }
}

/// Exit-only gauges are kept out of the public profile. Missing samples (including
/// busy shards and absent components) must remain distinct from measured zeroes.
struct ExitStats {
    profile: super::ProfileSnapshot,
    gauges: [(&'static str, Option<u64>); 29],
}

fn capture_stats(ctx: &VmContext) -> ExitStats {
    use std::sync::atomic::Ordering::Relaxed;

    let diagnostics = ctx.core().diagnostics();
    let (counters, h) = super::capture_counters(ctx);
    let (park_count, park_us_total, park_max_us) = {
        let ph = diagnostics.park_histogram.lock();
        (ph.count, ph.total_us, if ph.count == 0 { 0 } else { ph.max_us })
    };
    let profile = super::ProfileSnapshot::new(
        counters,
        h.allocations,
        h.minor_collections,
        h.major_collections,
        h.reclaimed_bytes,
    )
    .with_heap_footprint(&h)
    .with_concurrency(
        park_count,
        park_us_total,
        park_max_us,
        diagnostics.lock_contentions.load(Relaxed),
        diagnostics.lock_wait_us.load(Relaxed),
    );
    let [remembered, mark, satb] = ctx.heap().worklist_usage();
    #[cfg(feature = "interp")]
    let counts = {
        let tasks = &ctx.core().exec().task_runtime;
        tasks.diagnostic_counts()
        .map(|n| n.map(|v| v as u64))
    };
    #[cfg(not(feature = "interp"))]
    let counts = [None; 4];
    let [records, scopes, nodes, slots] = counts;
    let caches = ctx.query_cache_usage();
    let gauges = [
        ("roots_pinned", Some(h.roots_pinned)),
        ("gc_remembered_entries", remembered.map(|v| v.0 as u64)),
        (
            "gc_remembered_capacity_bytes",
            remembered.map(|v| v.1 as u64),
        ),
        ("gc_mark_entries", mark.map(|v| v.0 as u64)),
        ("gc_mark_capacity_bytes", mark.map(|v| v.1 as u64)),
        ("gc_satb_entries", satb.map(|v| v.0 as u64)),
        ("gc_satb_capacity_bytes", satb.map(|v| v.1 as u64)),
        ("task_records", records),
        ("task_scopes", scopes),
        ("cancel_nodes", nodes),
        ("wait_slots", slots),
        ("registered_type_ids", Some(ctx.types().len() as u64)),
        ("type_lookup_entries", caches.type_lookup.map(|v| v.0 as u64)),
        ("type_lookup_capacity", caches.type_lookup.map(|v| v.1 as u64)),
        ("fn_lookup_entries", caches.fn_lookup.map(|v| v.0 as u64)),
        ("fn_lookup_capacity", caches.fn_lookup.map(|v| v.1 as u64)),
        ("subclass_entries", caches.subclass.map(|v| v.0 as u64)),
        ("subclass_capacity", caches.subclass.map(|v| v.1 as u64)),
        ("inst_isa_entries", caches.inst_isa.map(|v| v.0 as u64)),
        ("inst_isa_capacity", caches.inst_isa.map(|v| v.1 as u64)),
        ("array_elem_entries", caches.array_elem.map(|v| v.0 as u64)),
        ("array_elem_capacity", caches.array_elem.map(|v| v.1 as u64)),
        ("type_param_elem_entries", caches.type_param_elem.map(|v| v.0 as u64)),
        ("type_param_elem_capacity", caches.type_param_elem.map(|v| v.1 as u64)),
        ("elem_mode_entries", caches.elem_mode.map(|v| v.0 as u64)),
        ("elem_mode_capacity", caches.elem_mode.map(|v| v.1 as u64)),
        ("metadata_bytes", None),
        ("jit_code_page_bytes", None),
        ("process_rss_bytes", None),
    ];
    ExitStats { profile, gauges }
}

/// Preserve the flat JSON sentinel used by xtask profile and the text delimiters.
fn render_stats(stats: &ExitStats, json: bool) -> String {
    use std::fmt::Write;

    let mut out = if json {
        stats.profile.to_json()
    } else {
        stats.profile.to_string()
    };
    let end = if json { "}" } else { "---" };
    if !out.ends_with(end) {
        return out;
    }
    out.truncate(out.len() - end.len());
    for &(name, value) in &stats.gauges {
        if json {
            let _ = write!(out, ",\"{name}\":");
        } else {
            let _ = write!(out, "{name}: ");
        }
        if let Some(n) = value {
            let _ = write!(out, "{n}");
        } else {
            out.push_str(if json { "null" } else { "unavailable" });
        }
        if !json {
            out.push('\n');
        }
    }
    out.push_str(end);
    out
}

#[cfg(test)]
#[path = "exit_report_tests.rs"]
mod tests;
