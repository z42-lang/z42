use z42_rs::engine::ir::{
    GUARDED_EXCLUDE_ALL, GUARDED_EXCLUDE_APPEND, GUARDED_EXCLUDE_FIELD_GET,
    GUARDED_EXCLUDE_INDEX_GET, GUARDED_EXCLUDE_KEY_GET,
};

use super::callee_guarded_exclude;
use crate::metadata::Function;
use crate::zpkg::ir::{BasicBlock, ExecMode, FieldGetInsn, FieldSetInsn};
use crate::zpkg::{Instruction, IrType, Terminator};

fn make_fn(param_count: u8, reg_types: Vec<IrType>, blocks: Vec<BasicBlock>) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: "Test.Method".into(),
        param_count: param_count.into(),
        ret_type: "void".to_string(),
        param_types: Box::new([]),
        param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks,
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: param_count.into(),
        params_from: 0xFF,
        max_reg: reg_types.len() as u32,
        cold: None,
        reg_types: reg_types.into_boxed_slice(),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn fg(dst: u32, obj: u32, name: &'static str) -> Instruction {
    Instruction::FieldGet(Box::new(FieldGetInsn {
        dst,
        obj,
        field_name: name.into(),
    }))
}

fn fs(obj: u32, val: u32, name: &'static str) -> Instruction {
    Instruction::FieldSet(Box::new(FieldSetInsn {
        obj,
        val,
        field_name: name.into(),
    }))
}

#[test]
fn excludes_ordinary_methods_and_preserves_all_four_guarded_shapes() {
    // 1. Ordinary 2-arg void method (`PutLong(this, long)`): excluded from all guarded ICs.
    let put_long = make_fn(
        2,
        vec![IrType::Ref, IrType::I64, IrType::I32],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![Instruction::ConstI32 { dst: 2, val: 24 }],
            terminator: Terminator::Ret { reg: None },
        }],
    );
    assert_eq!(callee_guarded_exclude(&put_long), GUARDED_EXCLUDE_ALL);

    // 2. GuardedAppend (`List<T>.Add`) shape: keeps APPEND eligible, excludes others.
    let list_add = make_fn(
        2,
        vec![
            IrType::Ref,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::Bool,
            IrType::Ref,
            IrType::I64,
            IrType::I32,
        ],
        vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    fg(2, 0, "_count"),
                    fg(3, 0, "_limit"),
                    Instruction::Eq { dst: 4, a: 2, b: 3 },
                ],
                terminator: Terminator::BrCond {
                    cond: 4,
                    true_label: "grow".into(),
                    false_label: "fast".into(),
                },
            },
            BasicBlock {
                label: "grow".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: None },
            },
            BasicBlock {
                label: "fast".into(),
                instructions: vec![
                    fg(5, 0, "_items"),
                    Instruction::ArraySet {
                        arr: 5,
                        idx: 2,
                        val: 1,
                    },
                    Instruction::ConstI64 { dst: 6, val: 1 },
                    Instruction::Add { dst: 7, a: 2, b: 6 },
                    fs(0, 7, "_count"),
                ],
                terminator: Terminator::Ret { reg: None },
            },
        ],
    );
    assert_eq!(callee_guarded_exclude(&list_add) & GUARDED_EXCLUDE_APPEND, 0);
    assert_ne!(
        callee_guarded_exclude(&list_add) & GUARDED_EXCLUDE_INDEX_GET,
        0
    );

    // 3. GuardedIndexGet (`List<T>.get_Item`) shape: keeps INDEX_GET eligible.
    let list_get = make_fn(
        2,
        vec![
            IrType::Ref,
            IrType::I32,
            IrType::I32,
            IrType::Bool,
            IrType::I32,
            IrType::Bool,
            IrType::Ref,
            IrType::I32,
        ],
        vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI32 { dst: 2, val: 0 },
                    Instruction::Lt { dst: 3, a: 1, b: 2 },
                ],
                terminator: Terminator::BrCond {
                    cond: 3,
                    true_label: "oob".into(),
                    false_label: "rhs".into(),
                },
            },
            BasicBlock {
                label: "rhs".into(),
                instructions: vec![fg(4, 0, "_count"), Instruction::Ge { dst: 5, a: 1, b: 4 }],
                terminator: Terminator::BrCond {
                    cond: 5,
                    true_label: "oob".into(),
                    false_label: "ok".into(),
                },
            },
            BasicBlock {
                label: "oob".into(),
                instructions: vec![],
                terminator: Terminator::Throw { reg: 0 },
            },
            BasicBlock {
                label: "ok".into(),
                instructions: vec![
                    fg(6, 0, "_items"),
                    Instruction::ArrayGet {
                        dst: 7,
                        arr: 6,
                        idx: 1,
                    },
                ],
                terminator: Terminator::Ret { reg: Some(7) },
            },
        ],
    );
    assert_eq!(
        callee_guarded_exclude(&list_get) & GUARDED_EXCLUDE_INDEX_GET,
        0
    );
    assert_ne!(callee_guarded_exclude(&list_get) & GUARDED_EXCLUDE_APPEND, 0);

    // 4. GuardedFieldGet (`JsonValue.IsString`) single-block shape: keeps FIELD_GET eligible.
    let is_str = make_fn(
        1,
        vec![IrType::Ref, IrType::I32, IrType::I32, IrType::Bool],
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                fg(1, 0, "_tag"),
                Instruction::ConstI32 { dst: 2, val: 4 },
                Instruction::Eq { dst: 3, a: 1, b: 2 },
            ],
            terminator: Terminator::Ret { reg: Some(3) },
        }],
    );
    assert_eq!(
        callee_guarded_exclude(&is_str) & GUARDED_EXCLUDE_FIELD_GET,
        0
    );

    // 5. GuardedKeyGet (`JsonValue.Get`) shape: keeps KEY_GET eligible.
    let key_get = make_fn(
        2,
        vec![
            IrType::Ref,
            IrType::Str,
            IrType::I32,
            IrType::Ref,
            IrType::Str,
            IrType::Bool,
            IrType::Ref,
            IrType::Ref,
        ],
        vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![fg(2, 0, "_count"), fg(3, 0, "_keys")],
                terminator: Terminator::Br {
                    label: "hdr".into(),
                },
            },
            BasicBlock {
                label: "hdr".into(),
                instructions: vec![Instruction::Lt { dst: 5, a: 2, b: 2 }],
                terminator: Terminator::BrCond {
                    cond: 5,
                    true_label: "body".into(),
                    false_label: "miss".into(),
                },
            },
            BasicBlock {
                label: "body".into(),
                instructions: vec![
                    Instruction::ArrayGet {
                        dst: 4,
                        arr: 3,
                        idx: 2,
                    },
                    Instruction::Eq { dst: 5, a: 4, b: 1 },
                ],
                terminator: Terminator::BrCond {
                    cond: 5,
                    true_label: "hit".into(),
                    false_label: "miss".into(),
                },
            },
            BasicBlock {
                label: "hit".into(),
                instructions: vec![
                    fg(6, 0, "_items"),
                    Instruction::ArrayGet {
                        dst: 7,
                        arr: 6,
                        idx: 2,
                    },
                ],
                terminator: Terminator::Ret { reg: Some(7) },
            },
            BasicBlock {
                label: "miss".into(),
                instructions: vec![],
                terminator: Terminator::Throw { reg: 0 },
            },
        ],
    );
    assert_eq!(callee_guarded_exclude(&key_get) & GUARDED_EXCLUDE_KEY_GET, 0);
}
