//! Tests for per-site token tables and dispatch cache publication.

use super::*;
use crate::metadata::dispatch::ic::*;

#[test]
fn resolved_tokens_default_is_empty() {
    let r = ResolvedTokens::default();
    assert!(r.method_tokens.is_empty());
    assert!(r.builtin_tokens.is_empty());
    assert!(r.obj_new.is_empty());
    assert!(r.vcall_ic.is_empty());
    assert!(r.field_ic.is_empty());
    assert!(r.static_field_tokens.is_empty());
    assert!(r.site_index.is_empty());
}

#[test]
fn vcall_ic_default_all_slots_unresolved() {
    let ic = VCallIc::default();
    use std::sync::atomic::Ordering;
    for entry in &ic.entries {
        // 空 entry = (UNRESOLVED, UNRESOLVED) 打包后的 u64（见 ic.rs `pack`）。
        assert_eq!(entry.packed.load(Ordering::Relaxed), u64::MAX);
    }
    assert_eq!(ic.round_robin.load(Ordering::Relaxed), 0);
}

#[test]
fn field_ic_default_all_slots_unresolved() {
    let ic = FieldIc::default();
    use std::sync::atomic::Ordering;
    for entry in &ic.entries {
        assert_eq!(entry.packed.load(Ordering::Relaxed), u64::MAX);
    }
    assert_eq!(ic.round_robin.load(Ordering::Relaxed), 0);
}

// ── PIC lookup + install (review.md C4 P2 + C5 P2) ─────────────────

/// A distinct primitive-cell locator per `n` (offset `n`, kind `TAG_I64`).
fn loc(n: u32) -> crate::object::FieldLoc {
    crate::object::FieldLoc { offset: n as u16, width: 8, kind: crate::object::TAG_I64 }
}

#[test]
fn field_ic_mono_hit() {
    let ic = FieldIc::default();
    field_ic_install(&ic, 1, loc(7));
    assert_eq!(field_ic_lookup(&ic, 1), Some(loc(7)));
}

#[test]
fn field_ic_poly_two_types_both_hit() {
    let ic = FieldIc::default();
    field_ic_install(&ic, 1, loc(7));
    field_ic_install(&ic, 2, loc(9));
    assert_eq!(field_ic_lookup(&ic, 1), Some(loc(7)));
    assert_eq!(field_ic_lookup(&ic, 2), Some(loc(9)));
}

#[test]
fn field_ic_poly_four_types_all_hit() {
    let ic = FieldIc::default();
    for t in 1..=4 { field_ic_install(&ic, t, loc(t * 10)); }
    for t in 1..=4 { assert_eq!(field_ic_lookup(&ic, t), Some(loc(t * 10))); }
}

#[test]
fn field_ic_megamorphic_evicts_via_round_robin() {
    let ic = FieldIc::default();
    for t in 1..=4 { field_ic_install(&ic, t, loc(t * 10)); }
    // 5th type triggers round-robin eviction (victim = slot 0).
    field_ic_install(&ic, 5, loc(50));
    assert_eq!(field_ic_lookup(&ic, 5), Some(loc(50)));
    // Three of the original four still present; one (slot 0) replaced.
    let remaining_hits: usize = (1..=4)
        .filter(|t| field_ic_lookup(&ic, *t).is_some())
        .count();
    assert_eq!(remaining_hits, 3, "round-robin victimizes exactly one slot");
}

/// The JIT's inline guard compares `entry & FIELD_IC_GUARD_MASK` against `tid << 32 | kind`: an
/// empty entry carries kind `KIND_NONE`, so even an `UNRESOLVED` receiver never matches it.
#[test]
fn field_ic_guard_word_matches_only_installed_pairs() {
    use crate::object::FieldLoc;
    use std::sync::atomic::Ordering;
    let want = |tid: u32, kind: u8| ((tid as u64) << 32) | kind as u64;
    let ic = FieldIc::default();
    let empty = ic.entries[0].packed.load(Ordering::Relaxed);
    assert_eq!((empty & FIELD_IC_GUARD_MASK) as u8, FieldLoc::KIND_NONE);
    for kind in [FieldLoc::KIND_REF, crate::object::TAG_I64, crate::object::TAG_BOOL] {
        assert_ne!(empty & FIELD_IC_GUARD_MASK, want(UNRESOLVED, kind));
    }
    let l = FieldLoc { offset: 0x1234, width: 4, kind: crate::object::TAG_I32 };
    field_ic_install(&ic, 42, l);
    let e = ic.entries[0].packed.load(Ordering::Relaxed);
    assert_eq!(e & FIELD_IC_GUARD_MASK, want(42, l.kind));
    assert_eq!((e >> FieldLoc::OFFSET_SHIFT) as u16, 0x1234, "the offset the guard extracts");
}

