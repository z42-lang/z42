use super::*;

#[test]
fn loop_blocks_marks_back_edge_range() {
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 0,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 0,
            insns_len: 0,
            terminator: IrTerm::BrCond {
                cond: 0,
                true_target: 2,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 0,
            insns_len: 0,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 0,
            insns_len: 0,
            terminator: IrTerm::RetVoid,
        },
    ];
    assert_eq!(loop_blocks(&blocks), vec![false, true, true, false]);
}
