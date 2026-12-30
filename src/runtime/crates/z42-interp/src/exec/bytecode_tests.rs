use super::*;
use z42_rs::engine::ir::{IrBlock, IrFunction, IrInsn, IrTerm, IrType};

#[test]
fn frequent_reads_and_writes_cannot_wrap_back_to_single_use() {
    let mut insns = vec![IrInsn::ConstI64 { dst: 1, val: 7 }];
    insns.extend((0..257).map(|_| IrInsn::Add { dst: 2, a: 0, b: 1 }));
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let types = [IrType::I64; 3];
    let ir = make_ir(&blocks, &insns, &types, 3, 1);
    let counts = analysis::IrAnalysis::build(&ir, &blocks, &insns).unwrap();
    assert_eq!(counts.defs[1], 1);
    assert!(counts.uses[1] > 1);
    assert!(counts.defs[2] > 1);
    assert_eq!(counts.uses[2], 1);
}

#[test]
fn relocation_checks_both_narrow_edges_but_keeps_wide_targets() {
    let limit = u32::from(u16::MAX);
    let fused = BcOp::CmpSetJumpI64 {
        op_flags: 0, dst: 0, a: 1, b: 2, yes_pc: 0, no_pc: 1,
    };
    for starts in [[limit + 1, 0], [0, limit + 1]] {
        assert!(relocation::relocate(&mut [fused], &starts).is_none());
    }
    let mut ops = [fused, BcOp::Jump { target_pc: 2 }];
    relocation::relocate(&mut ops, &[0, limit, limit + 1]).unwrap();
    assert!(matches!(ops[0], BcOp::CmpSetJumpI64 { yes_pc: 0, no_pc: u16::MAX, .. }));
    assert!(matches!(ops[1], BcOp::Jump { target_pc } if target_pc == limit + 1));
}

fn make_ir<'a>(
    blocks: &'a [IrBlock],
    insns: &'a [IrInsn],
    types: &'a [IrType],
    max_reg: u32,
    param_count: u32,
) -> IrFunction {
    IrFunction {
        blocks_ptr: blocks.as_ptr(),
        blocks_len: blocks.len(),
        insns_ptr: insns.as_ptr(),
        insns_len: insns.len(),
        reg_types_ptr: types.as_ptr(),
        reg_types_len: types.len(),
        max_reg,
        param_count,
        ..IrFunction::EMPTY
    }
}

#[test]
#[cfg(feature = "opcode-profile")]
fn program_storage_counts_owned_slices_per_preparation() {
    let mut storage = profile::ProgramStorage::default();
    let mut output = Vec::new();
    storage.report(&mut output).unwrap();
    assert!(output.is_empty());

    let blocks = [IrBlock { insns_start: 0, insns_len: 0, terminator: IrTerm::RetVoid }];
    let ir = make_ir(&blocks, &[], &[], 0, 0);
    let mut program = Program::prepare(&ir, &[None]).unwrap();
    storage.prepare(&program);
    program.vcall_leaf_pics = Box::new([VCallLeafPic::new(VCALL_ARG_INELIGIBLE)]);
    storage.prepare(&program);
    storage.report(&mut output).unwrap();

    let headers = 2 * size_of::<Program>();
    let code = 2 * size_of::<BcOp>();
    let pics = size_of::<VCallLeafPic>();
    let total = headers + code + pics + 16;
    assert_eq!(String::from_utf8(output).unwrap(), format!(
        "program-storage programs=2 bytes={total} headers={headers} starts=8 code={code} locs=8 \
         call_plans=0 call_fasts=0 vcall_leaf_pics={pics} obj_new_fasts=0\n"
    ));
}

#[test]
fn flow_counts_parallel_and_unreachable_edges_before_skipping_arms() {
    let block = |terminator| IrBlock { insns_start: 0, insns_len: 0, terminator };
    let blocks = [
        block(IrTerm::BrCond { cond: 0, true_target: 1, false_target: 1 }),
        block(IrTerm::Br { target: 2 }),
        block(IrTerm::Br { target: 3 }),
        block(IrTerm::RetVoid),
        block(IrTerm::Br { target: 2 }),
    ];
    let types = [IrType::Bool];
    let ir = make_ir(&blocks, &[], &types, 1, 1);
    let analysis = analysis::IrAnalysis::build(&ir, &blocks, &[]).unwrap();
    let flow = flow::BlockFlow::build(&ir, &blocks, &[], &analysis);
    assert!(!flow.single_incoming_edge(1));
    assert!(!flow.single_incoming_edge(2));
    assert!(flow.single_incoming_edge(3));
    assert_eq!(flow.dominators()[4], dom::UNREACHABLE_DOM);
}

#[test]
fn for_loop_elides_dead_cmp_write_single_use_consts_and_fallthrough_jump() {
    // Classic 4-block array sum CFG:
    //   b0 (entry): total=0, i=0, br b1
    //   b1 (cond):  len=ArrayLen(arr), cmp=(i<len), br_cond cmp -> b2, b4
    //   b2 (body):  elem=ArrayGet(arr,i), total=total+elem, br b3
    //   b3 (incr):  one=1, i=i+one, br b1
    //   b4 (exit):  ret total
    let insns = [
        IrInsn::ConstI32 { dst: 1, val: 0 },
        IrInsn::ConstI32 { dst: 2, val: 0 },
        IrInsn::ArrayLen { dst: 3, arr: 0 },
        IrInsn::Lt { dst: 4, a: 2, b: 3 },
        IrInsn::ArrayGet {
            dst: 5,
            arr: 0,
            idx: 2,
            erased: 0,
        },
        IrInsn::Add { dst: 1, a: 1, b: 5 },
        IrInsn::ConstI32 { dst: 6, val: 1 },
        IrInsn::Add { dst: 2, a: 2, b: 6 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 2,
                false_target: 4,
            },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 2,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 6,
            insns_len: 2,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 8,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 1 },
        },
    ];
    let types = [
        IrType::Ref,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::I32,
    ];
    let ir = make_ir(&blocks, &insns, &types, 7, 1);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    // b0: 2 ConstI64 (fallthrough Br to b1 elided)
    // b1: ArrayLen + CmpJumpI64 (dead %4 write elided)
    // b2: ArrayGetI32AddI64 (dead %5 fused with Add, fallthrough Br to b3 elided)
    // b3: AddImmBackedge (single-use ConstI32 %6=1 elided)
    // b4: RetVal
    assert_eq!(prog.code.len(), 7);
    assert!(matches!(prog.code[2], BcOp::ArrayLen { dst: 3, arr: 0 }));
    assert!(matches!(prog.code[3], BcOp::CmpJumpI64 { a: 2, b: 3, .. }));
    assert!(matches!(
        prog.code[4],
        BcOp::ArrayGetI32AddI64 {
            wrap_i32: true,
            dst: 1,
            acc: 1,
            arr: 0,
            idx: 2
        }
    ));
    assert!(matches!(
        prog.code[5],
        BcOp::AddImmBackedge {
            dst: 2,
            src: 2,
            imm: 1,
            target_pc: 2,
            ..
        }
    ));
    assert!(matches!(prog.code[6], BcOp::RetVal { reg: 1 }));
}

#[test]
fn live_comparison_register_keeps_cmp_set_jump() {
    let insns = [IrInsn::Lt { dst: 2, a: 0, b: 1 }];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 2 },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 0 },
        },
    ];
    let types = [IrType::I64, IrType::I64, IrType::Bool];
    let ir = make_ir(&blocks, &insns, &types, 3, 2);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    // Because block 1 returns `%2`, `uses[2] == 2` so `CmpSetJumpI64` must preserve `%2`.
    assert!(matches!(
        prog.code[0],
        BcOp::CmpSetJumpI64 {
            dst: 2,
            a: 0,
            b: 1,
            yes_pc: 1,
            no_pc: 2,
            ..
        }
    ));
}

#[test]
fn power_of_two_signed_division_matches_wrapping_div_everywhere() {
    let insns = [
        IrInsn::ConstI32 { dst: 1, val: 2 },
        IrInsn::Div { dst: 2, a: 0, b: 1 },
        IrInsn::ConstI64 { dst: 3, val: 8 },
        IrInsn::Div { dst: 4, a: 0, b: 3 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 4,
        terminator: IrTerm::RetVal { reg: 4 },
    }];
    let types = [IrType::I64; 5];
    let ir = make_ir(&blocks, &insns, &types, 5, 1);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert_eq!(prog.code.len(), 3);
    assert!(matches!(
        prog.code[0],
        BcOp::DivPow2I64 {
            shift: 1,
            wrap_i32: false,
            dst: 2,
            src: 0
        }
    ));
    assert!(matches!(
        prog.code[1],
        BcOp::DivPow2I64 {
            shift: 3,
            wrap_i32: false,
            dst: 4,
            src: 0
        }
    ));

    // Exhaustively verify signed bias-shift formula on boundary integers including i64::MIN.
    for shift in [1u8, 2, 3, 7, 15, 31, 62] {
        let divisor = 1_i64 << shift;
        for x in [
            i64::MIN,
            i64::MIN + 1,
            i64::MIN + divisor,
            -divisor - 1,
            -divisor,
            -divisor + 1,
            -3,
            -2,
            -1,
            0,
            1,
            2,
            3,
            divisor - 1,
            divisor,
            divisor + 1,
            i64::MAX - 1,
            i64::MAX,
        ] {
            let bias = (((x >> 63) as u64) >> (64 - shift)) as i64;
            let fast = x.wrapping_add(bias) >> shift;
            assert_eq!(fast, x.wrapping_div(divisor), "x={x}, shift={shift}");
        }
    }
}

