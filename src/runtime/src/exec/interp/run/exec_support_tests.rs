//! Tests for interpreter support helpers on hand-built IR.

use super::*;
use crate::zpkg::ir::{BasicBlock, ExceptionEntry, FunctionCold, Instruction, Terminator};
use crate::zpkg::ir::ExecMode;

fn block(label: &str) -> BasicBlock {
    BasicBlock { label: label.to_owned().into(), instructions: Vec::<Instruction>::new(), terminator: Terminator::Ret { reg: None } }
}

fn entry(try_start: &str, try_end: &str, catch_label: &str) -> ExceptionEntry {
    ExceptionEntry {
        try_start: try_start.to_string(),
        try_end: try_end.to_string(),
        catch_label: catch_label.to_string(),
        catch_type: None,
        catch_reg: 0,

    }
}

#[test]
fn find_handler_skips_an_entry_whose_try_end_does_not_resolve() {
    // z42c never emits this shape; the zbc reader produces it for an
    // out-of-range `try_end`. The unresolved first entry must not hide the
    // second one, which covers b0.
    let func = Function::new(crate::zpkg::ir::Function {
        name: "T.f".to_string(),
        param_count: 0,
        ret_type: "void".to_string(),
        exec_mode: ExecMode::Interp,
        blocks: vec![block("b0"), block("b1"), block("b2")],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 1,
        cold: Some(Box::new(FunctionCold {
            exception_table: vec![entry("b0", "block_3", "b1"), entry("b0", "b1", "b2")]
                .into_boxed_slice(),
            ..Default::default()
        })),
        reg_types: Box::new([]),
        block_index: HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: None,
    });
    let block_map: HashMap<String, usize> =
        [("b0", 0), ("b1", 1), ("b2", 2)].into_iter().map(|(l, i)| (l.to_string(), i)).collect();
    let ctx = VmContext::new();
    let found = find_handler(&ctx, &func, 0, &block_map, &rustc_hash::FxHashMap::default(), &Value::I64(1),
        crate::exec::type_param_env::TypeParamEnv::new(&[], None));
    assert_eq!(found, Some(1));
}

#[test]
fn register_pool_unwind_drops_wide_frame_roots_before_reuse() {
    use crate::exec::stack::stack_tests::test_function;

    let ctx = VmContext::new();
    let func = test_function("pool_unwind", &[], Vec::new());
    let collect = || {
        let _pause = crate::threads::safepoint::request_gc_pause(&ctx).unwrap();
        ctx.heap().collect_full();
    };
    let mut caller = Frame::new(&ctx, &[], 8);
    let _caller_guard = enter_frame(&ctx, &func, &mut caller).unwrap();
    let value = ctx.heap().alloc_array(vec![Value::I64(42)]);
    let weak = ctx.heap().make_weak(&value).unwrap();
    let fail = || -> Result<()> {
        let mut child = Frame::new(&ctx, &[], 4096);
        child.regs[4095] = value;
        let _child_guard = enter_frame(&ctx, &func, &mut child)?;
        collect();
        assert!(ctx.heap().upgrade_weak(&weak).is_some());
        anyhow::bail!("unwind wide frame")
    };
    assert_eq!(fail().unwrap_err().to_string(), "unwind wide frame");
    assert_eq!(ctx.exec().frame_stack_depth(), 1);
    collect();
    assert!(ctx.heap().upgrade_weak(&weak).is_none());

    for width in [8, 4096] {
        let mut next = Frame::new(&ctx, &[], width);
        assert!(next.regs.iter().all(|v| matches!(v, Value::Null)));
        let _guard = enter_frame(&ctx, &func, &mut next).unwrap();
        collect();
    }
}
