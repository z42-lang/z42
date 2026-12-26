use std::borrow::Cow;
use super::SuspendLiveness;
use crate::zpkg::ir::{
    BasicBlock, BuiltinInsn, CallInsn, ExceptionEntry, ExecMode, Function as IrFunction,
    FunctionCold, Instruction, Terminator,
};

fn blank_fn(param_count: usize, is_static: bool, blocks: Vec<BasicBlock>) -> IrFunction {
    let mut f = IrFunction {
        name: "Test.AsyncFn".into(),
        param_count,
        ret_type: "i64".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks,
        is_static,
        visibility: 0,
        method_flags: 0,
        min_arg: param_count as u16,
        params_from: 0xff,
        max_reg: 0,
        cold: None,
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    };
    f.prepare();
    f
}

#[test]
fn captures_only_registers_live_across_suspend_and_preserves_sret_and_catch_edges() {
    // r0 = sret StructRef, r1 = live across suspend, r2 = dead after call,
    // r3 = raw call dst, r4 = suspend dst, r5 = catch-live local, r6 = catch_reg
    let b_try = BasicBlock {
        label: Cow::Borrowed("try_start"),
        instructions: vec![
            Instruction::ConstI64 { dst: 1, val: 10 },
            Instruction::ConstI64 { dst: 2, val: 99 },
            Instruction::ConstI64 { dst: 5, val: 77 },
            Instruction::Call(Box::new(CallInsn {
                dst: 3,
                func: "Callee".into(),
                args: Box::new([2]),
                method_type_args: Box::new([]),
            })),
            Instruction::Builtin(Box::new(BuiltinInsn {
                dst: 4,
                name: "__async_suspend".into(),
                args: Box::new([3]),
            })),
            // Overwrite r5 after another throwing call so catch liveness must keep r5 alive at suspend!
            Instruction::Call(Box::new(CallInsn {
                dst: 3,
                func: "MayThrow".into(),
                args: Box::new([4]),
                method_type_args: Box::new([]),
            })),
            Instruction::ConstI64 { dst: 5, val: 0 },
            // StructCopy reads r0 (sret) in-place rather than redefining it.
            Instruction::StructCopy { dst: 0, src: 1, size: 16 },
        ],
        terminator: Terminator::Br { label: Cow::Borrowed("try_end") },
    };
    let b_end = BasicBlock {
        label: Cow::Borrowed("try_end"),
        instructions: vec![],
        terminator: Terminator::Ret { reg: None },
    };
    let b_catch = BasicBlock {
        label: Cow::Borrowed("catch_blk"),
        instructions: vec![],
        terminator: Terminator::Ret { reg: Some(5) },
    };

    let mut f = blank_fn(1, true, vec![b_try, b_end, b_catch]);
    f.cold = Some(Box::new(FunctionCold {
        exception_table: Box::new([ExceptionEntry {
            try_start: "try_start".to_string(),
            try_end: "try_end".to_string(),
            catch_label: "catch_blk".to_string(),
            catch_type: None,
            catch_reg: 6,
        }]),
        ..Default::default()
    }));
    f.prepare();

    let lv = SuspendLiveness::compute(&f);
    // At block 0, instr 4 (`__async_suspend`):
    // - r0 (sret used by StructCopy) is LIVE
    // - r1 (used by StructCopy) is LIVE
    // - r2 (only used before suspend) is DEAD
    // - r3 (overwritten after suspend) is DEAD
    // - r4 (dst of __async_suspend) is EXCLUDED
    // - r5 (live via catch_blk exception edge before post-throw overwrite) is LIVE
    // - r6 (catch_reg killed at catch_blk entry) is DEAD
    assert_eq!(lv.live_after(0, 4), &[0, 1, 5]);
}

#[test]
fn instance_method_pins_receiver_reg_zero() {
    let b0 = BasicBlock {
        label: Cow::Borrowed("entry"),
        instructions: vec![
            Instruction::Builtin(Box::new(BuiltinInsn {
                dst: 2,
                name: "__await_task".into(),
                args: Box::new([1]),
            })),
        ],
        terminator: Terminator::Ret { reg: Some(2) },
    };
    let f = blank_fn(2, false, vec![b0]);
    let lv = SuspendLiveness::compute(&f);
    assert_eq!(lv.live_after(0, 0), &[0]);
}

#[test]
fn preserves_suspend_dst_when_live_in_catch_handler() {
    // Models `x = await FailingAsync()` after IrCopyProp retargets suspend dst directly into `x` (r1),
    // while the enclosing `catch` handler still reads `x`'s pre-await value on exception.
    let b_try = BasicBlock {
        label: Cow::Borrowed("try_start"),
        instructions: vec![
            Instruction::ConstI64 { dst: 1, val: 42 },
            Instruction::Call(Box::new(CallInsn {
                dst: 2,
                func: "FailingAsync".into(),
                args: Box::new([]),
                method_type_args: Box::new([]),
            })),
            Instruction::Builtin(Box::new(BuiltinInsn {
                dst: 1,
                name: "__async_suspend".into(),
                args: Box::new([2]),
            })),
        ],
        terminator: Terminator::Br { label: Cow::Borrowed("try_end") },
    };
    let b_end = BasicBlock {
        label: Cow::Borrowed("try_end"),
        instructions: vec![],
        terminator: Terminator::Ret { reg: Some(1) },
    };
    let b_catch = BasicBlock {
        label: Cow::Borrowed("catch_blk"),
        instructions: vec![],
        terminator: Terminator::Ret { reg: Some(1) },
    };

    let mut f = blank_fn(0, true, vec![b_try, b_end, b_catch]);
    f.cold = Some(Box::new(FunctionCold {
        exception_table: Box::new([ExceptionEntry {
            try_start: "try_start".to_string(),
            try_end: "try_end".to_string(),
            catch_label: "catch_blk".to_string(),
            catch_type: None,
            catch_reg: 3,
        }]),
        ..Default::default()
    }));
    f.prepare();

    let lv = SuspendLiveness::compute(&f);
    assert_eq!(lv.live_after(0, 2), &[1]);
}

#[test]
fn compute_for_does_not_load_lazy_sidecar() {
    use std::sync::Arc;
    let b0 = BasicBlock {
        label: Cow::Borrowed("entry"),
        instructions: vec![
            Instruction::ConstI32 { dst: 0, val: 1 },
            Instruction::Call(Box::new(CallInsn {
                dst: 1,
                func: Arc::from("Foo.Bar$0"),
                args: Box::new([]),
                method_type_args: Box::new([]),
            })),
        ],
        terminator: Terminator::Ret { reg: Some(0) },
    };
    let mut ir = blank_fn(0, true, vec![b0]);
    ir.prepare();

    let sidecar = Arc::new(crate::zpkg::reader::LazySidecar::from_zpkg_path(
        std::path::PathBuf::from("/nonexistent/should_not_open.zsym"),
        [0x77; 16],
        vec![("Test".into(), 1)],
    ));
    let mut func = crate::metadata::Function::new(ir);
    func.set_lazy_debug(Arc::clone(&sidecar), 0);

    let lv = SuspendLiveness::compute_for(&func);
    assert_eq!(lv.live_after(0, 1), &[0]);
    assert!(
        !sidecar.is_loaded(),
        "SuspendLiveness::compute_for must not trigger lazy .zsym loading"
    );
}