#[test]
fn absorbed_constant_at_slot_zero_keeps_the_next_op() {
    let insns = [
        IrInsn::ConstI64 { dst: 1, val: 7 },
        IrInsn::Add { dst: 2, a: 0, b: 1 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let types = [IrType::I64; 3];
    let ir = make_ir(&blocks, &insns, &types, 3, 1);
    let prog = Program::prepare(&ir, &[None]).expect("valid constant fold");

    assert!(matches!(prog.code[0], BcOp::AddImm { dst: 2, src: 0, imm: 7, .. }));
}

#[test]
fn unsigned_division_does_not_use_signed_div_pow2() {
    let insns = [
        IrInsn::ConstI64 { dst: 1, val: 2 },
        IrInsn::Div { dst: 2, a: 0, b: 1 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let types = [IrType::U64, IrType::I64, IrType::U64];
    let ir = make_ir(&blocks, &insns, &types, 3, 1);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert!(matches!(prog.code[0], BcOp::ConstI64 { dst: 1, val: 2 }));
    assert!(matches!(
        prog.code[1],
        BcOp::BinI64 {
            kind: BinKind::DivU,
            wrap_i32: false,
            dst: 2,
            a: 0,
            b: 1
        }
    ));
}

#[test]
fn static_wrap_i32_flags_match_dst_reg_types() {
    let insns = [
        IrInsn::ConstI32 { dst: 2, val: 5 },
        IrInsn::Add { dst: 3, a: 0, b: 1 },
        IrInsn::Add { dst: 4, a: 0, b: 2 },
        IrInsn::Sub { dst: 5, a: 0, b: 2 },
        IrInsn::Add { dst: 6, a: 1, b: 2 },
        IrInsn::Sub { dst: 7, a: 1, b: 2 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 6,
        terminator: IrTerm::RetVal { reg: 7 },
    }];
    let types = [
        IrType::I32,
        IrType::I64,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::I64,
        IrType::I64,
    ];
    let ir = make_ir(&blocks, &insns, &types, 8, 2);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert!(matches!(prog.code[0], BcOp::ConstI64 { dst: 2, val: 5 }));
    assert!(matches!(
        prog.code[1],
        BcOp::AddI64 {
            wrap_i32: true,
            dst: 3,
            ..
        }
    ));
    assert!(matches!(
        prog.code[2],
        BcOp::AddImm {
            add_flags,
            dst: 4,
            ..
        } if (add_flags & ADD_FLAG_WRAP_I32) != 0
    ));
    assert!(matches!(
        prog.code[3],
        BcOp::SubImm {
            sub_flags,
            dst: 5,
            ..
        } if (sub_flags & SUB_FLAG_WRAP_I32) != 0
    ));
    assert!(matches!(
        prog.code[4],
        BcOp::AddImm {
            add_flags,
            dst: 6,
            ..
        } if (add_flags & ADD_FLAG_WRAP_I32) == 0
    ));
    assert!(matches!(
        prog.code[5],
        BcOp::SubImm {
            sub_flags,
            dst: 7,
            ..
        } if (sub_flags & SUB_FLAG_WRAP_I32) == 0
    ));
}

#[test]
fn rejects_out_of_bounds_registers_and_unresolved_targets() {
    let bad_reg_insns = [IrInsn::Copy { dst: 0, src: 8 }];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 1,
        terminator: IrTerm::RetVal { reg: 0 },
    }];
    let ir = make_ir(&blocks, &bad_reg_insns, &[IrType::I32; 8], 8, 1);
    let tails = crate::fusion::plan_tails_slice(&blocks, &bad_reg_insns, &[], true);
    assert!(Program::prepare(&ir, &tails).is_none());

    let unresolved_blocks = [IrBlock {
        insns_start: 0,
        insns_len: 0,
        terminator: IrTerm::Br { target: u32::MAX },
    }];
    let ir2 = make_ir(&unresolved_blocks, &[], &[], 1, 0);
    assert!(Program::prepare(&ir2, &[None]).is_none());
}

#[test]
fn empty_blocks_preserve_strictly_increasing_starts() {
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
            terminator: IrTerm::RetVoid,
        },
    ];
    let ir = make_ir(&blocks, &[], &[], 1, 0);
    let prog = Program::prepare(&ir, &[None, None, None]).expect("valid empty blocks");
    assert_eq!(&*prog.starts, &[0, 1, 2]);
}

#[test]
fn live_comparison_with_single_use_const_keeps_const_materialized() {
    // Regression test for `bool hasOverloads = all.Length > 1; if (hasOverloads) ...; return f(hasOverloads)`:
    // `%1` is a single-use constant `1`, but `%2` (`dst` of `Gt`) is read in block 1 too (`!dst_dead`),
    // so `CmpSetJumpI64` reads `regs[1]` and MUST NOT elide `ConstI64 { dst: 1, val: 1 }`.
    let insns = [
        IrInsn::ConstI32 { dst: 1, val: 1 },
        IrInsn::Gt { dst: 2, a: 0, b: 1 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 2 },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 0 },
        },
    ];
    let types = [IrType::I32, IrType::I32, IrType::Bool];
    let ir = make_ir(&blocks, &insns, &types, 3, 1);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert!(matches!(prog.code[0], BcOp::ConstI64 { dst: 1, val: 1 }));
    assert!(matches!(
        prog.code[1],
        BcOp::CmpSetJumpI64 {
            dst: 2,
            a: 0,
            b: 1,
            yes_pc: 2,
            no_pc: 3,
            ..
        }
    ));
}

#[test]
fn two_single_use_consts_in_binary_op_keep_unabsorbed_operand_materialized() {
    // Both `%1` and `%2` are single-def, single-use constants feeding `Add { dst: 3, a: 1, b: 2 }`.
    // Only `%2` is absorbed as `imm: 20`; `%1` MUST remain materialized as `ConstI64 { dst: 1, val: 10 }`.
    let insns = [
        IrInsn::ConstI32 { dst: 1, val: 10 },
        IrInsn::ConstI32 { dst: 2, val: 20 },
        IrInsn::Add { dst: 3, a: 1, b: 2 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 3,
        terminator: IrTerm::RetVal { reg: 3 },
    }];
    let types = [IrType::I32, IrType::I32, IrType::I32, IrType::I32];
    let ir = make_ir(&blocks, &insns, &types, 4, 1);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert_eq!(prog.code.len(), 3);
    assert!(matches!(prog.code[0], BcOp::ConstI64 { dst: 1, val: 10 }));
    assert!(matches!(
        prog.code[1],
        BcOp::AddImm {
            dst: 3,
            src: 1,
            imm: 20,
            ..
        }
    ));
    assert!(matches!(prog.code[2], BcOp::RetVal { reg: 3 }));
}

#[test]
fn call_plans_slot_table_matches_call_sites() {
    use z42_rs::engine::ir::{IrCallSite, IrDirectFieldReader, IrStrIntrinsic};
    use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiU32Span};

    let empty_site = IrCallSite {
        func: AbiStr::EMPTY,
        args: AbiU32Span {
            ptr: core::ptr::null(),
            len: 0,
        },
        mta: AbiOpaqueSpan::EMPTY,
        has_forwarded_mta: 0,
        str_intrinsic: IrStrIntrinsic::None,
        _pad: [0; 6],
        method_id: u32::MAX,
        token_ptr: core::ptr::null(),
        linear_offset: 0,
        direct_reader: IrDirectFieldReader {
            entry: core::ptr::null(),
            ambiguous: core::ptr::null(),
            ready: core::ptr::null(),
            epoch: core::ptr::null(),
        },
    };
    let sites = [empty_site, empty_site];
    let insns = [
        IrInsn::Call { dst: 1, site: 0 },
        IrInsn::Call { dst: 2, site: 1 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let types = [IrType::I32, IrType::I32, IrType::I32];
    let mut ir = make_ir(&blocks, &insns, &types, 3, 1);
    ir.call_sites_ptr = sites.as_ptr();
    ir.call_sites_len = sites.len();
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert_eq!(prog.call_plans.len(), 2);
    assert!(matches!(
        prog.code.as_ref(),
        [
            BcOp::Call { site: 0, .. },
            BcOp::CallRet {
                dst: 2,
                site: 1,
                ..
            }
        ]
    ));
    for slot in prog.call_plans.iter() {
        assert!(slot.load(Ordering::Relaxed).is_null());
    }
}

#[test]
fn vcall_leaf_emits_inline_pic_op_for_zero_and_one_arg_sites() {
    use core::sync::atomic::Ordering;
    use z42_rs::engine::ir::{AbiOpaqueSpan, AbiU32Span, IrStrIntrinsic, IrVCallSite};
    use z42_rs::engine::scalar::{VCALL_LEAF_PIC_EMPTY, VCALL_LEAF_PIC_SLOTS};
    use z42_abi::types::AbiStr;

    let arg_one: [u32; 1] = [1];
    let arg_two: [u32; 2] = [1, 2];
    let dummy_ic = 0u64;
    let ic_ptr = core::ptr::from_ref(&dummy_ic).cast::<core::ffi::c_void>();
    let sites = [
        IrVCallSite {
            method: AbiStr::EMPTY,
            args: AbiU32Span::EMPTY,
            mta: AbiOpaqueSpan::EMPTY,
            ic_ptr,
            field_reader_entry_ptr: core::ptr::null(),
            linear_offset: 0,
            str_intrinsic: IrStrIntrinsic::None,
            has_forwarded_mta: 0,
            _pad: [0; 2],
        },
        IrVCallSite {
            method: AbiStr::EMPTY,
            args: AbiU32Span {
                ptr: arg_one.as_ptr(),
                len: 1,
            },
            mta: AbiOpaqueSpan::EMPTY,
            ic_ptr,
            field_reader_entry_ptr: core::ptr::null(),
            linear_offset: 1,
            str_intrinsic: IrStrIntrinsic::None,
            has_forwarded_mta: 0,
            _pad: [0; 2],
        },
        IrVCallSite {
            method: AbiStr::EMPTY,
            args: AbiU32Span {
                ptr: arg_two.as_ptr(),
                len: 2,
            },
            mta: AbiOpaqueSpan::EMPTY,
            ic_ptr,
            field_reader_entry_ptr: core::ptr::null(),
            linear_offset: 2,
            str_intrinsic: IrStrIntrinsic::None,
            has_forwarded_mta: 0,
            _pad: [0; 2],
        },
    ];
    let insns = [
        IrInsn::VCall {
            dst: 2,
            obj: 0,
            site: 0,
        },
        IrInsn::VCall {
            dst: 3,
            obj: 0,
            site: 1,
        },
        IrInsn::VCall {
            dst: 4,
            obj: 0,
            site: 2,
        },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 3,
        terminator: IrTerm::RetVal { reg: 3 },
    }];
    let types = [
        IrType::Ref,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::I32,
    ];
    let mut ir = make_ir(&blocks, &insns, &types, 5, 2);
    ir.vcall_sites_ptr = sites.as_ptr();
    ir.vcall_sites_len = sites.len();

    let prog = Program::prepare(&ir, &[None]).expect("valid vcall program");
    assert_eq!(prog.vcall_leaf_pics.len(), 2);
    for pic in &prog.vcall_leaf_pics {
        assert_eq!(pic.slots.len(), VCALL_LEAF_PIC_SLOTS);
        for slot in &pic.slots {
            assert_eq!(slot.load(Ordering::Relaxed), VCALL_LEAF_PIC_EMPTY);
        }
    }
    assert_eq!(prog.vcall_leaf_pics[0].arg, VCALL_ARG_NONE);
    assert_eq!(prog.vcall_leaf_pics[1].arg, 1);
    // Register 1 is out of bounds at max_reg 1. Both trailing sites disappear.
    let only_nullary = prepare_helpers::prepare_vcall_pics(&sites, 1);
    assert_eq!(only_nullary.len(), 1);
    assert_eq!(only_nullary[0].arg, VCALL_ARG_NONE);
    assert!(prepare_helpers::prepare_vcall_pics(&sites[2..], 5).is_empty());
    assert!(prepare_helpers::prepare_vcall_pics(&sites[1..], 1).is_empty());
    let mut reordered = sites;
    reordered.swap(0, 2);
    let mixed = prepare_helpers::prepare_vcall_pics(&reordered, 5);
    assert_eq!(mixed.len(), 3);
    assert_eq!(mixed[0].arg, VCALL_ARG_INELIGIBLE);
    assert_eq!(mixed[1].arg, 1);
    assert_eq!(mixed[2].arg, VCALL_ARG_NONE);
    reordered.swap(0, 1);
    let gap = prepare_helpers::prepare_vcall_pics(&reordered, 5);
    assert_eq!(gap.len(), 3);
    assert_eq!(gap[0].arg, 1);
    assert_eq!(gap[1].arg, VCALL_ARG_INELIGIBLE);
    assert_eq!(gap[2].arg, VCALL_ARG_NONE);
    assert!(matches!(
        prog.code[0],
        BcOp::VCall {
            dst: 2,
            obj: 0,
            site: 0,
            ..
        }
    ));
    assert!(matches!(
        prog.code[1],
        BcOp::VCall {
            dst: 3,
            obj: 0,
            site: 1,
            ..
        }
    ));
    assert!(matches!(
        prog.code[2],
        BcOp::VCall {
            dst: 4,
            obj: 0,
            site: 2,
            ..
        }
    ));
}

