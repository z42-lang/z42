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

#[test]
fn after_entry_mutation_excludes_block0_writes_but_keeps_block0_load_local_addr() {
    let insns = [
        // block 0: initializes r0 (local array) and takes address of r1
        IrInsn::Copy { dst: 0, src: 4 },
        IrInsn::LoadLocalAddr { dst: 5, slot: 1 },
        // block 1 (loop): writes r2
        IrInsn::Copy { dst: 2, src: 0 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 1,
            terminator: IrTerm::Br { target: 1 },
        },
    ];
    let in_loop = loop_blocks(&blocks);
    assert!(can_hoist_after_entry(&blocks, &in_loop, &[]));

    let after_b0 = collect_mutated_regs_after_entry(&blocks, &insns, &[]);
    assert!(
        !after_b0.contains(&0),
        "reg initialized only in block 0 is invariant across blocks[1..]"
    );
    assert!(
        after_b0.contains(&1),
        "LoadLocalAddr in block 0 may still be mutated through ref inside the loop"
    );
    assert!(
        after_b0.contains(&2),
        "reg written in block 1 must remain mutated"
    );

    // An exception handler covering block 0 can bypass the end of block 0.
    let ex = [IrException {
        try_start_block: 0,
        try_end_block: 1,
        catch_block: 1,
        catch_reg: 6,
        catch_type: AbiStr::EMPTY,
        catch_key_ptr: core::ptr::null(),
    }];
    assert!(
        !can_hoist_after_entry(&blocks, &in_loop, &ex),
        "block 0 covered by try handler must not hoist at block 0 end"
    );
}


