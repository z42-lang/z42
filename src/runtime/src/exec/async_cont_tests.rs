use super::{resume_continuation_step, ContinuationStep, Suspension};
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Function, Module};
use crate::object::{continuation_next, ObjRef, Value};
use crate::vm::VmContext;
use crate::zpkg::ir::{
    BasicBlock, BuiltinInsn, CallInsn, ExceptionEntry, ExecMode, FunctionCold, Instruction,
    Terminator,
};

fn build_fn(
    name: &str,
    param_count: usize,
    max_reg: u32,
    blocks: Vec<BasicBlock>,
    exceptions: Vec<ExceptionEntry>,
) -> Function {
    let mut def = crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count,
        ret_type: "int".to_string(),
        exec_mode: ExecMode::Interp,
        blocks,
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: param_count as u16,
        params_from: 0xFF,
        max_reg,
        cold: (!exceptions.is_empty()).then(|| {
            Box::new(FunctionCold {
                exception_table: exceptions.into_boxed_slice(),
                ..Default::default()
            })
        }),
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: None,
    };
    def.prepare();
    Function::new(def)
}

fn build_module(functions: Vec<Function>) -> Module {
    let func_index = functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "AsyncContTest".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    )
}

#[test]
fn inner_loop_yields_preserve_outer_continuation_pointer_o1() {
    // Inner(rounds): loops `rounds` times calling `__async_yield` + `__async_suspend`, summing 1..=rounds.
    let inner = build_fn(
        "Demo.Inner",
        1,
        8,
        vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 1, val: 0 }, // sum
                    Instruction::ConstI64 { dst: 2, val: 0 }, // i
                    Instruction::ConstI64 { dst: 3, val: 1 }, // one
                ],
                terminator: Terminator::Br { label: "cond".into() },
            },
            BasicBlock {
                label: "cond".into(),
                instructions: vec![Instruction::Lt { dst: 4, a: 2, b: 0 }],
                terminator: Terminator::BrCond {
                    cond: 4,
                    true_label: "body".into(),
                    false_label: "exit".into(),
                },
            },
            BasicBlock {
                label: "body".into(),
                instructions: vec![
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 5,
                        name: "__async_yield".into(),
                        args: Box::new([]),
                    })),
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 6,
                        name: "__async_suspend".into(),
                        args: Box::new([5]),
                    })),
                    Instruction::Add { dst: 2, a: 2, b: 3 },
                    Instruction::Add { dst: 1, a: 1, b: 2 },
                ],
                terminator: Terminator::Br { label: "cond".into() },
            },
            BasicBlock {
                label: "exit".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(1) },
            },
        ],
        vec![],
    );

    // Outer(): keeps %0 = 100 live across `await Inner(4)` and returns 100 + Inner(4) = 110.
    let outer = build_fn(
        "Demo.Outer",
        0,
        6,
        vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 0, val: 100 },
                Instruction::ConstI64 { dst: 1, val: 4 },
                Instruction::Call(Box::new(CallInsn {
                    dst: 2,
                    func: "Demo.Inner".into(),
                    args: Box::new([1]),
                    method_type_args: Box::new([]),
                })),
                Instruction::Builtin(Box::new(BuiltinInsn {
                    dst: 3,
                    name: "__async_suspend".into(),
                    args: Box::new([2]),
                })),
                Instruction::Add { dst: 4, a: 0, b: 3 },
            ],
            terminator: Terminator::Ret { reg: Some(4) },
        }],
        vec![],
    );

    let m = build_module(vec![inner, outer]);
    let vm = VmContext::new();
    let initial = crate::exec::interp::run::exec_function(&vm, &m, &m.functions[1], &[]).unwrap();
    assert!(matches!(initial, ExecOutcome::Suspended));

    // Chain on first suspend: sentinel -> Inner -> Outer
    let (mut head, initial_outer) = vm.exec().take_async_cont().expect("pending cont");
    let mut yields = 0usize;
    let final_outcome = loop {
        match resume_continuation_step(&vm, &m, head).unwrap() {
            ContinuationStep::Completed(out) => break out,
            ContinuationStep::Yielded { head: next_head } => {
                yields += 1;
                // Verify `Outer`'s continuation block was NOT reallocated — exact same ObjRef!
                let inner_cont = continuation_next(&next_head).expect("inner cont");
                let outer_cont = continuation_next(&inner_cont).expect("outer cont");
                assert!(
                    ObjRef::ptr_eq(&outer_cont, &initial_outer),
                    "O(1) resume invariant: outer continuation must remain untouched in place"
                );
                head = next_head;
            }
        }
    };
    assert_eq!(yields, 3, "4 total yields: 1 on initial call + 3 on resumed steps");
    assert!(matches!(final_outcome, ExecOutcome::Returned(Some(Value::I64(110)))));
}