#[test]
fn rotated_counted_loop_fuses_add_and_sub_into_add_imm_cmp_jump_i64() {
    // entry: r1 = 0; r2 = 1; c0 = (r1 < r0); br.cond c0, body, exit
    // body:  r1 = r1 + r2; c1 = (r1 < r0); br.cond c1, body, exit
    // exit:  ret r1
    let insns = [
        IrInsn::ConstI64 { dst: 1, val: 0 },
        IrInsn::ConstI64 { dst: 2, val: 1 },
        IrInsn::Lt { dst: 3, a: 1, b: 0 },
        IrInsn::Add { dst: 1, a: 1, b: 2 },
        IrInsn::Lt { dst: 4, a: 1, b: 0 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 3,
            terminator: IrTerm::BrCond {
                cond: 3,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 1 },
        },
    ];
    let types = [
        IrType::I32,  // r0 = bound
        IrType::I32,  // r1 = i
        IrType::I32,  // r2 = 1 (entry hoisted const)
        IrType::Bool, // r3 = c0
        IrType::Bool, // r4 = c1
    ];
    let ir = make_ir(&blocks, &insns, &types, 5, 1);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    let body_pc = prog.starts[1] as usize;
    assert!(matches!(
        prog.code[body_pc],
        BcOp::AddImmCmpJumpI64 {
            idx: 1,
            step: 1,
            bound: 0,
            ..
        }
    ));
    // Single fused op for the entire body block (starts[2] == starts[1] + 1).
    assert_eq!(prog.starts[2], prog.starts[1] + 1);

    for (update, expected) in [
        (IrInsn::Add { dst: 1, a: 2, b: 1 }, 1),
        (IrInsn::Sub { dst: 1, a: 1, b: 2 }, -1),
    ] {
        let mut body = insns;
        body[3] = update;
        let ir = make_ir(&blocks, &body, &types, 5, 1);
        let prog = Program::prepare(&ir, &tails).unwrap();
        let pc = prog.starts[1] as usize;
        assert!(matches!(prog.code[pc], BcOp::AddImmCmpJumpI64 { step, .. } if step == expected));
        assert_eq!(prog.locs[pc], (1, 0));
    }

    // The update qualifies structurally, but its step cannot fit the fused encoding.
    let mut wide = insns;
    wide[1] = IrInsn::ConstI64 { dst: 2, val: 32768 };
    let ir = make_ir(&blocks, &wide, &types, 5, 1);
    let prog = Program::prepare(&ir, &tails).unwrap();
    let pc = prog.starts[1] as usize;
    assert_eq!(prog.starts[2] as usize, pc + 2);
    assert_eq!(&prog.locs[pc..pc + 2], &[(1, 0), (1, 1)]);
    assert!(matches!(prog.code[pc + 1], BcOp::CmpJumpI64 { .. }));
}


#[test]
fn call_appends_slot_table_records_only_eligible_two_arg_sites() {
    use z42_rs::engine::ir::{IrCallSite, IrDirectFieldReader, IrStrIntrinsic};
    use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiU32Span};

    let two_args: [u32; 2] = [0, 1];
    let one_arg: [u32; 1] = [0];
    let three_args: [u32; 3] = [0, 1, 2];
    let empty_reader = IrDirectFieldReader {
        entry: core::ptr::null(),
        ambiguous: core::ptr::null(),
        ready: core::ptr::null(),
        epoch: core::ptr::null(),
    };
    let sites = [
        // site 0: eligible 2-arg call
        IrCallSite {
            func: AbiStr::EMPTY,
            args: AbiU32Span {
                ptr: two_args.as_ptr(),
                len: 2,
            },
            mta: AbiOpaqueSpan::EMPTY,
            has_forwarded_mta: 0,
            str_intrinsic: IrStrIntrinsic::None,
            _pad: [0; 6],
            method_id: u32::MAX,
            token_ptr: core::ptr::null(),
            linear_offset: 0,
            direct_reader: empty_reader,
        },
        // site 1: 1-arg call -> ineligible
        IrCallSite {
            func: AbiStr::EMPTY,
            args: AbiU32Span {
                ptr: one_arg.as_ptr(),
                len: 1,
            },
            mta: AbiOpaqueSpan::EMPTY,
            has_forwarded_mta: 0,
            str_intrinsic: IrStrIntrinsic::None,
            _pad: [0; 6],
            method_id: u32::MAX,
            token_ptr: core::ptr::null(),
            linear_offset: 0,
            direct_reader: empty_reader,
        },
        // site 2: 3-arg call -> ineligible
        IrCallSite {
            func: AbiStr::EMPTY,
            args: AbiU32Span {
                ptr: three_args.as_ptr(),
                len: 3,
            },
            mta: AbiOpaqueSpan::EMPTY,
            has_forwarded_mta: 0,
            str_intrinsic: IrStrIntrinsic::None,
            _pad: [0; 6],
            method_id: u32::MAX,
            token_ptr: core::ptr::null(),
            linear_offset: 0,
            direct_reader: empty_reader,
        },
        // site 3: 2-arg call with str_intrinsic -> ineligible
        IrCallSite {
            func: AbiStr::EMPTY,
            args: AbiU32Span {
                ptr: two_args.as_ptr(),
                len: 2,
            },
            mta: AbiOpaqueSpan::EMPTY,
            has_forwarded_mta: 0,
            str_intrinsic: IrStrIntrinsic::CharAt,
            _pad: [0; 6],
            method_id: u32::MAX,
            token_ptr: core::ptr::null(),
            linear_offset: 0,
            direct_reader: empty_reader,
        },
    ];
    let insns = [
        IrInsn::Call { dst: 2, site: 0 },
        IrInsn::Call { dst: 2, site: 1 },
        IrInsn::Call { dst: 2, site: 2 },
        IrInsn::Call { dst: 2, site: 3 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 4,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let types = [IrType::I32, IrType::I32, IrType::Void];
    let mut ir = make_ir(&blocks, &insns, &types, 3, 2);
    ir.call_sites_ptr = sites.as_ptr();
    ir.call_sites_len = sites.len();
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert_eq!(prog.call_fasts.len(), 4);
    let mut site = sites[0];
    assert_eq!(prepare_helpers::call_operands(&site, 1), None);
    site.has_forwarded_mta = 1;
    assert_eq!(prepare_helpers::call_operands(&site, 3), None);
    site.has_forwarded_mta = 0;
    site.args.ptr = core::ptr::null();
    assert_eq!(prepare_helpers::call_operands(&site, 3), None);

    let sentinel = u32::from(CALL_FAST_INELIGIBLE);
    let wide_arg = [0, sentinel];
    site.args.ptr = wide_arg.as_ptr();
    assert_eq!(prepare_helpers::call_operands(&site, sentinel + 1), Some((0, sentinel)));
    assert_eq!(prepare_helpers::packed_call_operands(&site, sentinel + 1), None);
    let wide_receiver = [sentinel, 0];
    site.args.ptr = wide_receiver.as_ptr();
    assert_eq!(prepare_helpers::call_operands(&site, sentinel + 1), None);
    for slot in &prog.call_fasts {
        assert!(slot.epoch_ptr.load(Ordering::Relaxed).is_null());
        assert!(slot.amb_ptr.load(Ordering::Relaxed).is_null());
        assert_eq!((slot.tail_flags, slot.tail_dst), (0, 0));
    }
    assert_eq!((prog.call_fasts[0].recv, prog.call_fasts[0].arg1), (0, 1));
    assert_eq!(prog.call_fasts[0].mono.load(Ordering::Relaxed), MONO_EMPTY);
    assert_eq!(prog.call_fasts[0].kind.load(Ordering::Relaxed), CALL_FAST_NONE);
    assert!(prog.call_fasts[0].ready_ptr.load(Ordering::Relaxed).is_null());
    for i in 1..4 {
        assert_eq!(prog.call_fasts[i].recv, CALL_FAST_INELIGIBLE);
        assert_eq!(prog.call_fasts[i].arg1, CALL_FAST_INELIGIBLE);
        assert_eq!(prog.call_fasts[i].mono.load(Ordering::Relaxed), MONO_EMPTY);
    }
}

#[test]
fn convert_lowers_to_convert_prim_for_numeric_targets() {
    let insns = [
        IrInsn::Convert {
            dst: 1,
            src: 0,
            to_tag: type_tag::I32,
        },
        IrInsn::Convert {
            dst: 2,
            src: 0,
            to_tag: type_tag::F64,
        },
        IrInsn::Convert {
            dst: 3,
            src: 0,
            to_tag: type_tag::STR,
        },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 3,
        terminator: IrTerm::RetVal { reg: 1 },
    }];
    let types = [IrType::Unknown, IrType::I32, IrType::F64, IrType::Str];
    let ir = make_ir(&blocks, &insns, &types, 4, 1);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert!(matches!(
        prog.code[0],
        BcOp::ConvertPrim {
            to_tag: type_tag::I32,
            dst: 1,
            src: 0
        }
    ));
    assert!(matches!(
        prog.code[1],
        BcOp::ConvertPrim {
            to_tag: type_tag::F64,
            dst: 2,
            src: 0
        }
    ));
    assert!(matches!(prog.code[2], BcOp::ExecIr { .. }));
}

