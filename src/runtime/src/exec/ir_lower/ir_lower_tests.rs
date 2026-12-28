//! Site-token readers used at IR lowering time.

use super::method_id_at;
use crate::metadata::resolve::ResolvedTokens;
use crate::metadata::Function;
use crate::object::tokens::UNRESOLVED;
use crate::zpkg::ir::{BasicBlock, ExecMode, Terminator};
use std::sync::atomic::AtomicU32;

fn with_call_tokens(tokens: &[u32]) -> Function {
    let f = Function::new(crate::zpkg::ir::Function {
        name: "f".to_string(),
        param_count: 0,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: Vec::new(),
            terminator: Terminator::Ret { reg: None },
        }],
        is_static: true,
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
    });
    let _ = f.resolved.set(Box::new(ResolvedTokens {
        method_tokens: tokens.iter().map(|&t| AtomicU32::new(t)).collect(),
        block_offsets: Box::from([0]),
        site_index: (0..tokens.len() as u32).collect::<Vec<_>>().into_boxed_slice(),
        ..Default::default()
    }));
    f
}

/// Every bound `Call` token bakes as is — entry-module indices and lazily loaded
/// functions' `FnId`s are one id space with the JIT's slots.
#[test]
fn method_id_at_bakes_every_bound_token() {
    let f = with_call_tokens(&[3, 9, 10, UNRESOLVED]);
    assert_eq!(method_id_at(&f, 0, 0), 3);
    assert_eq!(method_id_at(&f, 0, 1), 9);
    assert_eq!(method_id_at(&f, 0, 2), 10);
    assert_eq!(method_id_at(&f, 0, 3), UNRESOLVED);
    assert_eq!(method_id_at(&f, 0, 4), UNRESOLVED, "no such site");
}
