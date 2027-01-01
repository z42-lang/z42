//! Compile-time pre-filtering of direct call sites that can never satisfy
//! [`z42_rs::engine::append::GuardedAppend`],
//! [`z42_rs::engine::index_get::GuardedIndexGet`],
//! [`z42_rs::engine::guarded_field::GuardedFieldGet`], or
//! [`z42_rs::engine::guarded_key::GuardedKeyGet`].
//!
//! Every predicate below is a strict necessary condition of the corresponding
//! `Guarded*::from_ir` recognizer so valid guarded callees are never excluded,
//! while ordinary 1-arg and 2-arg methods avoid ~1 KiB of dead inline IC blocks
//! per direct call site in `z42-jit`.

use z42_rs::engine::ir::{
    GUARDED_EXCLUDE_ALL, GUARDED_EXCLUDE_APPEND, GUARDED_EXCLUDE_FIELD_GET,
    GUARDED_EXCLUDE_INDEX_GET, GUARDED_EXCLUDE_KEY_GET,
};

use crate::metadata::Function;
use crate::zpkg::{BasicBlock, Instruction, IrType, Terminator};

/// Compute the [`IrCallSite::guarded_exclude`] bitmask for a known direct `callee`.
pub(crate) fn callee_guarded_exclude(callee: &Function) -> u8 {
    let ir = callee.body();
    if callee.method_flags != 0
        || !ir.exception_table().is_empty()
        || ir.blocks.is_empty()
        || crate::exec::forward::integer_leaf(callee).is_some()
    {
        return GUARDED_EXCLUDE_ALL;
    }
    match ir.param_count {
        1 => {
            let mut mask =
                GUARDED_EXCLUDE_APPEND | GUARDED_EXCLUDE_INDEX_GET | GUARDED_EXCLUDE_KEY_GET;
            if !may_match_guarded_field_get(&ir.blocks) {
                mask |= GUARDED_EXCLUDE_FIELD_GET;
            }
            mask
        }
        2 => {
            let mut mask = GUARDED_EXCLUDE_FIELD_GET;
            if !may_match_guarded_append(&ir.blocks) {
                mask |= GUARDED_EXCLUDE_APPEND;
            }
            if !may_match_guarded_index_get(&ir.blocks, &ir.reg_types) {
                mask |= GUARDED_EXCLUDE_INDEX_GET;
            }
            if !may_match_guarded_key_get(&ir.blocks) {
                mask |= GUARDED_EXCLUDE_KEY_GET;
            }
            mask
        }
        _ => GUARDED_EXCLUDE_ALL,
    }
}

fn may_match_guarded_append(blocks: &[BasicBlock]) -> bool {
    if blocks.len() < 2 {
        return false;
    }
    let b0 = &blocks[0];
    if !matches!(b0.terminator, Terminator::BrCond { .. }) {
        return false;
    }
    let [Instruction::FieldGet(f1), Instruction::FieldGet(f2), Instruction::Eq { .. }] =
        b0.instructions.as_slice()
    else {
        return false;
    };
    if f1.obj != 0 || f2.obj != 0 {
        return false;
    }
    blocks[1..].iter().any(|b| {
        matches!(b.terminator, Terminator::Ret { reg: None })
            && matches!(
                b.instructions.as_slice(),
                [
                    Instruction::FieldGet(fa),
                    Instruction::ArraySet { val: 1, .. },
                    Instruction::ConstI64 { val: 1, .. },
                    Instruction::Add { .. },
                    Instruction::FieldSet(fw),
                ] if fa.obj == 0 && fw.obj == 0
            )
    })
}

fn may_match_guarded_index_get(blocks: &[BasicBlock], reg_types: &[IrType]) -> bool {
    if blocks.len() < 3
        || !matches!(
            reg_types.get(1),
            Some(IrType::I8 | IrType::I16 | IrType::I32 | IrType::I64)
        )
    {
        return false;
    }
    let b0 = &blocks[0];
    if !matches!(b0.terminator, Terminator::BrCond { .. })
        || !(2..=3).contains(&b0.instructions.len())
    {
        return false;
    }
    blocks[1..].iter().any(|b| {
        matches!(b.terminator, Terminator::Ret { reg: Some(_) })
            && matches!(
                b.instructions.as_slice(),
                [Instruction::FieldGet(fg), Instruction::ArrayGet { idx: 1, .. }] if fg.obj == 0
            )
    })
}

fn may_match_guarded_key_get(blocks: &[BasicBlock]) -> bool {
    if blocks.len() < 4 {
        return false;
    }
    if !blocks[0]
        .instructions
        .iter()
        .any(|i| matches!(i, Instruction::FieldGet(fg) if fg.obj == 0))
    {
        return false;
    }
    blocks[1..].iter().any(|b| {
        matches!(b.terminator, Terminator::Ret { reg: Some(_) })
            && matches!(
                b.instructions.as_slice(),
                [Instruction::FieldGet(fg), Instruction::ArrayGet { .. }] if fg.obj == 0
            )
            || (matches!(b.terminator, Terminator::Ret { reg: Some(_) })
                && matches!(b.instructions.as_slice(), [Instruction::ArrayGet { .. }]))
    })
}

fn may_match_guarded_field_get(blocks: &[BasicBlock]) -> bool {
    let b0 = &blocks[0];
    if matches!(b0.terminator, Terminator::Ret { reg: Some(_) }) {
        return matches!(
            b0.instructions.as_slice(),
            [
                Instruction::FieldGet(fg),
                Instruction::ConstI32 { .. } | Instruction::ConstI64 { .. },
                Instruction::Eq { .. } | Instruction::Ne { .. },
            ] if fg.obj == 0
        );
    }
    if blocks.len() < 3
        || !matches!(b0.terminator, Terminator::BrCond { .. })
        || !matches!(
            b0.instructions.as_slice(),
            [
                Instruction::FieldGet(fg),
                Instruction::ConstI32 { .. } | Instruction::ConstI64 { .. },
                Instruction::Eq { .. } | Instruction::Ne { .. },
            ] if fg.obj == 0
        )
    {
        return false;
    }
    blocks[1..].iter().any(|b| {
        matches!(b.terminator, Terminator::Ret { reg: Some(_) })
            && matches!(
                b.instructions.as_slice(),
                [Instruction::FieldGet(fg)]
                    | [
                        Instruction::FieldGet(fg),
                        Instruction::ConstI32 { val: 0, .. }
                            | Instruction::ConstI64 { val: 0, .. },
                        Instruction::Ne { .. },
                    ] if fg.obj == 0
            )
    })
}

#[cfg(test)]
#[path = "guarded_filter_tests.rs"]
mod guarded_filter_tests;