#[test]
fn flat_ops_lower_const_str_and_static_set_within_16_bytes() {
    assert!(core::mem::size_of::<BcOp>() <= 16);
    let insns = [
        IrInsn::ConstStr { dst: 1, idx: 42 },
        IrInsn::StaticSet {
            val: 1,
            site: 0,
            cell_ptr: core::ptr::null(),
            epoch_ptr: core::ptr::null(),
        },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 1 },
    }];
    let types = [IrType::U64, IrType::Str];
    let aux = [z42_rs::engine::ir::IrAuxSite::StaticField {
        field: z42_abi::types::AbiStr::EMPTY,
        field_id: 0,
        token_ptr: core::ptr::null(),
    }];
    let mut ir = make_ir(&blocks, &insns, &types, 2, 1);
    ir.aux_sites_ptr = aux.as_ptr();
    ir.aux_sites_len = aux.len();
    let prog = Program::prepare(&ir, &[None]).expect("valid flat program");

    assert!(matches!(prog.code[0], BcOp::ConstStr { dst: 1, idx: 42 }));
    assert!(matches!(
        prog.code[1],
        BcOp::StaticSet {
            val: 1,
            abs_insn: 1
        }
    ));
}

#[test]
fn array_get_i32_fuses_with_cmp_jump_and_imm_and_flips_operand_order() {
    // b0: zero = 0; t0 = arr[i]; if (zero < t0) -> b1 else b2  => ArrayGetI32CmpImmJump(Gt, imm=0)
    // b1: t1 = arr[i]; if (t1 < key) -> b2 else b2              => ArrayGetI32CmpJump(Lt, other=key)
    // b2: ret i
    let insns = [
        IrInsn::ConstI32 { dst: 3, val: 0 },
        IrInsn::ArrayGet {
            dst: 4,
            arr: 0,
            idx: 1,
            erased: 0,
        },
        IrInsn::Lt { dst: 5, a: 3, b: 4 },
        IrInsn::ArrayGet {
            dst: 6,
            arr: 0,
            idx: 1,
            erased: 0,
        },
        IrInsn::Lt { dst: 7, a: 6, b: 2 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 3,
            terminator: IrTerm::BrCond {
                cond: 5,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 7,
                true_target: 2,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 1 },
        },
    ];
    let types = [
        IrType::Ref,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::Bool,
    ];
    let ir = make_ir(&blocks, &insns, &types, 8, 3);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    // ConstI32 %3=0 is single-use and absorbed into ArrayGetI32CmpImmJump.
    assert_eq!(prog.code.len(), 3);
    match prog.code[0] {
        BcOp::ArrayGetI32CmpImmJump {
            op_flags,
            arr: 0,
            idx: 1,
            imm: 0,
            yes_pc: 1,
            no_pc: 2,
        } => assert_eq!(decode_cmp_op(op_flags), CmpOp::Gt),
        other => panic!("expected flipped ArrayGetI32CmpImmJump(Gt, 0), got {other:?}"),
    }
    match prog.code[1] {
        BcOp::ArrayGetI32CmpJump {
            op_flags,
            arr: 0,
            idx: 1,
            other: 2,
            yes_pc: 2,
            no_pc: 2,
        } => assert_eq!(decode_cmp_op(op_flags), CmpOp::Lt),
        other => panic!("expected ArrayGetI32CmpJump(Lt, other=2), got {other:?}"),
    }
}

#[test]
fn array_get_i32_add_skips_fusion_when_loaded_temp_has_multiple_uses() {
    // t = arr[i]; s = s + t; ret t  -> t has 2 uses, must keep separate ArrayGetI32 + AddI64.
    let insns = [
        IrInsn::ArrayGet {
            dst: 3,
            arr: 0,
            idx: 1,
            erased: 0,
        },
        IrInsn::Add { dst: 2, a: 2, b: 3 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 3 },
    }];
    let types = [IrType::Ref, IrType::I32, IrType::I32, IrType::I32];
    let ir = make_ir(&blocks, &insns, &types, 4, 3);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert!(matches!(
        prog.code[0],
        BcOp::ArrayGetI32 {
            dst: 3,
            arr: 0,
            idx: 1
        }
    ));
    assert!(matches!(prog.code[1], BcOp::AddI64 { dst: 2, a: 2, b: 3, .. }));
}

#[test]
fn dominating_non_entry_const_folds_in_dominated_loop_but_not_sibling_branch() {
    // b0: cond = (r0 > r1); br_cond cond -> b1, b3
    // b1 (inner preheader): step = 1; br b2
    // b2 (inner loop): r0 = r0 - step; if (r0 > r1) -> b2 else b3  => AddImmCmpJumpI64(step=-1)
    // b3 (sibling / merge — NOT dominated by b1!): r1 = r1 + step; ret r1 => AddI64 (NOT AddImm!)
    let insns = [
        IrInsn::Gt { dst: 2, a: 0, b: 1 },
        IrInsn::ConstI32 { dst: 3, val: 1 },
        IrInsn::Sub { dst: 0, a: 0, b: 3 },
        IrInsn::Gt { dst: 4, a: 0, b: 1 },
        IrInsn::Add { dst: 1, a: 1, b: 3 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 1,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 1,
            terminator: IrTerm::Br { target: 2 },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 2,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 1,
            terminator: IrTerm::RetVal { reg: 1 },
        },
    ];
    let types = [
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::Bool,
    ];
    let ir = make_ir(&blocks, &insns, &types, 5, 2);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    let b2_start = prog.starts[2] as usize;
    let b3_start = prog.starts[3] as usize;
    assert!(matches!(
        prog.code[b2_start],
        BcOp::AddImmCmpJumpI64 {
            idx: 0,
            step: -1,
            bound: 1,
            ..
        }
    ));
    assert!(
        matches!(prog.code[b3_start], BcOp::AddI64 { dst: 1, a: 1, b: 3, .. }),
        "non-dominated sibling block must NOT fold b1's constant: {:?}",
        prog.code[b3_start]
    );
}

#[test]
fn call_convert_prim_fuses_eligible_two_arg_call_and_skips_multi_use() {
    use z42_rs::engine::ir::{IrCallSite, IrDirectFieldReader, IrStrIntrinsic};
    use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiU32Span};

    let args = [0u32, 1u32];
    let site = IrCallSite {
        func: AbiStr::EMPTY,
        args: AbiU32Span {
            ptr: args.as_ptr(),
            len: args.len(),
        },
        mta: AbiOpaqueSpan::EMPTY,
        token_ptr: std::ptr::null(),
        direct_reader: IrDirectFieldReader::NONE,
        method_id: 0,
        linear_offset: 0,
        has_forwarded_mta: 0,
        str_intrinsic: IrStrIntrinsic::None,
        _pad: [0; 6],
    };
    let sites = [site];
    let insns = [
        IrInsn::Call { dst: 2, site: 0 },
        IrInsn::Convert {
            dst: 3,
            src: 2,
            to_tag: type_tag::I32,
        },
    ];
    let types = [IrType::Ref, IrType::I32, IrType::Unknown, IrType::I32];

    // Single-use `r2` -> fused into `BcOp::CallConvertPrim`.
    let blocks_fused = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 3 },
    }];
    let ir_fused = IrFunction {
        call_sites_ptr: sites.as_ptr(),
        call_sites_len: sites.len(),
        ..make_ir(&blocks_fused, &insns, &types, 4, 2)
    };
    let tails_fused = crate::fusion::plan_tails_slice(&blocks_fused, &insns, &types, true);
    let prog_fused = Program::prepare(&ir_fused, &tails_fused).expect("valid flat program");
    assert!(
        matches!(
            prog_fused.code[0],
            BcOp::Call {
                dst: 2,
                site: 0,
                block: 0,
                ii: 0,
            }
        ),
        "expected fused BcOp::Call, got {:?}",
        prog_fused.code[0]
    );
    assert_eq!(prog_fused.call_fasts[0].convert_to_tag(), type_tag::I32);
    assert!(!prog_fused.call_fasts[0].has_add());
    assert_eq!(prog_fused.call_fasts[0].tail_dst, 3);
    assert!(matches!(prog_fused.code[1], BcOp::RetVal { reg: 3 }));

    // Multi-use `r2` (returned directly after Convert) -> must stay unfused `Call` + `ConvertPrim`.
    let blocks_unfused = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let ir_unfused = IrFunction {
        call_sites_ptr: sites.as_ptr(),
        call_sites_len: sites.len(),
        ..make_ir(&blocks_unfused, &insns, &types, 4, 2)
    };
    let tails_unfused = crate::fusion::plan_tails_slice(&blocks_unfused, &insns, &types, true);
    let prog_unfused = Program::prepare(&ir_unfused, &tails_unfused).expect("valid flat program");
    assert!(matches!(prog_unfused.code[0], BcOp::Call { dst: 2, site: 0, .. }));
    assert_eq!(prog_unfused.call_fasts[0].tail_flags, 0);
    assert!(matches!(
        prog_unfused.code[1],
        BcOp::ConvertPrim {
            dst: 3,
            src: 2,
            to_tag: type_tag::I32
        }
    ));
}