#[cfg(all(
    feature = "jit",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
#[test]
fn jit_suspend_inside_try_catch_bypasses_catch_and_resumes_cleanly() {
    use crate::components::abi::{
        ComponentInterface, ComponentStatus, InterfaceRef, JitCompilerApi,
    };
    use crate::exec::jit_rt::runtime::{
        frame::JitFrame,
        invoke::{call_entry, NativeOutcome},
    };

    fn ensure_jit(vm: &VmContext) {
        if vm.core().exec().engines.jit_compiler().is_ok() {
            return;
        }
        let desc = unsafe { &*z42_jit::z42_jit_init() };
        let query = desc.query_interface.expect("z42-jit query_interface");
        let mut iface = InterfaceRef::NONE;
        let st = unsafe {
            query(
                core::ptr::null_mut(),
                JitCompilerApi::ID,
                JitCompilerApi::VERSION,
                &mut iface,
            )
        };
        assert!(st == ComponentStatus::OK && !iface.api.is_null());
        let api = unsafe { *iface.api.cast::<JitCompilerApi>() };
        vm.core()
            .exec()
            .engines
            .register_jit_compiler(
                &crate::exec::jit_rt::engine::ENGINE, api, crate::config::runtime_config().jit_config(),
            )
            .expect("register jit compiler");
    }

    // GuardedAsync(): inside a `try` block with a wildcard `catch` returning -999,
    // yields once and returns 42 + 35 = 77. Suspending must return `NativeOutcome::Suspended`
    // (`status = 2`), NEVER entering `catch_blk`!
    let guarded = build_fn(
        "Demo.Guarded",
        0,
        6,
        vec![
            BasicBlock {
                label: "try_blk".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 0, val: 42 },
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 1,
                        name: "__async_yield".into(),
                        args: Box::new([]),
                    })),
                    Instruction::Builtin(Box::new(BuiltinInsn {
                        dst: 2,
                        name: "__async_suspend".into(),
                        args: Box::new([1]),
                    })),
                    Instruction::ConstI64 { dst: 3, val: 35 },
                    Instruction::Add { dst: 4, a: 0, b: 3 },
                ],
                terminator: Terminator::Ret { reg: Some(4) },
            },
            BasicBlock {
                label: "catch_blk".into(),
                instructions: vec![Instruction::ConstI64 { dst: 5, val: -999 }],
                terminator: Terminator::Ret { reg: Some(5) },
            },
        ],
        vec![ExceptionEntry {
            try_start: "try_blk".into(),
            try_end: "catch_blk".into(),
            catch_label: "catch_blk".into(),
            catch_reg: 5,
            catch_type: None,
        }],
    );

    let m = build_module(vec![guarded]);
    let vm = VmContext::new();
    ensure_jit(&vm);
    let rt = crate::exec::jit_rt::state::install(
        &vm,
        &m,
        crate::config::runtime_config().jit_config(),
    )
    .expect("install JIT");
    let entry = rt.resolve_fn_by_id(&vm, 0).expect("compiles Guarded");
    let native_out = unsafe { call_entry(&vm, entry, JitFrame::new(&vm, entry.max_reg, &[])) };
    assert!(
        matches!(native_out, NativeOutcome::Suspended),
        "JIT frame inside try/catch must unwind with status=2, not enter catch handler"
    );
    let resumed = super::block_on_continuation(&vm, &m).expect("resumes to completion");
    assert!(matches!(resumed, ExecOutcome::Returned(Some(Value::I64(77)))));
}

