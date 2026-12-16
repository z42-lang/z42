//! Unit tests for the safepoint sampling profiler (`profiler::cpu`).

use super::*;
use std::sync::atomic::AtomicU64;

fn temp_path(tag: &str) -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    std::env::temp_dir()
        .join(format!("z42_sampler_{tag}_{pid}_{n}"))
        .to_string_lossy()
        .into_owned()
}

#[test]
fn folded_aggregates_and_counts() {
    let s = Sampler::for_test(false);
    let hot = ["Main", "foo", "bar"];
    let warm = ["Main", "foo"];
    s.record_at(&hot, 0);
    s.record_at(&hot, 1);
    s.record_at(&hot, 2);
    s.record_at(&warm, 3);
    assert_eq!(s.sample_count(), 4, "total samples = sum of counts");

    let path = temp_path("folded");
    s.flush_folded(&path).unwrap();
    let body = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines[0], "Main;foo;bar 3", "hottest first, `;`-joined, count suffix");
    assert_eq!(lines[1], "Main;foo 1");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn empty_stack_produces_no_row() {
    let s = Sampler::for_test(false);
    s.record_at(&[], 0);
    assert_eq!(s.sample_count(), 0);
    let path = temp_path("empty");
    s.flush_folded(&path).unwrap();
    let body = std::fs::read_to_string(&path).unwrap();
    assert!(body.is_empty(), "no samples → empty folded file, got {body:?}");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn pending_flag_is_one_shot_per_tick() {
    let s = Sampler::for_test(false);
    assert!(!s.take_pending(), "no sample until timer flags one");
    s.force_pending();
    assert!(s.take_pending(), "flagged tick triggers once");
    assert!(!s.take_pending(), "pending flag is one-shot per tick");
}

#[test]
fn disabled_sampler_takes_no_clock() {
    let s = Sampler::disabled();
    assert!(!s.enabled());
    assert!(s.start.is_none(), "disabled sampler must not call Instant::now()");
    assert!(Sampler::for_test(false).start.is_some());
}

#[test]
fn trace_off_records_no_timeline() {
    let s = Sampler::for_test(false);
    s.record_at(&["Main", "foo"], 10);
    let path = temp_path("trace_off");
    s.flush_trace(&path).unwrap();
    let body = std::fs::read_to_string(&path).unwrap();
    assert!(body.contains("\"traceEvents\":[]"), "no timeline when trace off: {body}");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn trace_emits_perfetto_json_with_interned_frames() {
    let s = Sampler::for_test(true);
    s.record_at(&["Main", "foo", "bar"], 100);
    s.record_at(&["Main", "foo", "baz"], 200);
    let path = temp_path("trace_on");
    s.flush_trace(&path).unwrap();
    let body = std::fs::read_to_string(&path).unwrap();

    assert!(body.starts_with("{\"traceEvents\":["), "trace head: {body}");
    assert!(body.contains("\"stackFrames\":{"), "has stackFrames dict");
    assert_eq!(body.matches("\"ph\":\"P\"").count(), 2, "one P event per sample");
    assert!(body.contains("\"ts\":100"));
    assert!(body.contains("\"ts\":200"));
    assert!(body.contains("\"name\":\"Main\""));
    assert!(body.contains("\"name\":\"bar\""));
    assert!(body.contains("\"name\":\"baz\""));
    assert!(body.contains("\"parent\":"), "child frames carry parent links");
    assert!(body.ends_with("}}"), "closes traceEvents+stackFrames object");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn interned_frame_tree_shares_prefixes() {
    let mut d = SamplerData::default();
    let leaf1 = intern_stack(&mut d, &["Main", "foo", "bar"]);
    let leaf2 = intern_stack(&mut d, &["Main", "foo", "baz"]);
    let leaf3 = intern_stack(&mut d, &["Main", "foo", "bar"]);
    assert_ne!(leaf1, leaf2, "bar and baz are distinct leaves");
    assert_eq!(leaf1, leaf3, "identical stack reuses the same leaf id");
    assert_eq!(d.frames.len(), 4, "shared Main;foo prefix interned once");
}

#[test]
fn json_escape_handles_specials() {
    assert_eq!(json_escape("plain"), "plain");
    assert_eq!(json_escape("a\"b"), "a\\\"b");
    assert_eq!(json_escape("a\\b"), "a\\\\b");
    assert_eq!(json_escape("List$1.Add"), "List$1.Add");
}

#[test]
fn sampler_drop_wakes_and_joins_promptly() {
    let s = Sampler::start(1, false); // 1s interval
    let start = std::time::Instant::now();
    drop(s);
    assert!(
        start.elapsed() < std::time::Duration::from_millis(400),
        "dropping a 1Hz Sampler must wake and join immediately, not sleep a full 1s interval"
    );
}