#[test]
fn call_index_add_fuses_direct_and_converted_patterns_and_skips_multi_use() {
    use z42_rs::engine::ir::{IrCallSite, IrDirectFieldReader, IrStrIntrinsic};
    use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiU32Span};

    let args = [0u32, 1u32];
    let site = IrCallSite {
        func: AbiStr::EMPTY,
        args: AbiU32Span {
            ptr: args.as_ptr(),
            len: args.len(),
        },
        mta: AbiOpaqueSpan::EMPTY,
        token_ptr: std::ptr::null(),
        direct_reader: IrDirectFieldReader::NONE,
        method_id: 0,
        linear_offset: 0,
        has_forwarded_mta: 0,
        str_intrinsic: IrStrIntrinsic::None,
        _pad: [0; 6],
    };
    let sites = [site];

    // Pattern B: `r3 = Call(site); r2 = Add(r2, r3)` with Unknown call_dst -> fused into CallFastSlot.
    let insns_direct = [
        IrInsn::Call { dst: 3, site: 0 },
        IrInsn::Add { dst: 2, a: 2, b: 3 },
    ];
    let blocks_direct = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let types_direct = [IrType::Ref, IrType::I32, IrType::I32, IrType::Unknown];
    let ir_direct = IrFunction {
        call_sites_ptr: sites.as_ptr(),
        call_sites_len: sites.len(),
        ..make_ir(&blocks_direct, &insns_direct, &types_direct, 4, 3)
    };
    let tails_direct = crate::fusion::plan_tails_slice(&blocks_direct, &insns_direct, &types_direct, true);
    let prog_direct = Program::prepare(&ir_direct, &tails_direct).expect("valid flat program");
    assert_eq!(prog_direct.code.len(), 2);
    assert!(matches!(prog_direct.code[0], BcOp::Call { dst: 2, site: 0, .. }));
    assert_eq!(prog_direct.call_fasts[0].convert_to_tag(), 0);
    assert!(prog_direct.call_fasts[0].has_add());
    assert_eq!(prog_direct.call_fasts[0].tail_dst, 2);
    assert!(matches!(prog_direct.code[1], BcOp::RetVal { reg: 2 }));

    // Pattern A+: `r3 = Call(site); r4 = Convert(r3, I32); r2 = Add(r4, r2)` -> triple-fused.
    let insns_conv = [
        IrInsn::Call { dst: 3, site: 0 },
        IrInsn::Convert {
            dst: 4,
            src: 3,
            to_tag: type_tag::I32,
        },
        IrInsn::Add { dst: 2, a: 4, b: 2 },
    ];
    let blocks_conv = [IrBlock {
        insns_start: 0,
        insns_len: 3,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let types_conv = [IrType::Ref, IrType::I32, IrType::I32, IrType::Unknown, IrType::I32];
    let ir_conv = IrFunction {
        call_sites_ptr: sites.as_ptr(),
        call_sites_len: sites.len(),
        ..make_ir(&blocks_conv, &insns_conv, &types_conv, 5, 3)
    };
    let tails_conv = crate::fusion::plan_tails_slice(&blocks_conv, &insns_conv, &types_conv, true);
    let prog_conv = Program::prepare(&ir_conv, &tails_conv).expect("valid flat program");
    assert_eq!(prog_conv.code.len(), 2);
    assert!(matches!(prog_conv.code[0], BcOp::Call { dst: 2, site: 0, .. }));
    assert_eq!(prog_conv.call_fasts[0].convert_to_tag(), type_tag::I32);
    assert!(prog_conv.call_fasts[0].has_add());
    assert_eq!(prog_conv.call_fasts[0].tail_dst, 2);
    assert_ne!(prog_conv.call_fasts[0].tail_flags & CALL_FAST_WRAP_I32, 0);

    // A rejected add must not discard a valid Call + Convert prefix.
    for (reg, ty) in [(2, IrType::U64), (4, IrType::Unknown)] {
        let mut types = types_conv;
        types[reg] = ty;
        let ir = IrFunction {
            call_sites_ptr: sites.as_ptr(),
            call_sites_len: sites.len(),
            ..make_ir(&blocks_conv, &insns_conv, &types, 5, 3)
        };
        let tails = crate::fusion::plan_tails_slice(&blocks_conv, &insns_conv, &types, true);
        let prog = Program::prepare(&ir, &tails).expect("valid conversion prefix");
        assert_eq!(prog.code.len(), 3);
        assert_eq!(prog.call_fasts[0].convert_to_tag(), type_tag::I32);
        assert_eq!(prog.call_fasts[0].tail_dst, 4);
        assert!(!prog.call_fasts[0].has_add());
    }

    // Multi-use `r4` (returned after Add): Call+Convert stays fused, Add stays separate.
    let blocks_multi = [IrBlock {
        insns_start: 0,
        insns_len: 3,
        terminator: IrTerm::RetVal { reg: 4 },
    }];
    let ir_multi = IrFunction {
        call_sites_ptr: sites.as_ptr(),
        call_sites_len: sites.len(),
        ..make_ir(&blocks_multi, &insns_conv, &types_conv, 5, 3)
    };
    let tails_multi = crate::fusion::plan_tails_slice(&blocks_multi, &insns_conv, &types_conv, true);
    let prog_multi = Program::prepare(&ir_multi, &tails_multi).expect("valid flat program");
    assert_eq!(prog_multi.code.len(), 3);
    assert!(matches!(prog_multi.code[0], BcOp::Call { dst: 3, site: 0, .. }));
    assert_eq!(prog_multi.call_fasts[0].convert_to_tag(), type_tag::I32);
    assert!(!prog_multi.call_fasts[0].has_add());
    assert_eq!(prog_multi.call_fasts[0].tail_dst, 4);
    assert!(matches!(prog_multi.code[1], BcOp::AddI64 { dst: 2, a: 4, b: 2, .. }));
}


#[test]
fn triangle_if_conversion_emits_select_imm_select_reg_and_cond_add_and_skips_arms() {
    // MaxSubarray + PositiveSum shape:
    //   b0: r2 = 0; c1 = (r0 < r2); br_cond c1, b1, b2
    //   b1: r0 = 0; br b2                     -> SelectImmI64(Lt, dst=0, src=0, cmp=0, val=0)
    //   b2: c2 = (r0 > r1); br_cond c2, b3, b4
    //   b3: r1 = Copy(r0); br b4              -> SelectRegI64(Gt, dst=1, a=0, b=1, val=0)
    //   b4: r5 = 0; c3 = (r0 <= r5); br_cond c3, b6, b5   (false-arm body -> invert Le to Gt!)
    //   b5: r1 = Add(r1, r0); br b6           -> CondAddI64(Gt, dst=1, src=0, rhs=0, cmp=0)
    //   b6: ret r1
    let insns = [
        // b0 (0..2)
        IrInsn::ConstI32 { dst: 2, val: 0 },
        IrInsn::Lt { dst: 3, a: 0, b: 2 },
        // b1 (2..3)
        IrInsn::ConstI32 { dst: 0, val: 0 },
        // b2 (3..4)
        IrInsn::Gt { dst: 4, a: 0, b: 1 },
        // b3 (4..5)
        IrInsn::Copy { dst: 1, src: 0 },
        // b4 (5..7)
        IrInsn::ConstI32 { dst: 5, val: 0 },
        IrInsn::Le { dst: 6, a: 0, b: 5 },
        // b5 (7..8)
        IrInsn::Add { dst: 1, a: 1, b: 0 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 3,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 1,
            terminator: IrTerm::Br { target: 2 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 3,
                false_target: 4,
            },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 1,
            terminator: IrTerm::Br { target: 4 },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 6,
                true_target: 6,
                false_target: 5,
            },
        },
        IrBlock {
            insns_start: 7,
            insns_len: 1,
            terminator: IrTerm::Br { target: 6 },
        },
        IrBlock {
            insns_start: 8,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 1 },
        },
    ];
    let types = [
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::Bool,
        IrType::I32,
        IrType::Bool,
    ];
    let ir = make_ir(&blocks, &insns, &types, 7, 2);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    // Entire 7-block CFG collapses to 4 flat ops: 3 SelectOpI64 + RetVal.
    assert_eq!(prog.code.len(), 4);
    match prog.code[0] {
        BcOp::SelectOpI64 {
            op_flags,
            dst: 0,
            a: 0,
            cmp_imm: 0,
            val_imm: 0,
            ..
        } => {
            assert_eq!(decode_cmp_op(op_flags), CmpOp::Lt);
            assert_eq!(op_flags & SELECT_MODE_MASK, SELECT_MODE_IMM);
        }
        other => panic!("expected SelectOpI64(IMM, Lt), got {other:?}"),
    }
    match prog.code[1] {
        BcOp::SelectOpI64 {
            op_flags,
            dst: 1,
            a: 0,
            b: 1,
            val_imm: 0,
            ..
        } => {
            assert_eq!(decode_cmp_op(op_flags), CmpOp::Gt);
            assert_eq!(op_flags & SELECT_MODE_MASK, SELECT_MODE_REG);
        }
        other => panic!("expected SelectOpI64(REG, Gt), got {other:?}"),
    }
    match prog.code[2] {
        BcOp::SelectOpI64 {
            op_flags,
            dst: 1,
            a: 0,
            b: 0,
            cmp_imm: 0,
            ..
        } => {
            assert_eq!(decode_cmp_op(op_flags), CmpOp::Gt);
            assert_eq!(op_flags & SELECT_MODE_MASK, SELECT_MODE_ADD);
        }
        other => panic!("expected SelectOpI64(ADD, Gt), got {other:?}"),
    }
    assert!(matches!(prog.code[3], BcOp::RetVal { reg: 1 }));
    // Skipped arm blocks share start PC with their join block.
    assert_eq!(prog.starts[1], prog.starts[2]);
    assert_eq!(prog.starts[3], prog.starts[4]);
    assert_eq!(prog.starts[5], prog.starts[6]);
}

#[test]
fn triangle_if_conversion_skips_multi_pred_arm() {
    // b0 jumps to b2 (the arm of b1!) so pred_count[b2] == 2 -> b2 MUST NOT be skipped.
    //   b0: c0 = (r0 == r1); br_cond c0, b2, b1
    //   b1: c1 = (r0 > r1); br_cond c1, b2, b3
    //   b2: r1 = Copy(r0); br b3
    //   b3: ret r1
    let insns = [
        IrInsn::Eq { dst: 2, a: 0, b: 1 },
        IrInsn::Gt { dst: 3, a: 0, b: 1 },
        IrInsn::Copy { dst: 1, src: 0 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 2,
                true_target: 2,
                false_target: 1,
            },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 3,
                true_target: 2,
                false_target: 3,
            },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 1,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 1 },
        },
    ];
    let types = [IrType::I32, IrType::I32, IrType::Bool, IrType::Bool];
    let ir = make_ir(&blocks, &insns, &types, 4, 2);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert!(
        !prog
            .code
            .iter()
            .any(|op| matches!(op, BcOp::SelectOpI64 { .. })),
        "multi-pred arm must keep explicit branch"
    );
    assert!(prog.starts[2] < prog.starts[3]);
}

