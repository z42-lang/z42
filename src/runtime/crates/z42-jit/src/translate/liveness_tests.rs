use super::PromotedLiveness;
use z42_rs::engine::ir::{AbiStr, AbiU32Span, IrBlock, IrCallSite, IrException, IrInsn, IrStrIntrinsic, IrTerm};

fn dummy_call_site() -> IrCallSite {
    IrCallSite {
        func: AbiStr::EMPTY,
        args: AbiU32Span::EMPTY,
        mta: z42_rs::engine::ir::AbiOpaqueSpan::EMPTY,
        token_ptr: core::ptr::null(),
        method_id: u32::MAX,
        linear_offset: 0,
        has_forwarded_mta: 0,
        str_intrinsic: IrStrIntrinsic::None,
        guarded_exclude: 0,
        _pad: [0; 5],
        direct_reader: z42_rs::engine::ir::IrDirectFieldReader::NONE,
    }
}

#[test]
fn dead_single_block_temp_excluded_from_live_after_call() {
    // block 0: r0 = 1 (dead temp); r1 = 2 (live across call); r2 = call(); r3 = r1 + 1; ret r3
    let insns = [
        IrInsn::ConstI64 { dst: 0, val: 1 },
        IrInsn::ConstI64 { dst: 1, val: 2 },
        IrInsn::Call { dst: 2, site: 0 },
        IrInsn::Add { dst: 3, a: 1, b: 2 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 4,
        terminator: IrTerm::RetVal { reg: 3 },
    }];
    let call_sites = [dummy_call_site()];
    let promoted = [true, true, true, true];
    let live = PromotedLiveness::compute(&promoted, &blocks, &insns, &[], &call_sites, &[], &[]);
    let mut bits = Vec::new();
    live.live_after(0, 2, &blocks, &insns, &[], &call_sites, &[], &[], &promoted, &mut bits);
    assert_eq!(bits.len(), 1);
    assert_eq!(bits[0] & (1 << 0), 0, "dead temp r0 must not be live after call");
    assert_ne!(bits[0] & (1 << 1), 0, "r1 read after call must be live");
    assert_ne!(bits[0] & (1 << 2), 0, "r2 (call dst) read by Add must be live");
    assert_eq!(bits[0] & (1 << 3), 0, "r3 defined after call must not be live before def");
}

#[test]
fn catch_handler_live_reg_preserved_across_call_in_try_block() {
    // block 0 (try): r0 = 1; r1 = call(); r0 = 2; br block 2
    // block 1 (catch): ret r0
    // block 2 (exit): ret r1
    let insns = [
        IrInsn::ConstI64 { dst: 0, val: 1 },
        IrInsn::Call { dst: 1, site: 0 },
        IrInsn::ConstI64 { dst: 0, val: 2 },
    ];
    let blocks = [
        IrBlock { insns_start: 0, insns_len: 3, terminator: IrTerm::Br { target: 2 } },
        IrBlock { insns_start: 3, insns_len: 0, terminator: IrTerm::RetVal { reg: 0 } },
        IrBlock { insns_start: 3, insns_len: 0, terminator: IrTerm::RetVal { reg: 1 } },
    ];
    let exceptions = [IrException {
        try_start_block: 0,
        try_end_block: 1,
        catch_block: 1,
        catch_reg: 2,
        catch_type: AbiStr::EMPTY,
        catch_key_ptr: core::ptr::null(),
    }];
    let call_sites = [dummy_call_site()];
    let promoted = [true, true, false];
    let live = PromotedLiveness::compute(&promoted, &blocks, &insns, &exceptions, &call_sites, &[], &[]);
    let mut bits = Vec::new();
    live.live_after(0, 1, &blocks, &insns, &exceptions, &call_sites, &[], &[], &promoted, &mut bits);
    assert_ne!(bits[0] & (1 << 0), 0, "r0 live in catch block must stay live even if redefined later in try block");
    assert_ne!(bits[0] & (1 << 1), 0, "r1 live in exit block must be live");
}