#[test]
fn field_ic_unresolved_recv_type_returns_none() {
    let ic = FieldIc::default();
    field_ic_install(&ic, 1, loc(7));
    assert_eq!(field_ic_lookup(&ic, UNRESOLVED), None);
}

#[test]
fn field_ic_install_unresolved_is_noop() {
    let ic = FieldIc::default();
    field_ic_install(&ic, UNRESOLVED, loc(7));
    // Should not poison the first slot — subsequent install must still hit it.
    field_ic_install(&ic, 1, loc(9));
    assert_eq!(field_ic_lookup(&ic, 1), Some(loc(9)));
}

#[test]
fn vcall_ic_mono_hit() {
    let ic = VCallIc::default();
    vcall_ic_install(&ic, 1, 100);
    assert_eq!(vcall_ic_lookup(&ic, 1), Some(100));
}

#[test]
fn vcall_ic_poly_four_types() {
    let ic = VCallIc::default();
    for t in 1..=4 { vcall_ic_install(&ic, t, t * 100); }
    for t in 1..=4 { assert_eq!(vcall_ic_lookup(&ic, t), Some(t * 100)); }
}

// ── cache-ctorless-objnew ────────────────────────────────────────────────
//
// The mark is a process-global counter, so these tests pass **synthetic**
// live values rather than reading it — otherwise a concurrently-running test
// that loads a package would bump it mid-assertion and make them flaky.

#[test]
fn ctorless_fresh_or_absent_slot_never_hits() {
    use std::sync::atomic::AtomicUsize;
    let slot = AtomicUsize::new(0); // 0 = never proved
    assert!(!ctorless_hit(Some(&slot), 0));
    assert!(!ctorless_hit(Some(&slot), 42));
    // Absent slot = function compiled without a resolved token table; the
    // caller must then always re-resolve.
    assert!(!ctorless_hit(None, 42));
}

#[test]
fn ctorless_hits_only_at_the_mark_it_was_proved_at() {
    use std::sync::atomic::AtomicUsize;
    let slot = AtomicUsize::new(0);
    ctorless_note(Some(&slot), 7);
    assert!(ctorless_hit(Some(&slot), 7), "reusable while nothing registered");
    // Any registration moves the mark — the cached negative must stop hitting,
    // because a function insert is exactly how an absent ctor can appear.
    assert!(!ctorless_hit(Some(&slot), 8));
}

#[test]
fn note_fn_registration_strictly_advances_the_mark() {
    // Holds even if other threads bump concurrently (monotonic counter).
    let before = fn_registration_mark();
    note_fn_registration();
    assert!(fn_registration_mark() > before);
}

#[test]
fn ic_reinstall_same_type_updates_slot_in_place() {
    let ic = FieldIc::default();
    field_ic_install(&ic, 1, loc(7));
    // Reinstall with the same type should not consume another slot.
    field_ic_install(&ic, 1, loc(99));
    assert_eq!(field_ic_lookup(&ic, 1), Some(loc(99)));
    // And the remaining 3 slots should still be UNRESOLVED.
    use std::sync::atomic::Ordering;
    for entry in &ic.entries[1..] {
        assert_eq!(entry.packed.load(Ordering::Relaxed), u64::MAX);
    }
}


// ── fix-field-ic-publication-race  ───────────────────────────────

