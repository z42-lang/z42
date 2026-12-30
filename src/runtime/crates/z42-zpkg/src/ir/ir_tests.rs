//! Tests for `bytecode::Instruction` / `Function` layout helpers.
//!
//! Name-bearing cold variants are boxed (`Variant(Box<XxxInsn>)`) so the enum
//! stays ≤32 B; `instruction_size_is_slim` pins that invariant.

use super::Instruction;
use crate::ir::ExecMode;
use super::{BasicBlock, ExceptionEntry, Function, FunctionCold, Terminator};

/// add-offline-symbolication: build a bare Function with the given per-block
/// instruction counts (bodies are dummy `ConstNull`, terminator `Ret`) to
/// exercise the code-offset ↔ (block, instr) mapping.
fn fn_with_block_sizes(sizes: &[usize]) -> Function {
    let blocks = sizes.iter().enumerate().map(|(bi, &n)| BasicBlock {
        label: format!("b{bi}").into(),
        instructions: (0..n).map(|d| Instruction::ConstNull { dst: d as u32 }).collect(),
        terminator: Terminator::Ret { reg: None },
    }).collect();
    Function {
        name: "T.f".to_string(),
        param_count: 0,
        ret_type: "void".to_string(),
        param_types: Box::new([]),
        param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks,
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    }
}

// interp-frame-presize: build a Function with the given param count, a single
// block whose instructions each write one of `dsts` (as `ConstNull`), and an
// exception table with the given catch registers. Exercises `reg_file_len`.
fn fn_for_reg_len(param_count: usize, dsts: &[u32], catch_regs: &[u32]) -> Function {
    let mut f = fn_with_block_sizes(&[0]);
    f.param_count = param_count;
    f.blocks[0].instructions =
        dsts.iter().map(|&d| Instruction::ConstNull { dst: d }).collect();
    if !catch_regs.is_empty() {
        let et: Vec<ExceptionEntry> = catch_regs.iter().map(|&r| ExceptionEntry {
            try_start:   "b0".to_string(),
            try_end:     "b0".to_string(),
            catch_label: "b0".to_string(),
            catch_type:  None,
            catch_reg:   r,

        }).collect();
        f.cold = Some(Box::new(FunctionCold {
            exception_table: et.into_boxed_slice(),
            ..Default::default()
        }));
    }
    f
}

#[test]
fn reg_file_len_param_only() {
    // 3 params (regs %0..%2), no write exceeds them → COUNT = 3.
    let f = fn_for_reg_len(3, &[0, 1, 2], &[]);
    assert_eq!(f.reg_file_len(), 3);
}

#[test]
fn reg_file_len_writes_exceed_params() {
    // 2 params but an instruction writes %5 → COUNT = 6 (max index 5 + 1).
    let f = fn_for_reg_len(2, &[0, 5], &[]);
    assert_eq!(f.reg_file_len(), 6);
}

#[test]
fn reg_file_len_reserves_struct_allocation_destinations() {
    // The JIT allocates a fixed frame before either helper runs.
    for alloc in [
        Instruction::StructAlloc(Box::new(super::StructAllocInsn {
            dst: 7, type_name: "Demo.Pair".into(), size: 8,
        })),
        Instruction::MethodStructAlloc { dst: 7, param_index: 0 },
    ] {
        let mut f = fn_with_block_sizes(&[0]);
        f.blocks[0].instructions.push(alloc);
        assert_eq!(f.reg_file_len(), 8);
    }
}

#[test]
fn reg_file_len_folds_unreferenced_catch_reg() {
    // The catch reg (%7) is written only by the runtime at catch-install — no
    // instruction has it as `dst`. `reg_file_len` must still fold it in, else
    // the frame under-sizes and OOB-panics on catch. COUNT = 8.
    let f = fn_for_reg_len(1, &[0], &[7]);
    assert_eq!(f.reg_file_len(), 8);
}

#[test]
fn reg_file_len_empty_is_one() {
    // 0 params, no writes, no catch → COUNT = 1 (never 0, so JIT's
    // `reg_file_len - 1` index never underflows).
    let f = fn_for_reg_len(0, &[], &[]);
    assert_eq!(f.reg_file_len(), 1);
}

