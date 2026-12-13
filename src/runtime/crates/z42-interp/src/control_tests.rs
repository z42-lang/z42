use super::{decode_exit, BlockExit};
use z42_zpkg::ir::{BranchTargets, Terminator};

fn conditional() -> Terminator {
    Terminator::BrCond { cond: 3, true_label: "yes".into(), false_label: "no".into() }
}

#[test]
fn indexed_edges_do_not_resolve_labels() {
    let targets = [BranchTargets::Br(0), BranchTargets::BrCond(8, 2)];
    let jump = Terminator::Br { label: "unused".into() };
    assert_eq!(decode_exit::<()>(&jump, &targets, 0, |_| panic!(), |_| panic!()), Ok(BlockExit::Branch(0)));
    for (test, expected) in [(true, 8), (false, 2)] {
        let exit = decode_exit::<()>(&conditional(), &targets, 1, |reg| {
            assert_eq!(reg, 3);
            Ok(test)
        }, |_| panic!());
        assert_eq!(exit, Ok(BlockExit::Branch(expected)));
    }
}

#[test]
fn fallback_only_resolves_the_selected_label_after_reading_condition() {
    let term = conditional();
    let mismatch = [BranchTargets::Br(1)];
    let exit = decode_exit(&term, &mismatch, 0, |_| Ok(false), |label| {
        assert_eq!(label, "no");
        Err("missing label")
    });
    assert_eq!(exit, Err("missing label"));
    assert_eq!(decode_exit(&term, &[], 0, |_| Err("bad condition"), |_| panic!()), Err("bad condition"));
}

#[test]
fn returns_and_throws_preserve_registers_without_touching_branches() {
    for (term, expected) in [
        (Terminator::Ret { reg: None }, BlockExit::Return(None)),
        (Terminator::Ret { reg: Some(0) }, BlockExit::Return(Some(0))),
        (Terminator::Throw { reg: 7 }, BlockExit::Throw(7)),
    ] {
        assert_eq!(decode_exit::<()>(&term, &[], 0, |_| panic!(), |_| panic!()), Ok(expected));
    }
}