#[test]
fn call_uses_stamp_or_previous_instruction_and_first_argument_only() {
    let regs = [Value::Null, Value::StructRef { idx: 0, frame_id: 1 }];
    let offset = |i: usize| 100 + i as u32;
    let call = Suspension::Call(&[1]);
    assert_eq!(call.resume_info(0, 4, &regs, |_| unreachable!()), (0, true));
    assert_eq!(call.resume_info(u32::MAX, 4, &regs, offset), (103, true));
    for args in [&[][..], &[0, 1], &[2]] {
        assert_eq!(Suspension::Call(args).resume_info(u32::MAX, 0, &regs, offset), (100, false));
    }
    assert_eq!(Suspension::AwaitTask.resume_info(7, 4, &regs, offset), (104, false));
}

#[test]
fn entry_preserves_fatal_status_when_a_resumed_builtin_fails() {
    use crate::exec::{EntryError, invoke_entry};
    let builtin = |dst, name: &str, args: &[u32]| Instruction::Builtin(Box::new(BuiltinInsn {
        dst, name: name.into(), args: args.into(),
    }));
    let function = build_fn("Demo.ResumeFailure", 0, 3, vec![BasicBlock {
        label: "entry".into(),
        instructions: vec![
            builtin(0, "__async_yield", &[]),
            builtin(1, "__async_suspend", &[0]),
            builtin(2, "__test_abi_internal", &[]),
        ],
        terminator: Terminator::Ret { reg: Some(2) },
    }], vec![]);
    let module = build_module(vec![function]);
    let vm = VmContext::new();
    let result = invoke_entry(&vm, &module, ExecMode::Interp, 0, &[], || {});
    let Err(EntryError::Fatal(report)) = result else { panic!("expected a fatal entry error") };
    assert!(report.contains("broken invariant (test)"), "{report}");
    assert!(vm.exec().take_async_cont().is_none());
}

#[test]
fn fatal_boundary_discards_an_unresumable_yield() {
    let vm = VmContext::new();
    super::push_yield_sentinel(&vm).unwrap();
    let _ = crate::exec::stack_guard::fatal_error(&vm, "stop before resume");
    let error = super::block_on_continuation(&vm, &build_module(vec![])).unwrap_err();
    assert!(error.to_string().contains("stop before resume"));
    assert!(!vm.exec().has_async_cont());
    assert!(crate::exec::stack_guard::report(&vm).is_some());
}

#[test]
fn fatal_boundary_rejects_both_interpreter_entry_forms() {
    let vm = VmContext::new();
    let function = build_fn("Demo.Return", 0, 1, vec![BasicBlock {
        label: "entry".into(),
        instructions: vec![Instruction::ConstI64 { dst: 0, val: 5 }],
        terminator: Terminator::Ret { reg: Some(0) },
    }], vec![]);
    let module = build_module(vec![function]);
    let f = &module.functions[0];
    let _ = crate::exec::stack_guard::fatal_error(&vm, "stop before invoke");
    let error = crate::exec::interp::run_returning(&vm, &module, f, &[]).unwrap_err();
    assert!(error.to_string().contains("stop before invoke"));
    assert!(crate::exec::interp::run(&vm, &module, f, &[]).is_err());
}

#[test]
fn blocking_boundary_preserves_managed_throws_but_fatal_wins_over_suspension() {
    use crate::exec::outcome::invoke_blocking;
    let vm = VmContext::new();
    let module = build_module(vec![]);
    let exception = vm.heap().alloc_array(vec![Value::I64(42)]);
    let outcome = invoke_blocking(&vm, &module, || Ok(ExecOutcome::Thrown(exception))).unwrap();
    assert!(matches!(outcome, ExecOutcome::Thrown(value) if value == exception));
    let error = invoke_blocking(&vm, &module, || {
        super::push_yield_sentinel(&vm)?;
        let _ = crate::exec::stack_guard::fatal_error(&vm, "failed during dispatch");
        Ok(ExecOutcome::Suspended)
    }).unwrap_err();
    assert!(error.to_string().contains("failed during dispatch"));
    assert!(!vm.exec().has_async_cont());
}
