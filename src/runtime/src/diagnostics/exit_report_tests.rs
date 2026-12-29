use super::{capture_stats, render_stats, VmContext};

fn snapshot(ctx: &VmContext) -> serde_json::Value {
    let h = ctx.heap().stats();
    let line = render_stats(&capture_stats(ctx), true);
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
    let text = render_stats(&capture_stats(&ctx), false);
    #[cfg(feature = "interp")]
    assert!(text.contains("\ncancel_nodes: 0\n"));
    assert!(text.ends_with("process_rss_bytes: unavailable\n---"));
}

#[test]
fn exit_formats_share_the_same_ordered_gauges_after_vm_drop() {
    let stats = capture_stats(&VmContext::new());
    let json = render_stats(&stats, true);
    let text = render_stats(&stats, false);
    let fields: serde_json::Value = serde_json::from_str(&json).unwrap();
    let mut expected_json = stats.profile.to_json();
    assert_eq!(expected_json.pop(), Some('}'));
    let mut expected_text = stats.profile.to_string();
    assert!(expected_text.ends_with("---"));
    expected_text.truncate(expected_text.len() - 3);
    for name in [
        "roots_pinned", "gc_remembered_entries", "gc_remembered_capacity_bytes",
        "gc_mark_entries", "gc_mark_capacity_bytes", "gc_satb_entries",
        "gc_satb_capacity_bytes", "task_records", "task_scopes", "cancel_nodes",
        "wait_slots", "registered_type_ids",
        "type_lookup_entries", "type_lookup_capacity",
        "fn_lookup_entries", "fn_lookup_capacity",
        "subclass_entries", "subclass_capacity",
        "inst_isa_entries", "inst_isa_capacity",
        "array_elem_entries", "array_elem_capacity",
        "type_param_elem_entries", "type_param_elem_capacity",
        "elem_mode_entries", "elem_mode_capacity",
        "metadata_bytes", "jit_code_page_bytes",
        "process_rss_bytes",
    ] {
        let value = fields.get(name).unwrap();
        assert!(value.is_u64() || value.is_null());
        expected_json.push_str(&format!(",\"{name}\":{value}"));
        let display = if value.is_null() { "unavailable".to_owned() } else { value.to_string() };
        expected_text.push_str(&format!("{name}: {display}\n"));
    }
    assert_eq!(json, expected_json + "}");
    assert_eq!(text, expected_text + "---");
}

#[cfg(feature = "interp")]
#[test]
fn exit_memory_tracks_retirement_and_reports_busy_shard_as_missing() {
    let ctx = VmContext::new();
    let rt = &ctx.core().exec().task_runtime;
    let ids: Vec<_> = (0..1024).map(|_| rt.new_cancel_node(0)).collect();
    assert_eq!(snapshot(&ctx)["cancel_nodes"], ids.len());
    let keep = ids[0];
    rt.cancellation().export_token(keep);
    for id in ids {
        rt.cancellation().release_owner(id);
    }
    assert_eq!(snapshot(&ctx)["cancel_nodes"], 1);
    let busy = rt.cancellation().with_exports(keep, |_| capture_stats(&ctx))
        .unwrap();
    // The shard is available again. Both formats must use the missing sample
    // captured under contention, even after a successful fresh sample.
    assert_eq!(snapshot(&ctx)["cancel_nodes"], 1);
    assert!(render_stats(&busy, true).contains("\"cancel_nodes\":null,"));
    assert!(render_stats(&busy, false).contains("\ncancel_nodes: unavailable\n"));
    assert_eq!(snapshot(&VmContext::new())["cancel_nodes"], 0);
}

#[test]
fn exit_query_cache_usage_is_local_and_does_not_populate_empty_tables() {
    let ctx = VmContext::new();
    let queries = ctx.type_queries();
    for id in 0..32 {
        queries.cached_inst_isa(2, id, 5, || Some(true));
    }
    queries.cached_subclass(1, 7, || Some(false));
    let raw = crate::object::ElemType::intern("Test.ExitReport.Class").as_raw() as usize;
    queries.cached_elem_mode(raw, || {
        Some(crate::metadata::CachedElemMode::Kind(crate::object::ElemKind::Ref))
    });
    let report = snapshot(&ctx);
    assert_eq!(report["inst_isa_entries"], 32);
    assert!(report["inst_isa_capacity"].as_u64().unwrap() >= 32);
    assert_eq!(report["subclass_entries"], 1);
    assert_eq!(report["array_elem_capacity"], 0);
    assert_eq!(report["elem_mode_entries"], 1);
    assert!(report["elem_mode_capacity"].as_u64().unwrap() >= 1);
    let other = snapshot(&VmContext::new());
    assert_eq!(other["inst_isa_entries"], 0);
    assert_eq!(other["elem_mode_entries"], 0);
    assert_eq!(other["elem_mode_capacity"], 0);
    assert_eq!(snapshot(&ctx)["inst_isa_entries"], 32);
}