#[test]
fn diamond_if_conversion_lowers_binary_search_step_and_backedge() {
    // Classic binary-search loop diamond:
    //   b0: r2 = 0 (lo); r3 = 8 (hi); br b1
    //   b1: c0 = (lo < hi); br_cond c0, b2, b5
    //   b2: d = hi - lo; k1 = 1; half = d >> k1; mid = lo + half;
    //       val = arr[mid]; c1 = (val < target); br_cond c1, b3, b4
    //   b3: c_one = 1; tmp = mid + c_one; lo = Copy(tmp); br b1
    //   b4: hi = Copy(mid); br b1
    //   b5: ret lo
    // Regs: 0=arr, 1=target, 2=lo, 3=hi, 4=c0, 5=d, 6=k1, 7=half, 8=mid,
    //       9=val, 10=c1, 11=c_one, 12=tmp
    let insns = [
        // b0 (0..2)
        IrInsn::ConstI32 { dst: 2, val: 0 },
        IrInsn::ConstI32 { dst: 3, val: 8 },
        // b1 (2..3)
        IrInsn::Lt { dst: 4, a: 2, b: 3 },
        // b2 (3..9)
        IrInsn::Sub { dst: 5, a: 3, b: 2 },
        IrInsn::ConstI32 { dst: 6, val: 1 },
        IrInsn::Shr { dst: 7, a: 5, b: 6 },
        IrInsn::Add { dst: 8, a: 2, b: 7 },
        IrInsn::ArrayGet {
            dst: 9,
            arr: 0,
            idx: 8,
            erased: 0,
        },
        IrInsn::Lt { dst: 10, a: 9, b: 1 },
        // b3 (9..12)
        IrInsn::ConstI32 { dst: 11, val: 1 },
        IrInsn::Add {
            dst: 12,
            a: 8,
            b: 11,
        },
        IrInsn::Copy { dst: 2, src: 12 },
        // b4 (12..13)
        IrInsn::Copy { dst: 3, src: 8 },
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
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 2,
                false_target: 5,
            },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 6,
            terminator: IrTerm::BrCond {
                cond: 10,
                true_target: 3,
                false_target: 4,
            },
        },
        IrBlock {
            insns_start: 9,
            insns_len: 3,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 12,
            insns_len: 1,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 13,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 2 },
        },
    ];
    let types = [
        IrType::Ref,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::I32,
    ];
    let ir = make_ir(&blocks, &insns, &types, 13, 2);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    let select_ops: Vec<_> = prog
        .code
        .iter()
        .filter(|op| matches!(op, BcOp::SelectOpI64 { .. }))
        .collect();
    assert_eq!(select_ops.len(), 2, "expected 2 SelectOpI64 ops: {:?}", prog.code);
    match select_ops[0] {
        BcOp::SelectOpI64 {
            op_flags,
            dst: 2,
            a: 9,
            b: 1,
            val_imm: 12,
            ..
        } => {
            assert_eq!(decode_cmp_op(*op_flags), CmpOp::Lt);
            assert_eq!(*op_flags & SELECT_MODE_MASK, SELECT_MODE_REG);
        }
        other => panic!("expected first SelectOpI64(Lt, dst=2, val=12), got {other:?}"),
    }
    match select_ops[1] {
        BcOp::SelectOpI64 {
            op_flags,
            dst: 3,
            a: 9,
            b: 1,
            val_imm: 8,
            ..
        } => {
            assert_eq!(decode_cmp_op(*op_flags), CmpOp::Ge);
            assert_eq!(*op_flags & SELECT_MODE_MASK, SELECT_MODE_REG);
        }
        other => panic!("expected second SelectOpI64(Ge, dst=3, val=8), got {other:?}"),
    }
    assert!(prog
        .code
        .iter()
        .any(|op| matches!(op, BcOp::ArrayGetI32 { dst: 9, arr: 0, idx: 8 })));
    assert!(prog
        .code
        .iter()
        .any(|op| matches!(op, BcOp::AddImm { dst: 12, src: 8, imm: 1, .. })));
    assert!(prog
        .code
        .iter()
        .any(|op| matches!(op, BcOp::Backedge { target_pc } if *target_pc == prog.starts[1])));
    // Both diamond arm blocks b3 and b4 are skipped.
    assert_eq!(prog.starts[3], prog.starts[5]);
    assert_eq!(prog.starts[4], prog.starts[5]);
}

#[test]
fn diamond_if_conversion_handles_set_imm_fallthrough_and_rejects_unproven_add_src() {
    // Case 1: SetImm diamond with same dst and fallthrough to join = b3 (no Jump emitted).
    //   b0: c0 = (r0 < r1); br_cond c0, b1, b2
    //   b1: t1 = 10; r2 = Copy(t1); br b3
    //   b2: t2 = 20; r2 = Copy(t2); br b3
    //   b3: ret r2
    let insns = [
        IrInsn::Lt { dst: 3, a: 0, b: 1 },
        IrInsn::ConstI32 { dst: 4, val: 10 },
        IrInsn::Copy { dst: 2, src: 4 },
        IrInsn::ConstI32 { dst: 5, val: 20 },
        IrInsn::Copy { dst: 2, src: 5 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 3,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 2,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 3,
            insns_len: 2,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 5,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 2 },
        },
    ];
    let types = [
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::I32,
    ];
    let ir = make_ir(&blocks, &insns, &types, 6, 2);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    // 2 ConstI64 + 2 SelectOpI64 + RetVal (no Jump because join == b0 + 3).
    assert_eq!(prog.code.len(), 5, "unexpected ops: {:?}", prog.code);
    assert!(matches!(prog.code[0], BcOp::ConstI64 { dst: 4, val: 10 }));
    assert!(matches!(prog.code[1], BcOp::ConstI64 { dst: 5, val: 20 }));
    assert!(matches!(prog.code[2], BcOp::SelectOpI64 { dst: 2, .. }));
    assert!(matches!(prog.code[3], BcOp::SelectOpI64 { dst: 2, .. }));
    assert!(matches!(prog.code[4], BcOp::RetVal { reg: 2 }));
    assert_eq!(prog.starts[1], prog.starts[3]);
    assert_eq!(prog.starts[2], prog.starts[3]);

    // Case 2: AddImm whose `src` is a function param (not proven I64) must NOT be speculated.
    //   b0: c0 = (r0 < r1); br_cond c0, b1, b2
    //   b1: k = 1; t1 = r2 + k; r3 = Copy(t1); br b3
    //   b2: t2 = 7; r3 = Copy(t2); br b3
    //   b3: ret r3
    let insns_param = [
        IrInsn::Lt { dst: 4, a: 0, b: 1 },
        IrInsn::ConstI32 { dst: 5, val: 1 },
        IrInsn::Add { dst: 6, a: 2, b: 5 },
        IrInsn::Copy { dst: 3, src: 6 },
        IrInsn::ConstI32 { dst: 7, val: 7 },
        IrInsn::Copy { dst: 3, src: 7 },
    ];
    let blocks_param = [
        IrBlock {
            insns_start: 0,
            insns_len: 1,
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 1,
                false_target: 2,
            },
        },
        IrBlock {
            insns_start: 1,
            insns_len: 3,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 2,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 6,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 3 },
        },
    ];
    let types_param = [
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::I32,
        IrType::I32,
    ];
    let ir_param = make_ir(&blocks_param, &insns_param, &types_param, 8, 3);
    let tails_param = crate::fusion::plan_tails_slice(&blocks_param, &insns_param, &types_param, true);
    let prog_param = Program::prepare(&ir_param, &tails_param).expect("valid flat program");

    assert!(
        !prog_param
            .code
            .iter()
            .any(|op| matches!(op, BcOp::SelectOpI64 { .. })),
        "unproven AddImm src param must keep explicit branch"
    );
}

