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

#[test]
fn collect_mutated_regs_includes_load_local_addr_and_catch_reg() {
    let insns = [
        IrInsn::ConstI32 { dst: 2, val: 1 },
        IrInsn::LoadLocalAddr { dst: 3, slot: 0 },
    ];
    let exceptions = [IrException {
        try_start_block: 0,
        try_end_block: 1,
        catch_block: 1,
        catch_reg: 5,
        catch_type: AbiStr::EMPTY,
        catch_key_ptr: core::ptr::null(),
    }];
    let mutated = collect_mutated_regs(&insns, &exceptions);
    assert!(mutated.contains(&0), "LoadLocalAddr target slot must be treated as mutated");
    assert!(mutated.contains(&2), "direct written_reg must be treated as mutated");
    assert!(mutated.contains(&3), "LoadLocalAddr dst must be treated as mutated");
    assert!(mutated.contains(&5), "catch_reg must be treated as mutated");
    assert!(!mutated.contains(&1), "unwritten unaddressed param stays invariant");
}

