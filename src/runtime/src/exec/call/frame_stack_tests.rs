use super::*;
use crate::exec::call::frames::VmFrame;
use crate::vm::VmContext;

fn frame() -> VmFrame {
    VmFrame::new(std::ptr::null(), std::ptr::null())
}

#[test]
fn push_pop_publish_depth_and_owner() {
    let s = FrameStack::default();
    assert_eq!(s.depth(), 0);
    assert!(!s.owned_by_current_thread(), "an empty stack has no owner");
    s.push(frame());
    s.push(frame());
    assert_eq!((s.depth(), s.published_depth()), (2, 2));
    assert!(s.owned_by_current_thread());
    s.set_top_pc(7);
    s.with_frames(|f| {
        assert_eq!(f[1].pc.get(), 7, "set_top_pc stamps the top frame");
        assert_eq!(f[0].pc.get(), crate::exec::call::frames::PC_UNSET);
    });
    assert!(s.pop().is_some());
    assert!(s.pop().is_some());
    assert!(s.pop().is_none());
    assert_eq!((s.depth(), s.published_depth()), (0, 0));
}

#[test]
fn regs_at_copies_the_frame_register_pointer() {
    let regs: Vec<crate::object::Value> = Vec::new();
    let s = FrameStack::default();
    s.push(VmFrame::new(std::ptr::null(), &regs));
    assert_eq!(s.regs_at(0), Some(&regs as *const _));
    assert_eq!(s.regs_at(1), None);
    s.pop();
}

#[test]
fn another_thread_sees_depth_but_not_ownership() {
    let s = FrameStack::default();
    s.push(frame());
    std::thread::scope(|sc| {
        sc.spawn(|| {
            assert_eq!(s.published_depth(), 1);
            assert!(!s.owned_by_current_thread());
        });
    });
    s.pop();
}

#[test]
fn a_new_activation_chain_takes_ownership() {
    // A context emptied by one thread may be driven by another next (host invoke).
    let s = FrameStack::default();
    std::thread::scope(|sc| {
        sc.spawn(|| {
            s.push(frame());
            s.pop();
        });
    });
    s.push(frame());
    assert!(s.owned_by_current_thread());
    s.pop();
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "inside a NativeParkGuard region")]
fn push_inside_a_native_park_panics_in_debug() {
    let ctx = VmContext::new();
    let _park = crate::threads::safepoint::NativeParkGuard::enter(&ctx);
    crate::exec::push_frame(&ctx, frame());
}

#[cfg(debug_assertions)]
#[test]
fn scanning_a_running_thread_outside_a_pause_panics_in_debug() {
    let ctx = VmContext::new();
    crate::exec::push_frame(&ctx, frame());
    let ctx_ref: &VmContext = &ctx;
    let r = std::thread::scope(|sc| {
        sc.spawn(|| {
            // SAFETY: deliberately violates the contract; the debug assertion
            // fires before any frame is read.
            unsafe { ctx_ref.exec().scan_frames_parked(ctx_ref.core().threads().collector_is_active(), |f| f.len()) }
        })
        .join()
    });
    assert!(r.is_err(), "non-owner scan outside a GC pause must trip the assertion");
    ctx.exec().pop_frame();
}

#[test]
fn owner_scan_is_allowed() {
    let ctx = VmContext::new();
    crate::exec::push_frame(&ctx, frame());
    // SAFETY: owner thread.
    assert_eq!(unsafe { ctx.exec().scan_frames_parked(ctx.core().threads().collector_is_active(), |f| f.len()) }, 1);
    ctx.exec().pop_frame();
}

#[test]
fn arena_seq_and_bases_roundtrip_and_restore() {
    let s = FrameStack::default();
    assert!(s.push(frame()), "first push is bottom frame");
    s.record_stack_arena_bases(3, 5);
    s.record_struct_arena_base(7);
    s.record_transient_arena_base(11);

    assert!(!s.push(frame()), "second push is nested frame");
    s.with_frames(|frames| {
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].arena_seq, 0);
        assert_eq!(frames[1].arena_seq, 3);
        assert_eq!(frames[1].stack_obj_base, 3);
        assert_eq!(frames[1].stack_arr_base, 5);
        assert_eq!(frames[1].struct_base, 7);
        assert_eq!(frames[1].transient_base, 11);
    });

    // Simulate inner frame allocating on struct arena and then restoring on pop.
    s.record_struct_arena_base(19);
    let popped = s.pop().expect("inner frame");
    let h = unsafe { &*s.head.get() };
    assert_ne!(h.arena_seq, popped.arena_seq, "arena_seq must flag dirty inner frame");
    s.restore_arena_state(
        popped.stack_obj_base,
        popped.stack_arr_base,
        popped.struct_base,
        popped.transient_base,
        popped.arena_seq,
    );
    let h = unsafe { &*s.head.get() };
    assert_eq!(h.arena_seq, 3);
    assert_eq!(h.struct_base, 7);
    assert!(s.pop().is_some());
    assert_eq!(s.depth(), 0);
}

#[test]
fn grow_beyond_initial_capacity_preserves_frames_and_depth() {
    let s = FrameStack::default();
    let count = INITIAL_FRAME_CAP * 2 + 17;
    for i in 0..count {
        s.push(frame());
        s.set_top_pc(i as u32);
    }
    assert_eq!((s.depth(), s.published_depth()), (count, count));
    s.with_frames(|frames| {
        assert_eq!(frames.len(), count);
        for (i, f) in frames.iter().enumerate() {
            assert_eq!(f.pc.get(), i as u32);
        }
    });
    for _ in 0..count {
        assert!(s.pop().is_some());
    }
    assert_eq!((s.depth(), s.published_depth()), (0, 0));
}

