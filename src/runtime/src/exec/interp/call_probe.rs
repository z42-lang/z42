//! Test-only counts on the calling thread. A register slot is a Value,
//! not the size of the payload reachable through it.
use std::cell::Cell;
use crate::host::{ExecMode, LoadOptions, LoadedProgram};

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
struct Counts {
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

fn measure(run: impl FnOnce()) -> Counts {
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
        let _ = Frame::new(&ctx, &[], 2);
        let _ = Frame::new_from_regs(&ctx, &args, &[0, 1, 2, 3], 1).unwrap();
        let _ = Frame::new_from_receiver_regs(&ctx, &Value::Null, &args, &[2], 3).unwrap();
        assert!(Frame::new_from_regs(&ctx, &args, &[4], 2).is_err());
    });
    assert_eq!(counts, Counts { frames: 3, copied_slots: 6, register_slots: 9, ..Counts::default() });
    assert_eq!(measure(|| {}), Counts::default());
}

// Place the compiled scenario beside its dependency packages, then run
// CALL_PROBE_FILE=... CALL_PROBE_ENTRY=... cargo test -p z42 --lib profile_interp_calls -- --ignored --nocapture
#[test]
#[ignore = "requires a compiled interpreter scenario and entry name"]
fn profile_interp_calls() {
    let path = std::env::var("CALL_PROBE_FILE").unwrap();
    let entry = std::env::var("CALL_PROBE_ENTRY").unwrap();
    let options = LoadOptions { mode: ExecMode::Interp, ..Default::default() };
    let search = crate::vm::resolve_package_search(
        &path, std::path::Path::new(&path).parent(), &*options.vfs, crate::config::runtime_config(),
    );
    let program = LoadedProgram::load_file_with_package_search(&path, search, None, options).unwrap();
    let counts = measure(|| program.run_entry(Some(&entry)).unwrap());
    println!("{entry} {counts:?}");
}
