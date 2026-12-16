use super::*;
use crate::object::{PinSourceKind, PinnedViewData, RefKind};

fn stack_ref(slot: u32) -> TransientPayload {
    TransientPayload::Ref(RefKind::Stack { frame_idx: 0, slot })
}

#[test]
fn alloc_then_with_reads_back() {
    let mut a = TransientArena::default();
    let idx = a.alloc(7, stack_ref(3));
    let got = a
        .with(idx, 7, |p| match p {
            TransientPayload::Ref(RefKind::Stack { slot, .. }) => *slot,
            _ => u32::MAX,
        })
        .unwrap();
    assert_eq!(got, 3);
    assert_eq!(a.allocs, 1);
}

#[test]
fn stale_frame_id_errors() {
    let mut a = TransientArena::default();
    let idx = a.alloc(1, stack_ref(0));
    // Same idx, wrong frame_id → staleness guard fires (no silent UB).
    assert!(a.with(idx, 2, |_| ()).is_err());
    assert!(a.ref_kind(idx, 2).is_err());
}

#[test]
fn out_of_range_idx_errors() {
    let a = TransientArena::default();
    assert!(a.with(99, 1, |_| ()).is_err());
}

#[test]
fn truncate_is_lifo_and_reused_slot_guards_by_frame_id() {
    let mut a = TransientArena::default();
    let base = a.base();
    let _i0 = a.alloc(10, stack_ref(0));
    let _i1 = a.alloc(10, stack_ref(1));
    assert_eq!(a.base(), base + 2);
    a.truncate(base);
    assert_eq!(a.base(), base);
    // Slot 0 reused by a *different* frame → old handle (frame_id=10) is stale.
    let reused = a.alloc(11, stack_ref(9));
    assert_eq!(reused, 0);
    assert!(a.with(0, 10, |_| ()).is_err()); // old frame_id rejected
    assert!(a.with(0, 11, |_| ()).is_ok()); // new frame_id accepted
}

#[test]
fn ref_kind_clone_releases_borrow() {
    let mut a = TransientArena::default();
    let idx = a.alloc(5, TransientPayload::Ref(RefKind::Stack { frame_idx: 4, slot: 2 }));
    let k = a.ref_kind(idx, 5).unwrap();
    match k {
        RefKind::Stack { frame_idx, slot } => {
            assert_eq!((frame_idx, slot), (4, 2));
        }
        _ => panic!("wrong kind"),
    }
}

#[test]
fn scan_roots_visits_pin_view_owner_and_skips_stack_ref() {
    let mut a = TransientArena::default();
    a.alloc(1, stack_ref(0));
    a.alloc(
        1,
        TransientPayload::PinView {
            data: PinnedViewData { ptr: 0xdead, len: 4, kind: PinSourceKind::Str },
            owner: Value::I64(42),
            cleanup: None,
        },
    );
    let mut visited = Vec::new();
    a.scan_roots(&mut |v| visited.push(*v));
    assert_eq!(visited, vec![Value::I64(42)]);
}

#[test]
fn pin_view_cleanup_runs_on_truncate_unless_released() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    let hits = Arc::new(AtomicUsize::new(0));
    let mut a = TransientArena::default();
    let base = a.base();
    let h1 = Arc::clone(&hits);
    let idx_released = a.alloc(
        1,
        TransientPayload::PinView {
            data: PinnedViewData { ptr: 0x1000, len: 4, kind: PinSourceKind::ArrayU8 },
            owner: Value::Null,
            cleanup: Some(Box::new(move || { h1.fetch_add(1, Ordering::SeqCst); })),
        },
    );
    let h2 = Arc::clone(&hits);
    let _idx_unreleased = a.alloc(
        1,
        TransientPayload::PinView {
            data: PinnedViewData { ptr: 0x2000, len: 4, kind: PinSourceKind::ArrayU8 },
            owner: Value::Null,
            cleanup: Some(Box::new(move || { h2.fetch_add(10, Ordering::SeqCst); })),
        },
    );
    let pv = a.release_pinned_view(idx_released, 1).unwrap();
    assert_eq!(pv.ptr, 0x1000);
    for cleanup in a.truncate(base) {
        cleanup();
    }
    assert_eq!(hits.load(Ordering::SeqCst), 10);
}
