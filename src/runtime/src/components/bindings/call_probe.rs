//! Test-only counts on the calling thread. A register slot is a Value,
//! not the size of the payload reachable through it.
use std::cell::Cell;

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct Counts {
    frames: usize,
    copied_slots: usize,
    register_slots: usize,
    field_hits: usize,
    pic_hits: usize,
    slow_lookups: usize,
}

thread_local! {
    static COUNTS: Cell<Option<Counts>> = const { Cell::new(None) };
}

fn count(update: impl FnOnce(&mut Counts)) {
    COUNTS.with(|cell| {
        if let Some(mut counts) = cell.get() {
            update(&mut counts);
            cell.set(Some(counts));
        }
    });
}

pub(super) fn frame(copied: usize, slots: usize) {
    count(|c| {
        c.frames += 1;
        c.copied_slots += copied;
        c.register_slots += slots;
    });
}

pub(super) fn field_hit() { count(|c| c.field_hits += 1); }
pub(super) fn pic_hit() { count(|c| c.pic_hits += 1); }
pub(super) fn slow_lookup() { count(|c| c.slow_lookups += 1); }

pub(crate) fn measure(run: impl FnOnce()) -> Counts {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { COUNTS.set(None); }
    }
    assert!(COUNTS.get().is_none());
    let _reset = Reset;
    COUNTS.set(Some(Counts::default()));
    run();
    COUNTS.get().unwrap()
}

#[test]
fn counts_successful_frame_copies_including_receiver() {
    use super::frame::Frame;
    use crate::{object::Value, vm::VmContext};
    let ctx = VmContext::new();
    let args = [Value::I64(1); 4];
    let counts = measure(|| {
        let _ = Frame::new(ctx.exec(), &[], 2);
        let _ = Frame::new_from_regs(ctx.exec(), &args, &[0, 1, 2, 3], 1).unwrap();
        let _ = Frame::new_from_receiver_regs(ctx.exec(), &Value::Null, &args, &[2], 3).unwrap();
        assert!(Frame::new_from_regs(ctx.exec(), &args, &[4], 2).is_err());
    });
    assert_eq!(counts, Counts { frames: 3, copied_slots: 6, register_slots: 9, ..Counts::default() });
    assert_eq!(measure(|| {}), Counts::default());
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_call_frames() {
    use super::frame::Frame;
    use crate::{object::Value, vm::VmContext};
    let ctx = VmContext::new();
    let args = [Value::I64(1); 32];
    let indices: Vec<_> = (0..32).rev().collect();
    for count in [0, 4, 16, 32] {
        let start = std::time::Instant::now();
        for _ in 0..200_000 {
            let frame = Frame::new_from_regs(ctx.exec(), &args, &indices[..count], 32).unwrap();
            ctx.exec().recycle_registers(std::hint::black_box(frame.regs));
        }
        println!("frame {count} {:?}", start.elapsed());
    }
}