#[test]
fn array_get_call_fuses_dead_elem_arg_and_skips_multi_use_or_add_tail() {
    use z42_rs::engine::ir::{IrCallSite, IrDirectFieldReader, IrStrIntrinsic};
    use z42_abi::types::{AbiOpaqueSpan, AbiStr, AbiU32Span};

    // Case 1: `r3 = ArrayGet(arr=r0, idx=r1); r4 = Call(recv=r2, arg1=r3)` where r3 is dead.
    let args_fuse = [2u32, 3u32];
    let site_fuse = IrCallSite {
        func: AbiStr::EMPTY,
        args: AbiU32Span {
            ptr: args_fuse.as_ptr(),
            len: args_fuse.len(),
        },
        mta: AbiOpaqueSpan::EMPTY,
        token_ptr: std::ptr::null(),
        direct_reader: IrDirectFieldReader::NONE,
        method_id: 0,
        linear_offset: 0,
        has_forwarded_mta: 0,
        str_intrinsic: IrStrIntrinsic::None,
        _pad: [0; 6],
    };
    let sites = [site_fuse];
    let insns = [
        IrInsn::ArrayGet {
            dst: 3,
            arr: 0,
            idx: 1,
            erased: 0,
        },
        IrInsn::Call { dst: 4, site: 0 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVoid,
    }];
    let types = [IrType::Ref, IrType::I32, IrType::Ref, IrType::I32, IrType::Void];
    let ir = IrFunction {
        call_sites_ptr: sites.as_ptr(),
        call_sites_len: sites.len(),
        ..make_ir(&blocks, &insns, &types, 5, 3)
    };
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert_eq!(prog.code.len(), 2, "expected fused Call + RetVoid: {:?}", prog.code);
    assert!(matches!(
        prog.code[0],
        BcOp::Call {
            dst: 4,
            site: 0,
            block: 0,
            ii: 1,
        }
    ));
    assert!(matches!(prog.code[1], BcOp::RetVoid));
    let cf = &prog.call_fasts[0];
    assert!(cf.has_array_arg());
    assert!(!cf.has_add());
    assert_eq!(cf.convert_to_tag(), 0);
    assert_eq!(cf.recv, 2);
    assert_eq!(cf.arg1, 0);
    assert_eq!(cf.tail_dst, 1);

    // Case 2: multi-use `r3` (returned after Call) must stay unfused `ArrayGetI32` + `Call`.
    let blocks_multi = [IrBlock {
        insns_start: 0,
        insns_len: 2,
        terminator: IrTerm::RetVal { reg: 3 },
    }];
    let ir_multi = IrFunction {
        call_sites_ptr: sites.as_ptr(),
        call_sites_len: sites.len(),
        ..make_ir(&blocks_multi, &insns, &types, 5, 3)
    };
    let tails_multi = crate::fusion::plan_tails_slice(&blocks_multi, &insns, &types, true);
    let prog_multi = Program::prepare(&ir_multi, &tails_multi).expect("valid flat program");
    assert!(matches!(
        prog_multi.code[0],
        BcOp::ArrayGetI32 {
            dst: 3,
            arr: 0,
            idx: 1,
        }
    ));
    assert!(matches!(prog_multi.code[1], BcOp::Call { dst: 4, site: 0, .. }));
    assert!(!prog_multi.call_fasts[0].has_array_arg());

    // Case 3: `ArrayGet + Call + Add(acc, call_dst)` defers to Call+Add tail fusion.
    let insns_add = [
        IrInsn::ArrayGet {
            dst: 3,
            arr: 0,
            idx: 1,
            erased: 0,
        },
        IrInsn::Call { dst: 4, site: 0 },
        IrInsn::Add { dst: 1, a: 1, b: 4 },
    ];
    let blocks_add = [IrBlock {
        insns_start: 0,
        insns_len: 3,
        terminator: IrTerm::RetVal { reg: 1 },
    }];
    let types_add = [IrType::Ref, IrType::I32, IrType::Ref, IrType::I32, IrType::I32];
    let ir_add = IrFunction {
        call_sites_ptr: sites.as_ptr(),
        call_sites_len: sites.len(),
        ..make_ir(&blocks_add, &insns_add, &types_add, 5, 3)
    };
    let tails_add = crate::fusion::plan_tails_slice(&blocks_add, &insns_add, &types_add, true);
    let prog_add = Program::prepare(&ir_add, &tails_add).expect("valid flat program");
    assert!(matches!(prog_add.code[0], BcOp::ArrayGetI32 { dst: 3, arr: 0, idx: 1 }));
    assert!(prog_add.call_fasts[0].has_add());
    assert!(!prog_add.call_fasts[0].has_array_arg());

    // A conversion of the call result takes priority, an unrelated conversion does not.
    for src in [4, 1] {
        let mut body = insns_add;
        body[2] = IrInsn::Convert { dst: 1, src, to_tag: type_tag::I32 };
        let mut types = types_add;
        types[4] = IrType::Unknown;
        let ir = IrFunction {
            call_sites_ptr: sites.as_ptr(),
            call_sites_len: sites.len(),
            ..make_ir(&blocks_add, &body, &types, 5, 3)
        };
        let prog = Program::prepare(&ir, &[None]).expect("valid conversion");
        let fast = &prog.call_fasts[0];
        assert_eq!(fast.has_array_arg(), src != 4);
        assert_eq!(fast.convert_to_tag(), if src == 4 { type_tag::I32 } else { 0 });
    }

    let mut erased = insns;
    erased[0] = IrInsn::ArrayGet { dst: 3, arr: 0, idx: 1, erased: 1 };
    let erased_ir = IrFunction { insns_ptr: erased.as_ptr(), ..ir };
    let prog = Program::prepare(&erased_ir, &tails).expect("valid erased read");
    assert!(!prog.call_fasts[0].has_array_arg());
}

#[test]
fn erased_array_get_emits_generic_fast_op() {
    let insns = [IrInsn::ArrayGet {
        dst: 2,
        arr: 0,
        idx: 1,
        erased: 1,
    }];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 1,
        terminator: IrTerm::RetVal { reg: 2 },
    }];
    let types = [IrType::Ref, IrType::I32, IrType::Unknown];
    let ir = make_ir(&blocks, &insns, &types, 3, 2);
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");
    assert!(matches!(
        prog.code[0],
        BcOp::ArrayGetGeneric {
            dst: 2,
            arr: 0,
            idx: 1
        }
    ));
}

#[test]
fn load_add_requires_a_single_private_signed_temporary() {
    let entry = 0u64;
    let field = IrInsn::FieldGet {
        dst: 3,
        obj: 0,
        ic_ptr: core::ptr::addr_of!(entry).cast(),
        name_idx: 0,
    };
    let array = IrInsn::ArrayGet {
        dst: 3,
        arr: 0,
        idx: 1,
        erased: 0,
    };
    for (load, is_field) in [(array, false), (field, true)] {
        for (ret, params, fuse) in [(2, 3, true), (3, 3, false), (2, 4, false)] {
            let insns = [load, IrInsn::Add { dst: 2, a: 3, b: 2 }];
            let blocks = [IrBlock {
                insns_start: 0,
                insns_len: 2,
                terminator: IrTerm::RetVal { reg: ret },
            }];
            let types = [IrType::Ref, IrType::I32, IrType::I64, IrType::I64];
            let names = [z42_abi::types::AbiStr::from_str("field")];
            let mut ir = make_ir(&blocks, &insns, &types, 4, params);
            ir.strs_ptr = names.as_ptr();
            ir.strs_len = names.len();
            let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
            let program = Program::prepare(&ir, &tails).unwrap();
            assert_eq!(
                matches!(program.code[0], BcOp::FieldGetAdd { .. }),
                fuse && is_field
            );
            assert_eq!(
                matches!(program.code[0], BcOp::ArrayGetI64Add { .. }),
                fuse && !is_field
            );
        }
    }
}

#[cfg(feature = "opcode-profile")]
#[test]
fn pic_profile_separates_preparation_and_eligible_probes() {
    let mut counts = profile::PicStats::default();
    let mut out = Vec::new();
    counts.report(&mut out).unwrap();
    assert!(out.is_empty());
    let sites = [
        VCallLeafPic::new(VCALL_ARG_NONE),
        VCallLeafPic::new(1),
        VCallLeafPic::new(VCALL_ARG_INELIGIBLE),
    ];
    counts.prepare(&sites);
    counts.probe(&sites[0], false);
    counts.probe(&sites[0], true);
    counts.probe(&sites[0], true);
    counts.probe(&sites[2], false);
    counts.report(&mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), format!(
        "vcall-leaf-pic prepared=3 eligible=2 bytes={} probes=3 hits=2 bypassed=1\n",
        size_of_val(&sites)
    ));
}

#[test]
fn scalar_pic_preserves_primary_hits_and_saturates_without_duplicates() {
    let pic = VCallLeafPic::new(VCALL_ARG_NONE);
    assert_eq!(pic.lookup(0), None);
    for tid in 0..8u32 {
        let word = (1u64 << 40) | u64::from(tid);
        pic.insert(word);
        pic.insert(word);
    }
    for tid in 0..7u32 {
        assert_eq!(pic.lookup(tid), Some((1u64 << 40) | u64::from(tid)));
    }
    assert_eq!(pic.lookup(7), None);
}

#[test]
fn eval_vcall_leaf_pic_handles_i64_identity_and_eq() {
    let mut layout: z42_rs::engine::layout::VmLayout = unsafe { core::mem::zeroed() };
    layout.unresolved_token = u32::MAX;
    layout.vcall_prim_i64_id = 42;

    // Nullary I64 identity leaf (e.g., int.GetHashCode).
    let id_leaf = ScalarIntLeaf {
        literal: 0,
        op: IntLeafOp::Identity,
        i32_result: false,
    };
    let pic_id = VCallLeafPic::new(VCALL_ARG_NONE);
    let regs = [AbiValue::from_i64(-12345), AbiValue::from_i64(-12345)];
    assert_eq!(
        unsafe { dispatch_helpers::eval_vcall_leaf_pic(&layout, &pic_id, regs.as_ptr(), 0) },
        None
    );
    pic_id.insert(id_leaf.pack_pic_word(42).expect("pack identity"));
    assert_eq!(
        unsafe { dispatch_helpers::eval_vcall_leaf_pic(&layout, &pic_id, regs.as_ptr(), 0) },
        Some((value_tag::I64, (-12345i64) as u64))
    );

    // Unary I64 equality leaf (e.g., int.Equals).
    let eq_leaf = ScalarIntLeaf {
        literal: 0,
        op: IntLeafOp::Eq,
        i32_result: false,
    };
    let pic_eq = VCallLeafPic::new(1);
    pic_eq.insert(eq_leaf.pack_pic_word(42).expect("pack eq"));
    assert_eq!(
        unsafe { dispatch_helpers::eval_vcall_leaf_pic(&layout, &pic_eq, regs.as_ptr(), 0) },
        Some((value_tag::BOOL, 1))
    );
    let regs_ne = [AbiValue::from_i64(7), AbiValue::from_i64(9)];
    assert_eq!(
        unsafe { dispatch_helpers::eval_vcall_leaf_pic(&layout, &pic_eq, regs_ne.as_ptr(), 0) },
        Some((value_tag::BOOL, 0))
    );
    let regs_non_i64_arg = [AbiValue::from_i64(7), AbiValue::NULL];
    assert_eq!(
        unsafe { dispatch_helpers::eval_vcall_leaf_pic(&layout, &pic_eq, regs_non_i64_arg.as_ptr(), 0) },
        None
    );

    // Unresolved or zero primitive type ID rejects cleanly.
    let mut bad_layout = layout;
    bad_layout.vcall_prim_i64_id = 0;
    assert_eq!(
        unsafe { dispatch_helpers::eval_vcall_leaf_pic(&bad_layout, &pic_id, regs.as_ptr(), 0) },
        None
    );
    bad_layout.vcall_prim_i64_id = layout.unresolved_token;
    assert_eq!(
        unsafe { dispatch_helpers::eval_vcall_leaf_pic(&bad_layout, &pic_eq, regs.as_ptr(), 0) },
        None
    );
}

#[test]
fn safepoint_batch_pack_unpack_and_flush_preserves_force_poke() {
    let packed = dispatch_helpers::pack_sp(17, 64);
    assert_ne!(packed, 0);
    assert_eq!(dispatch_helpers::unpack_sp(packed), (17, 64));

    let slot = AtomicU32::new(100);
    dispatch_helpers::flush_safepoint_batch(&slot, 64, 64);
    assert_eq!(slot.load(Ordering::Relaxed), 100);
    dispatch_helpers::flush_safepoint_batch(&slot, 40, 64);
    assert_eq!(slot.load(Ordering::Relaxed), 76);

    // External force_safepoint poke (`<= 1`) must never be overwritten.
    slot.store(1, Ordering::Relaxed);
    dispatch_helpers::flush_safepoint_batch(&slot, 10, 64);
    assert_eq!(slot.load(Ordering::Relaxed), 1);
}