/// (TypeId, 载荷) 必须**成对**发布：并发 install/lookup 期间，任何一次命中拿到的载荷
/// 都必须是该 TypeId 自己的那份，而不是别的 TypeId 的（或还没写入的 `UNRESOLVED`）。
///
/// 这条在修复前是会红的：entry 曾是两个独立 `Relaxed` 原子量，读者能看到
/// 「新 TypeId + 旧/未写入 slot」。压力式测试对内存序竞态**不保证**每次都抓到
/// （x86 上几乎抓不到），确定性的那道门是 `tests/ic_publication_loom.rs`。
#[test]
fn concurrent_install_never_publishes_a_mismatched_payload() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // 约定：type t 的载荷恒为 t * 1000 —— 于是「载荷 != tid * 1000」就是撕裂。
    let ic = Arc::new(FieldIc::default());
    let stop = Arc::new(AtomicBool::new(false));
    let mut writers = Vec::new();
    for t in 1..=8u32 {
        let (ic, stop) = (Arc::clone(&ic), Arc::clone(&stop));
        writers.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                field_ic_install(&ic, t, loc(t * 1000));
            }
        }));
    }
    let mut readers = Vec::new();
    for _ in 0..4 {
        let (ic, stop) = (Arc::clone(&ic), Arc::clone(&stop));
        readers.push(std::thread::spawn(move || {
            let mut torn = 0u64;
            while !stop.load(Ordering::Relaxed) {
                for t in 1..=8u32 {
                    if let Some(payload) = field_ic_lookup(&ic, t) {
                        if payload != loc(t * 1000) { torn += 1; }
                    }
                }
            }
            torn
        }));
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    stop.store(true, Ordering::Relaxed);
    for w in writers { w.join().unwrap(); }
    let torn: u64 = readers.into_iter().map(|r| r.join().unwrap()).sum();
    assert_eq!(torn, 0, "PIC 命中拿到了不属于该 TypeId 的载荷（(TypeId, 载荷) 被拆开发布）");
}

/// `vcall` 侧同款不变量。
#[test]
fn vcall_concurrent_install_never_publishes_a_mismatched_payload() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let ic = Arc::new(VCallIc::default());
    let stop = Arc::new(AtomicBool::new(false));
    let mut hs = Vec::new();
    for t in 1..=8u32 {
        let (ic, stop) = (Arc::clone(&ic), Arc::clone(&stop));
        hs.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) { vcall_ic_install(&ic, t, t * 1000); }
            0u64
        }));
    }
    for _ in 0..4 {
        let (ic, stop) = (Arc::clone(&ic), Arc::clone(&stop));
        hs.push(std::thread::spawn(move || {
            let mut torn = 0u64;
            while !stop.load(Ordering::Relaxed) {
                for t in 1..=8u32 {
                    if let Some(p) = vcall_ic_lookup(&ic, t) {
                        if p != t * 1000 { torn += 1; }
                    }
                }
            }
            torn
        }));
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    stop.store(true, Ordering::Relaxed);
    let torn: u64 = hs.into_iter().map(|h| h.join().unwrap()).sum();
    assert_eq!(torn, 0, "VCallIc 命中拿到了不属于该 TypeId 的 fn_idx");
}

#[test]
fn flat_site_at_handles_multi_block_empty_blocks_and_oob() {
    let tokens = ResolvedTokens {
        block_offsets: Box::from([0, 2, 2, 5]),
        site_index: Box::from([10, UNRESOLVED, 20, 21, 22, 30]),
        ..Default::default()
    };
    assert_eq!(tokens.site_at(0, 0), Some(10));
    assert_eq!(tokens.site_at(0, 1), Some(UNRESOLVED));
    assert_eq!(tokens.site_at(0, 2), None);
    // Block 1 is empty (start == end == 2).
    assert_eq!(tokens.site_at(1, 0), None);
    assert_eq!(tokens.site_at(2, 0), Some(20));
    assert_eq!(tokens.site_at(2, 2), Some(22));
    assert_eq!(tokens.site_at(2, 3), None);
    assert_eq!(tokens.site_at(3, 0), Some(30));
    assert_eq!(tokens.site_at(3, 1), None);
    assert_eq!(tokens.site_at(4, 0), None);
}
