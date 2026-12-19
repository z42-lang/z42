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

#[test]
fn loop_hoist_plan_finds_inner_loop_preheader_and_respects_osr_and_multi_entry() {
    // Nested loop CFG:
    //   b0 (entry) -> b1 (outer header / inner preheader)
    //   b1 -> b2 (inner loop body, backedge b2 -> b2, exit -> b3)
    //   b3 (outer latch) -> b1 or b4 (exit)
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 0,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 0,
            insns_len: 0,
            terminator: IrTerm::Br { target: 2 },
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
            terminator: IrTerm::BrCond {
                cond: 1,
                true_target: 1,
                false_target: 4,
            },
        },
        IrBlock {
            insns_start: 0,
            insns_len: 0,
            terminator: IrTerm::RetVoid,
        },
    ];

    // Normal mode with can_hoist_b0 = true:
    //   - outer loop (header=1, pre=0) is skipped because b0 already handles global hoists
    //   - inner loop (header=2, pre=1) IS planned at preheader b1 with mask [F, F, T, F, F]
    let plan = LoopHoistPlan::compute(&blocks, &[], super::super::EntryMode::Normal, true);
    assert!(!plan.is_preheader[0]);
    assert_eq!(plan.b0_loops.len(), 1);
    assert_eq!(plan.b0_loops[0].0, 1);
    assert_eq!(plan.b0_loops[0].1, vec![false, true, true, true, false]);
    assert!(plan.is_preheader[1]);
    assert_eq!(plan.by_preheader[1].len(), 1);
    assert_eq!(plan.by_preheader[1][0].0, 2);
    assert_eq!(plan.by_preheader[1][0].1, vec![false, false, true, false, false]);

    // OSR entering at outer header b1: inner loop (pre=1) is dominated by osr_h=1 and
    // does not contain b1, so inner preheader b1 is STILL safe!
    let osr_outer = LoopHoistPlan::compute(&blocks, &[], super::super::EntryMode::Osr(1), true);
    assert!(osr_outer.is_preheader[1]);

    // OSR entering directly at inner header b2: b2 is inside inner loop mask -> must NOT hoist at b1.
    let osr_inner = LoopHoistPlan::compute(&blocks, &[], super::super::EntryMode::Osr(2), true);
    assert!(!osr_inner.is_preheader[1]);

    // Exception handlers disable preheader hoisting conservatively.
    let ex = [IrException {
        try_start_block: 0,
        try_end_block: 4,
        catch_block: 4,
        catch_reg: 2,
        catch_type: AbiStr::EMPTY,
        catch_key_ptr: core::ptr::null(),
    }];
    let with_ex = LoopHoistPlan::compute(&blocks, &ex, super::super::EntryMode::Normal, true);
    assert!(with_ex.is_preheader.iter().all(|&p| !p));
}

#[test]
fn collect_inline_packed_modes_requires_vcall_and_single_mode() {
    use z42_rs::engine::layout::PackedArrayMode;

    // r0=idx(I32), r1=arr_i32(Ref), r2=arr_mixed(Ref), r3=val_i32(I32), r4=val_i64(I64),
    // r5=vcall_dst(Bool)
    let rt = [
        IrType::I32,
        IrType::Ref,
        IrType::Ref,
        IrType::I32,
        IrType::I64,
        IrType::Bool,
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 0,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 0,
            insns_len: 4,
            terminator: IrTerm::Br { target: 1 },
        },
    ];
    let in_loop = [false, true];
    let written = HashSet::new();
    let already = HashMap::new();

    // Call-free loop -> empty.
    let insns_no_call = [
        IrInsn::ArrayGet { dst: 3, arr: 1, idx: 0, erased: 0 },
        IrInsn::ArrayGet { dst: 3, arr: 2, idx: 0, erased: 0 },
        IrInsn::ArrayGet { dst: 4, arr: 2, idx: 0, erased: 0 },
        IrInsn::ConstI32 { dst: 3, val: 0 },
    ];
    assert!(
        collect_inline_packed_modes(&rt, &blocks, &in_loop, &insns_no_call, &written, &already)
            .is_empty()
    );

    // Direct-call-only loop -> empty.
    let insns_direct_call = [
        IrInsn::ArrayGet { dst: 3, arr: 1, idx: 0, erased: 0 },
        IrInsn::Call { dst: 5, site: 0 },
        IrInsn::ConstI32 { dst: 3, val: 0 },
        IrInsn::ConstI32 { dst: 3, val: 1 },
    ];
    assert!(
        collect_inline_packed_modes(&rt, &blocks, &in_loop, &insns_direct_call, &written, &already)
            .is_empty()
    );

    // VCall loop: r1 has consistent I32 mode -> selected; r2 mixes I32 and I64 -> excluded.
    let insns_vcall = [
        IrInsn::ArrayGet { dst: 3, arr: 1, idx: 0, erased: 0 },
        IrInsn::ArrayGet { dst: 3, arr: 2, idx: 0, erased: 0 },
        IrInsn::ArrayGet { dst: 4, arr: 2, idx: 0, erased: 0 },
        IrInsn::VCall { dst: 5, obj: 1, site: 0 },
    ];
    let modes = collect_inline_packed_modes(&rt, &blocks, &in_loop, &insns_vcall, &written, &already);
    assert_eq!(modes.len(), 1);
    assert_eq!(modes.get(&1), Some(&PackedArrayMode::I32));
    assert!(!modes.contains_key(&2));

    // Mutated array in loop -> excluded.
    let mut written_r1 = HashSet::new();
    written_r1.insert(1);
    assert!(
        collect_inline_packed_modes(&rt, &blocks, &in_loop, &insns_vcall, &written_r1, &already)
            .is_empty()
    );
}