#[test]
fn obj_new_lowers_to_bc_op_and_populates_fast_slot_for_plain_heap_site() {
    let dummy_site: u64 = 0;
    let dummy_ta: u64 = 0;
    let arg_regs = [0u32];
    let aux_sites = [
        z42_rs::engine::ir::IrAuxSite::ObjNew {
            class_name: z42_rs::engine::ir::AbiStr::from_str("Demo.P"),
            ctor_name: z42_rs::engine::ir::AbiStr::from_str("Demo.P.P$1"),
            args: z42_rs::engine::ir::AbiU32Span {
                ptr: arg_regs.as_ptr(),
                len: arg_regs.len(),
            },
            object_args_raw: core::ptr::null(),
            site_ptr: (&dummy_site as *const u64).cast(),
            ctor_known: 1,
            stack_alloc: 0,
        },
        z42_rs::engine::ir::IrAuxSite::ObjNew {
            class_name: z42_rs::engine::ir::AbiStr::from_str("Demo.G"),
            ctor_name: z42_rs::engine::ir::AbiStr::from_str("Demo.G.G$0"),
            args: z42_rs::engine::ir::AbiU32Span::EMPTY,
            object_args_raw: (&dummy_ta as *const u64).cast(),
            site_ptr: (&dummy_site as *const u64).cast(),
            ctor_known: 1,
            stack_alloc: 0,
        },
        z42_rs::engine::ir::IrAuxSite::ObjNew {
            class_name: z42_rs::engine::ir::AbiStr::from_str("Demo.S"),
            ctor_name: z42_rs::engine::ir::AbiStr::from_str("Demo.S.S$0"),
            args: z42_rs::engine::ir::AbiU32Span::EMPTY,
            object_args_raw: core::ptr::null(),
            site_ptr: (&dummy_site as *const u64).cast(),
            ctor_known: 1,
            stack_alloc: 1,
        },
    ];
    let insns = [
        IrInsn::ObjNew { dst: 1, site: 0 },
        IrInsn::ObjNew { dst: 2, site: 1 },
        IrInsn::ObjNew { dst: 3, site: 2 },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: 3,
        terminator: IrTerm::RetVal { reg: 1 },
    }];
    let types = [IrType::I64, IrType::Unknown, IrType::Unknown, IrType::Unknown];
    let mut ir = make_ir(&blocks, &insns, &types, 4, 1);
    ir.aux_sites_ptr = aux_sites.as_ptr();
    ir.aux_sites_len = aux_sites.len();
    let tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, true);
    let prog = Program::prepare(&ir, &tails).expect("valid flat program");

    assert!(matches!(prog.code[0], BcOp::ObjNew { dst: 1, site: 0, .. }));
    assert!(matches!(prog.code[1], BcOp::ObjNew { dst: 2, site: 1, .. }));
    assert!(matches!(prog.code[2], BcOp::ObjNew { dst: 3, site: 2, .. }));
    assert_eq!(prog.obj_new_fasts.len(), 1);
    assert!(!prog.obj_new_fasts[0].site_ptr.is_null());
    assert!(prepare_helpers::prepare_obj_new_fasts(&aux_sites[1..]).is_empty());

    let mut reordered = aux_sites;
    reordered.rotate_left(1);
    let mixed = prepare_helpers::prepare_obj_new_fasts(&reordered);
    assert_eq!(mixed.len(), 3);
    assert!(mixed[0].site_ptr.is_null(), "generic ObjNew must stay on slow path");
    assert!(mixed[1].site_ptr.is_null(), "stack-allocated ObjNew must stay on slow path");
    assert_eq!(mixed[2].site_ptr, core::ptr::from_ref(&dummy_site).cast());
}

#[test]
fn prepare_with_respects_no_fusion_and_no_typed_fusion_while_preserving_i32_wrap() {
    let insns = [
        IrInsn::ConstI32 { dst: 1, val: 0 },
        IrInsn::ConstI32 { dst: 2, val: 0 },
        IrInsn::ArrayLen { dst: 3, arr: 0 },
        IrInsn::Lt { dst: 4, a: 2, b: 3 },
        IrInsn::ArrayGet {
            dst: 5,
            arr: 0,
            idx: 2,
            erased: 0,
        },
        IrInsn::Add { dst: 1, a: 1, b: 5 },
        IrInsn::ConstI32 { dst: 6, val: 1 },
        IrInsn::Add { dst: 2, a: 2, b: 6 },
    ];
    let blocks = [
        IrBlock {
            insns_start: 0,
            insns_len: 2,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 2,
            insns_len: 2,
            terminator: IrTerm::BrCond {
                cond: 4,
                true_target: 2,
                false_target: 4,
            },
        },
        IrBlock {
            insns_start: 4,
            insns_len: 2,
            terminator: IrTerm::Br { target: 3 },
        },
        IrBlock {
            insns_start: 6,
            insns_len: 2,
            terminator: IrTerm::Br { target: 1 },
        },
        IrBlock {
            insns_start: 8,
            insns_len: 0,
            terminator: IrTerm::RetVal { reg: 1 },
        },
    ];
    let types = [
        IrType::Ref,
        IrType::I32,
        IrType::I32,
        IrType::I32,
        IrType::Bool,
        IrType::I32,
        IrType::I32,
    ];
    let ir = make_ir(&blocks, &insns, &types, 7, 1);
    let empty_tails = vec![None; blocks.len()];

    // `Z42_NO_FUSION`: no superinstructions (`CmpJump*`, `ArrayGetI32AddI64`, `AddImm*`),
    // yet `Add` still encodes `ADD_FLAG_WRAP_I32` for `i32` semantic wraparound.
    let unfused = Program::prepare_with(
        &ir,
        &empty_tails,
        crate::fusion::FusionKnobs {
            no_fusion: true,
            typing_enabled: true,
            debug: false,
        },
    )
    .expect("valid unfused program");
    assert!(!unfused.code.iter().any(|op| matches!(
        op,
        BcOp::CmpJumpI64 { .. }
            | BcOp::CmpJumpAny { .. }
            | BcOp::ArrayGetI32AddI64 { .. }
            | BcOp::AddImm { .. }
            | BcOp::AddImmBackedge { .. }
    )));
    assert!(unfused
        .code
        .iter()
        .any(|op| matches!(op, BcOp::AddI64 { wrap_i32: true, dst: 1, .. })));

    // `Z42_NO_TYPED_FUSION`: structural fusion (`CmpJumpAny`) stays active, typed
    // specializations (`CmpJumpI64`, `ArrayGetI32AddI64`) are suppressed, and `i32` wrap stays intact.
    let untyped_tails = crate::fusion::plan_tails_slice(&blocks, &insns, &types, false);
    let untyped = Program::prepare_with(
        &ir,
        &untyped_tails,
        crate::fusion::FusionKnobs {
            no_fusion: false,
            typing_enabled: false,
            debug: false,
        },
    )
    .expect("valid untyped-fusion program");
    assert!(!untyped.code.iter().any(|op| matches!(
        op,
        BcOp::CmpJumpI64 { .. } | BcOp::ArrayGetI32AddI64 { .. }
    )));
    assert!(untyped
        .code
        .iter()
        .any(|op| matches!(op, BcOp::CmpJumpAny { .. })));
    assert!(untyped
        .code
        .iter()
        .any(|op| matches!(op, BcOp::AddI64 { wrap_i32: true, dst: 1, .. })));
}

#[test]
fn struct_ops_lower_to_bc_op_and_null_sites_fall_back_to_exec_ir() {
    use std::sync::atomic::AtomicU64;
    use z42_abi::types::{AbiStr, AbiU16Span};
    use z42_rs::engine::ir::IrAuxSite;

    let site_word = AtomicU64::new(0);
    let cache_word = AtomicU64::new(0);
    let path = [1u16];
    let aux_sites = [
        IrAuxSite::StructAlloc {
            type_name: AbiStr::from_str("Demo.Pair"),
            size: 8,
            site_ptr: (&site_word as *const AtomicU64).cast(),
        },
        IrAuxSite::StructAlloc {
            type_name: AbiStr::from_str("Demo.Pair"),
            size: 8,
            site_ptr: core::ptr::null(),
        },
        IrAuxSite::StructFieldPrim {
            root_type: AbiStr::from_str("Demo.Pair"),
            path: AbiU16Span {
                ptr: path.as_ptr(),
                len: path.len(),
            },
            cache_ptr: (&cache_word as *const AtomicU64).cast(),
            kind: 3,
        },
        IrAuxSite::StructFieldPrim {
            root_type: AbiStr::from_str("Demo.Pair"),
            path: AbiU16Span {
                ptr: path.as_ptr(),
                len: path.len(),
            },
            cache_ptr: core::ptr::null(),
            kind: 3,
        },
    ];
    let insns = [
        IrInsn::StructAlloc { dst: 1, site: 0 },
        IrInsn::StructAlloc { dst: 2, site: 1 },
        IrInsn::StructFieldSetPrim {
            base: 1,
            val: 0,
            site: 2,
        },
        IrInsn::StructCopy {
            dst: 2,
            src: 1,
            size: 8,
        },
        IrInsn::StructFieldGetPrim {
            dst: 3,
            base: 2,
            site: 2,
        },
        IrInsn::StructFieldGetPrim {
            dst: 3,
            base: 2,
            site: 3,
        },
    ];
    let blocks = [IrBlock {
        insns_start: 0,
        insns_len: insns.len() as u32,
        terminator: IrTerm::RetVal { reg: 3 },
    }];
    let types = [IrType::I32, IrType::Unknown, IrType::Unknown, IrType::I32];
    let mut ir = make_ir(&blocks, &insns, &types, 4, 1);
    ir.aux_sites_ptr = aux_sites.as_ptr();
    ir.aux_sites_len = aux_sites.len();

    let prog = Program::prepare(&ir, &[None]).expect("valid struct program");
    assert!(!prog.self_rec_ok, "struct arena ops must exclude self_rec");
    assert!(matches!(prog.code[0], BcOp::StructAlloc { dst: 1, .. }));
    assert!(matches!(prog.code[1], BcOp::ExecIr { .. }));
    assert!(matches!(
        prog.code[2],
        BcOp::StructFieldSet {
            kind: 3,
            base: 1,
            val: 0,
            ..
        }
    ));
    assert!(matches!(
        prog.code[3],
        BcOp::StructCopy {
            dst: 2,
            src: 1,
            size: 8
        }
    ));
    assert!(matches!(
        prog.code[4],
        BcOp::StructFieldGet {
            kind: 3,
            dst: 3,
            base: 2,
            ..
        }
    ));
    assert!(matches!(prog.code[5], BcOp::ExecIr { .. }));
}


