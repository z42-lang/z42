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
    // --stats: snapshot counters AFTER vm.run (even on error).
    // JSON form (--stats=json) is one line for `xtask profile` to scrape;
    // both go to stderr so program stdout stays the script's own output.
    // Merge the RuntimeCounters snapshot with heap-owned numbers (allocations +
    // GC minor/major/reclaimed) into one ProfileSnapshot so the profile picture
    // is complete in a single line/block.
    if let Some(report) = report.filter(|report| report.print_stats) {
        let (counters, h) = super::capture_counters(ctx);
        // add-concurrency-probes (P1b): safepoint-park distribution (always-on)
        // + user-lock contention counters (0 unless the `profile-contention`
        // feature is built in).
        let (park_count, park_us_total, park_max_us) = {
            let ph = diagnostics.park_histogram.lock();
            (
                ph.count,
                ph.total_us,
                if ph.count == 0 { 0 } else { ph.max_us },
            )
        };
        use std::sync::atomic::Ordering::Relaxed;
        let snap = crate::diagnostics::ProfileSnapshot::new(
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
        eprintln!(
            "{}",
            render_stats(ctx, &snap, h.roots_pinned, report.stats_json)
        );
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

/// Extend only the requested exit report. A missing gauge differs from a
/// measured zero. Preserve the flat JSON sentinel and the text block delimiters.
fn render_stats(
    ctx: &VmContext,
    snap: &super::ProfileSnapshot,
    roots_pinned: u64,
    json: bool,
) -> String {
    use std::fmt::Write;

    let [remembered, mark, satb] = ctx.heap().worklist_usage();
    #[cfg(feature = "interp")]
    let counts = {
        let tasks = &ctx.core().exec().task_runtime;
        [
            tasks.tasks.diagnostic_len(),
            tasks.scopes.diagnostic_len(),
            tasks.cancel_nodes.diagnostic_len(),
            tasks.wait_slots.diagnostic_len(),
        ]
        .map(|n| n.map(|v| v as u64))
    };
    #[cfg(not(feature = "interp"))]
    let counts = [None; 4];
    let [records, scopes, nodes, slots] = counts;
    let fields = [
        ("roots_pinned", Some(roots_pinned)),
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
        ("metadata_bytes", None),
        ("jit_code_page_bytes", None),
        ("process_rss_bytes", None),
    ];

    let mut out = if json {
        snap.to_json()
    } else {
        snap.to_string()
    };
    let end = if json { "}" } else { "---" };
    if !out.ends_with(end) {
        return out;
    }
    out.truncate(out.len() - end.len());
    for (name, value) in fields {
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

#[cfg(all(test, z42_test_facade))]
#[path = "exit_report_tests.rs"]
mod tests;
