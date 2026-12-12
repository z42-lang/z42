use super::{render_stats, VmContext};
use crate::diagnostics::{capture_counters, ProfileSnapshot};

fn snapshot(ctx: &VmContext) -> serde_json::Value {
    let (counters, h) = capture_counters(ctx);
    let snap = ProfileSnapshot::new(
        counters,
        h.allocations,
        h.minor_collections,
        h.major_collections,
        h.reclaimed_bytes,
    )
    .with_heap_footprint(&h);
    let line = render_stats(ctx, &snap, h.roots_pinned, true);
    assert_eq!(line.lines().count(), 1);
    assert!(line.starts_with("{\"z42vm_counters\":1,"));
    let report: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(report["used_bytes"], h.used_bytes);
    assert_eq!(report["roots_pinned"], h.roots_pinned);
    report
}

#[test]
fn exit_memory_distinguishes_unavailable_from_zero() {
    let ctx = VmContext::new();
    let report = snapshot(&ctx);
    for key in ["process_rss_bytes", "metadata_bytes", "jit_code_page_bytes"] {
        assert_eq!(report.get(key), Some(&serde_json::Value::Null));
    }
    #[cfg(feature = "interp")]
    assert_eq!(report["cancel_nodes"], 0);
    #[cfg(not(feature = "interp"))]
    for key in ["task_records", "task_scopes", "cancel_nodes", "wait_slots"] {
        assert_eq!(report.get(key), Some(&serde_json::Value::Null));
    }
    assert_eq!(report["registered_type_ids"], ctx.types().len());
    assert_eq!(report["gc_remembered_entries"], 0);
    assert!(report["gc_mark_capacity_bytes"].is_u64());
    assert!(report["gc_satb_capacity_bytes"].is_u64());
    let snap = ProfileSnapshot::new(Default::default(), 0, 0, 0, 0);
    let text = render_stats(&ctx, &snap, 0, false);
    #[cfg(feature = "interp")]
    assert!(text.contains("\ncancel_nodes: 0\n"));
    assert!(text.ends_with("process_rss_bytes: unavailable\n---"));
}

#[cfg(feature = "interp")]
#[test]
fn exit_memory_tracks_retirement_and_reports_busy_shard_as_missing() {
    let ctx = VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let ids: Vec<_> = (0..1024).map(|_| rt.new_cancel_node(0)).collect();
    assert_eq!(snapshot(&ctx)["cancel_nodes"], ids.len());
    let keep = ids[0];
    rt.export_cancel_token(keep);
    for id in ids {
        rt.release_cancel_owner(id);
    }
    assert_eq!(snapshot(&ctx)["cancel_nodes"], 1);
    rt.cancel_nodes
        .with(keep, |_| {
            assert_eq!(rt.cancel_nodes.diagnostic_len(), None);
        })
        .unwrap();
    assert_eq!(snapshot(&VmContext::new())["cancel_nodes"], 0);
}