#[test]
fn reg_file_len_counts_hidden_sret_parameter_slot() {
    // SRET leaf struct factory (`param_count = 2` for `%0`, `%1` plus hidden sret
    // destination at `%2`): after allocation elision the body only writes through
    // `base: %2` via `StructFieldSetPrim` (`written_reg() == None`), so `reg_file_len`
    // must count `%2` via `METHOD_FLAG_SRET` -> COUNT = 3 (`max_reg` index = 2).
    let mut f = fn_with_block_sizes(&[0]);
    f.param_count = 2;
    f.method_flags = super::METHOD_FLAG_SRET;
    f.blocks[0].instructions.push(Instruction::StructFieldSetPrim(Box::new(
        super::StructFieldSetInsn {
            base: 2,
            root_type: "Demo.Vec2".into(),
            path: Box::new([0]),
            kind: 1,
            val: 0,
        },
    )));
    f.blocks[0].instructions.push(Instruction::StructFieldSetPrim(Box::new(
        super::StructFieldSetInsn {
            base: 2,
            root_type: "Demo.Vec2".into(),
            path: Box::new([1]),
            kind: 1,
            val: 1,
        },
    )));
    assert_eq!(f.reg_file_len(), 3);
    f.prepare();
    assert_eq!(f.max_reg, 3);

    // Zero logical params with `METHOD_FLAG_SRET` still reserves `%0` (COUNT = 1).
    let mut zero_arg_sret = fn_with_block_sizes(&[0]);
    zero_arg_sret.param_count = 0;
    zero_arg_sret.method_flags = super::METHOD_FLAG_SRET;
    assert_eq!(zero_arg_sret.reg_file_len(), 1);
}

#[test]
fn code_offset_roundtrip() {
    // Packed encoding: offset = (block << 16) | instr.
    let f = fn_with_block_sizes(&[2, 1, 3]);

    // Spot-check known sites (instr slots + terminator slots).
    assert_eq!(f.linear_offset(0, 0), 0);
    assert_eq!(f.linear_offset(0, 1), 1);
    assert_eq!(f.linear_offset(0, 2), 2);        // b0 terminator slot
    assert_eq!(f.linear_offset(1, 0), 0x1_0000); // block 1
    assert_eq!(f.linear_offset(2, 0), 0x2_0000);
    assert_eq!(f.linear_offset(2, 2), 0x2_0002);

    // Full round-trip over every valid (block, instr) including terminator slots.
    for (bi, b) in f.blocks.iter().enumerate() {
        for instr in 0..=(b.instructions.len() as u32) {
            let off = f.linear_offset(bi as u32, instr);
            assert_eq!(
                f.offset_to_site(off), (bi as u32, instr),
                "roundtrip mismatch at block {bi} instr {instr} (offset {off})"
            );
        }
    }

    // Offsets are strictly monotonic across the whole function.
    let mut prev = None;
    for bi in 0..f.blocks.len() as u32 {
        let off = f.linear_offset(bi, 0);
        if let Some(p) = prev { assert!(off > p, "offset not monotonic across blocks"); }
        prev = Some(off);
    }
}

#[test]
fn instruction_size_is_slim() {
    let sz = std::mem::size_of::<Instruction>();
    assert!(sz <= 32, "Instruction = {sz} B (slim-instruction-enum target ≤32)");
}

#[test]
fn prepare_reuses_precomputed_targets_and_skips_block_index_without_exceptions() {
    let mut f = fn_with_block_sizes(&[1, 0]);
    f.blocks[0].terminator = Terminator::Br { label: "b1".into() };
    f.branch_targets = vec![crate::ir::BranchTargets::Br(1), crate::ir::BranchTargets::NoBranch];
    f.max_reg = 4;

    assert!(f.is_prepared(), "precomputed targets, no exceptions, and max_reg set");
    assert!(f.frame_meta.get().is_none(), "frame_meta stays lazy until requested");
    f.prepare();
    assert!(f.is_prepared());
    assert!(f.frame_meta.get().is_none(), "prepare must not eagerly format frame_meta");
    assert!(f.block_index.is_empty(), "block_index should be skipped when targets are precomputed and exception_table is empty");
    assert_eq!(f.branch_targets, vec![crate::ir::BranchTargets::Br(1), crate::ir::BranchTargets::NoBranch]);
    assert_eq!(f.max_reg, 4, "decoder-provided max_reg should be preserved");
    let (name, file) = f.frame_name_file();
    assert!(f.frame_meta.get().is_some());
    let (name2, file2) = f.frame_name_file();
    assert!(std::sync::Arc::ptr_eq(&name, &name2));
    assert!(std::sync::Arc::ptr_eq(&file, &file2));
}

#[test]
fn prepare_builds_block_index_when_exception_table_is_non_empty() {
    let mut f = fn_for_reg_len(1, &[0], &[3]);
    f.branch_targets = vec![crate::ir::BranchTargets::NoBranch];

    assert!(!f.is_prepared());
    f.prepare();
    assert!(f.is_prepared());
    assert!(f.frame_meta.get().is_none(), "prepare must not eagerly format frame_meta");
    assert_eq!(f.block_index.get("b0"), Some(&0));
    assert_eq!(f.max_reg, 4);
}
