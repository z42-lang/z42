//! The VM's JIT across threads: compiled code and the tiering entry points work
//! on any thread of the VM, each thread passing its own `VmContext` as the
//! context parameter.

use std::sync::atomic::Ordering;

use super::test_support::{
    call_fn, compiled_code_addr, default_config, engine_handle, install, install_with_threshold,
    invoke_baseline, is_compiled, resolve_id, resolve_id_tiered, slot_probe, thread_handle,
    tier_api,
};
use crate::exec::args::CallArgs;
use crate::exec::frames::VmFrame;
use crate::exec::outcome::ExecOutcome;
use crate::exec::services::{abi_to_val, encode_call_args, val_to_abi};
use crate::exec::TierTarget;
use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;
use crate::zpkg::ir::ExecMode;
use crate::zpkg::ir::{BasicBlock, CallInsn, Instruction, Terminator};
use z42_abi::types::AbiExecOutcome;
use z42_jit::test_hooks::helpers::TestFrame;

fn func(name: &str, instructions: Vec<Instruction>, terminator: Terminator) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.into(),
        param_count: 0,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![BasicBlock { label: "entry".into(), instructions, terminator }],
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
    })
}

/// `return <val>;`
fn returns(name: &str, val: i64) -> Function {
    func(name, vec![Instruction::ConstI64 { dst: 0, val }], Terminator::Ret { reg: Some(0) })
}

/// `throw <val>;`
fn throws(name: &str, val: i64) -> Function {
    func(name, vec![Instruction::ConstI64 { dst: 0, val }], Terminator::Throw { reg: 0 })
}

/// `callee(); return;` — the call binds by name at run time.
fn calls(name: &str, callee: &str) -> Function {
    func(
        name,
        vec![Instruction::Call(Box::new(CallInsn {
            dst: 0,
            func: callee.into(),
            args: Vec::new().into_boxed_slice(),
            method_type_args: Box::default(),
        }))],
        Terminator::Ret { reg: None },
    )
}

fn module_of(functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "M".into(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    )
}

fn compiled_here(vm: &VmContext) -> u64 {
    vm.counters().jit_methods_compiled.load(Ordering::Relaxed)
}

#[test]
fn every_context_of_a_vm_sees_the_same_jit() {
    let module = module_of(vec![returns("f", 1)]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, default_config()).expect("install");
    let w = VmContext::new_with_core(vm.core_arc());
    assert!(std::ptr::eq(
        tier_api(&w).expect("worker sees the JIT"),
        tier_api(&vm).unwrap()
    ));
    assert!(std::ptr::eq(
        install(&w, &module, default_config()).expect("reinstall is a no-op"),
        rt
    ));
    let other = module_of(vec![returns("g", 2)]);
    assert!(install(&w, &other, default_config()).is_err(), "one JIT per VM");
}

#[test]
fn a_context_older_than_the_install_picks_the_jit_up_at_its_next_entry() {
    let module = module_of(vec![returns("f", 5)]);
    let vm = VmContext::new();
    let w = VmContext::new_with_core(vm.core_arc());
    install(&vm, &module, default_config()).expect("install");
    assert!(tier_api(&w).is_none(), "not until its next bottom frame push");
    let regs: Vec<Value> = Vec::new();
    crate::exec::push_frame(&w, VmFrame::new(&module.functions[0], &regs));
    w.exec().pop_frame();
    assert!(std::ptr::eq(
        tier_api(&w).expect("picked up"),
        tier_api(&vm).unwrap()
    ));
}

#[test]
fn function_compiled_on_one_thread_runs_natively_on_another() {
    let module = module_of(vec![returns("f", 42)]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    assert!(resolve_id(&vm, 0), "compiles on the main thread");
    let code = compiled_code_addr(&vm, 0);
    assert_ne!(code, 0);
    assert_eq!(compiled_here(&vm), 1);
    std::thread::scope(|s| {
        s.spawn(|| {
            let w = VmContext::new_with_core(vm.core_arc());
            assert!(
                resolve_id_tiered(&w, 0),
                "already compiled: a hit, no tier counting"
            );
            assert_eq!(compiled_code_addr(&w, 0), code, "the main thread's code");
            match call_fn(&w, &module, &module.functions[0], &[]).unwrap() {
                ExecOutcome::Returned(Some(Value::I64(42))) => {}
                ExecOutcome::Returned(v) => panic!("unexpected return {v:?}"),
                ExecOutcome::Thrown(exc) => panic!("threw {exc:?}"),
                ExecOutcome::Suspended => panic!("unexpected suspend"),
            }
            assert_eq!(compiled_here(&w), 0, "nothing compiled on the worker");
            assert_eq!(
                w.exec().frame_stack_depth(),
                0,
                "the native frame was pushed on and popped off the worker's stack"
            );
        })
        .join()
        .expect("worker");
    });
    assert_eq!(
        vm.core().diagnostics().snapshot(vm.core().threads()).jit_methods_compiled,
        1,
        "compiled exactly once VM-wide"
    );
}

#[test]
fn worker_reaching_the_tier_threshold_compiles_in_thread() {
    let module = module_of(vec![calls("A", "B"), returns("B", 7)]);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 2);
    crate::metadata::resolve::resolve_function_tokens(
        &module.functions[0],
        &module,
        &vm.resolve_services(),
    );
    std::thread::scope(|s| {
        s.spawn(|| {
            let w = VmContext::new_with_core(vm.core_arc());
            for _ in 0..3 {
                let r = invoke_baseline(&w, &module, &module.functions[0], &[]);
                assert!(matches!(r, Ok(ExecOutcome::Returned(_))), "{r:?}");
            }
            assert_eq!(compiled_here(&w), 1, "B compiled on the worker");
            assert_eq!(
                w.counters().jit_native_from_interp.load(Ordering::Relaxed),
                2,
                "calls 2 and 3 ran natively"
            );
            assert_eq!(slot_probe(&w, 1), (2, false));
        })
        .join()
        .expect("worker");
    });
    assert_eq!(compiled_here(&vm), 0, "nothing compiled on the main thread");
    assert!(is_compiled(&vm, 1), "the main thread sees the worker's code");
}

#[test]
fn exception_thrown_in_jit_code_on_a_worker_stays_on_the_worker() {
    let module = module_of(vec![throws("f", 13)]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    assert!(resolve_id(&vm, 0), "compiles");
    std::thread::scope(|s| {
        s.spawn(|| {
            let w = VmContext::new_with_core(vm.core_arc());
            assert!(resolve_id(&w, 0), "compiled");
            let outcome = call_fn(&w, &module, &module.functions[0], &[]).unwrap();
            assert!(matches!(outcome, ExecOutcome::Thrown(Value::I64(13))), "pending on the worker");
            assert_eq!(w.exec().frame_stack_depth(), 0, "unwound");
        })
        .join()
        .expect("worker");
    });
    assert!(vm.exec().peek_exception().is_none(), "the main thread's pending slot is untouched");
}

#[test]
fn compiled_prologue_checks_the_running_threads_stack_limit() {
    let module = module_of(vec![returns("f", 1), calls("r", "r")]);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    let main_limit = crate::exec::stack_guard::limit();
    let core = vm.core_arc();
    let f_ptr = &module.functions[0] as *const Function as usize;
    let r_ptr = &module.functions[1] as *const Function as usize;
    let m_ptr = &module as *const Module as usize;
    let (stored, own, forced, deep) = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || {
            let w = VmContext::new_with_core(core);
            // SAFETY: `module` lives on the parent stack until `join` completes.
            let module = unsafe { &*(m_ptr as *const Module) };
            let f_func = unsafe { &*(f_ptr as *const Function) };
            let r_func = unsafe { &*(r_ptr as *const Function) };
            assert!(resolve_id(&w, 0), "compiled");
            assert!(matches!(
                call_fn(&w, module, f_func, &[]).unwrap(),
                ExecOutcome::Returned(Some(Value::I64(1)))
            ));
            let stored = w.exec().stack_limit_for_test();
            // Under an outer frame (so no bottom push resets it), a limit above every
            // stack address makes the prologue report an overflow.
            let regs: Vec<Value> = Vec::new();
            crate::exec::push_frame(&w, VmFrame::new(f_func, &regs));
            w.exec().force_stack_overflow_for_test();
            let forced = matches!(
                call_fn(&w, module, f_func, &[]).unwrap(),
                ExecOutcome::Thrown(Value::Str(s)) if s.as_str().contains("stack overflow")
            );
            w.exec().pop_frame();
            // Unbounded recursion on this thread's 8 MiB stack stops at its own limit.
            assert!(resolve_id(&w, 1), "compiled recursion");
            let deep = match call_fn(&w, module, r_func, &[]).unwrap() {
                ExecOutcome::Thrown(Value::Str(message)) => message.to_string(),
                other => panic!("missing overflow, got {other:?}"),
            };
            (stored, crate::exec::stack_guard::limit(), forced, deep)
        })
        .expect("spawn")
        .join()
        .expect("worker");
    assert_eq!(stored, own, "the worker's context carries the worker's limit");
    assert_ne!(stored, main_limit, "not the main thread's");
    assert!(forced, "the prologue compares against the context's limit");
    assert!(deep.contains("stack overflow"), "{deep}");
}

#[test]
fn explicit_configs_drive_independent_vm_tier_thresholds() {
    let fast_config = crate::config::RuntimeConfig::from_getter(|key| match key {
        "Z42_JIT_THRESHOLD" => Some("1".to_string()),
        _ => None,
    })
    .jit_config();
    let slow_config = crate::config::RuntimeConfig::from_getter(|key| match key {
        "Z42_JIT_THRESHOLD" => Some("3".to_string()),
        _ => None,
    })
    .jit_config();
    let fast_module = module_of(vec![returns("f", 7)]);
    let slow_module = module_of(vec![returns("f", 7)]);
    let fast = VmContext::new();
    let slow = VmContext::new();
    install(&fast, &fast_module, fast_config).unwrap();
    install(&slow, &slow_module, slow_config).unwrap();
    assert!(resolve_id_tiered(&fast, 0));
    assert!(!resolve_id_tiered(&slow, 0));
    assert!(!resolve_id_tiered(&slow, 0));
    assert_eq!(compiled_here(&fast), 1);
    assert_eq!(compiled_here(&slow), 0);
    assert!(resolve_id_tiered(&slow, 0));
    assert!(matches!(
        call_fn(&slow, &slow_module, &slow_module.functions[0], &[]).unwrap(),
        ExecOutcome::Returned(Some(Value::I64(7)))
    ));
    assert_eq!(compiled_here(&slow), 1);
}

#[test]
fn reinstall_keeps_the_published_config_and_tier() {
    let config = crate::config::RuntimeConfig::from_getter(|key| match key {
        "Z42_JIT_THRESHOLD" => Some("3".to_string()),
        _ => None,
    })
    .jit_config();
    let module = module_of(vec![returns("f", 9)]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, config).unwrap();
    let mut later = config;
    later.threshold = 1;
    assert!(std::ptr::eq(rt, install(&vm, &module, later).unwrap()));
    assert!(!resolve_id_tiered(&vm, 0));
    assert!(!resolve_id_tiered(&vm, 0));
    assert!(resolve_id_tiered(&vm, 0));
    assert_eq!(compiled_here(&vm), 1);
}

#[test]
fn explicit_mixed_entry_config_counts_before_compiling() {
    let config = crate::config::RuntimeConfig::from_getter(|key| match key {
        "Z42_JIT_THRESHOLD" => Some("10".to_string()),
        "Z42_JIT_INTERP_TIERUP" => Some("2".to_string()),
        "Z42_OSR_THRESHOLD" => Some("7".to_string()),
        _ => None,
    })
    .jit_config();
    let module = module_of(vec![returns("f", 11)]);
    let vm = VmContext::new();
    install(&vm, &module, config).unwrap();
    let tier = tier_api(&vm).unwrap();
    assert_eq!(tier.osr_threshold, 7);
    assert!(tier
        .invoke(&vm, TierTarget::Existing(&module.functions[0]), CallArgs::Values(&[]), &[])
        .is_none());
    assert_eq!(compiled_here(&vm), 0);
    let outcome = tier
        .invoke(&vm, TierTarget::Existing(&module.functions[0]), CallArgs::Values(&[]), &[])
        .unwrap()
        .unwrap();
    assert!(matches!(outcome, ExecOutcome::Returned(Some(Value::I64(11)))));
    assert_eq!(compiled_here(&vm), 1);
}

#[test]
fn jit_mk_clos_strict_limit_boundaries() {
    crate::exec::exception::tests::check_closure_limits(
        || module_of(vec![returns("Entry.F$0", 1)]),
        |vm, module| {
            install(vm, module, default_config()).expect("install");
        },
        |vm, _, captures| {
            let mut frame = TestFrame::new(3, &[val_to_abi(Value::I64(29))]);
            let token = std::sync::atomic::AtomicU32::new(0);
            let status = unsafe {
                z42_jit::test_hooks::helpers::jit_mk_clos(
                    &mut frame,
                    thread_handle(vm),
                    0,
                    0,
                    "Entry.F$0",
                    (&token as *const std::sync::atomic::AtomicU32).cast(),
                    captures,
                )
            };
            let thrown = vm.exec().take_exception();
            assert_eq!(status, u8::from(thrown.is_some()));
            (abi_to_val(frame.regs()[0]), thrown)
        },
    );
}

#[test]
fn mixed_entry_rejects_missing_register_before_entering_native_code() {
    let module = module_of(vec![func(
        "f",
        vec![Instruction::ConstI64 { dst: 2, val: 11 }],
        Terminator::Ret { reg: Some(2) },
    )]);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    assert!(resolve_id(&vm, 0), "compiled");
    let tier = tier_api(&vm).unwrap();
    let before = vm.counters().jit_native_from_interp.load(Ordering::Relaxed);
    for args in [
        CallArgs::Registers { regs: &[], indices: &[3] },
        CallArgs::Receiver { receiver: Value::Null, regs: &[], indices: &[3] },
    ] {
        let result = tier.invoke(&vm, TierTarget::Site(0), args, &[]).expect("compiled site");
        let error = result.err().expect("invalid register must fail");
        assert!(error.to_string().contains("undefined register %3"), "{error}");
    }
    assert_eq!(vm.counters().jit_native_from_interp.load(Ordering::Relaxed), before);
    assert!(vm.exec().take_exception().is_none());
}

#[test]
fn native_argument_failure_bypasses_managed_catches() {
    let module = module_of(vec![returns("f", 11)]);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    assert!(resolve_id(&vm, 0), "compiled");
    let abi_args = encode_call_args(CallArgs::Registers { regs: &[], indices: &[3] });
    let status = unsafe {
        z42_jit::test_hooks::helpers::call_with_args(
            engine_handle(&vm),
            thread_handle(&vm),
            0,
            &abi_args,
        )
    };
    assert_eq!(status, 4);
    assert!(crate::exec::stack_guard::is_fatal(&vm));
    let Some(Value::Str(text)) = vm.exec().take_exception() else { panic!() };
    assert!(text.contains("undefined register %3"), "{text}");
}

#[test]
fn cold_indirect_call_preserves_throw_and_rejects_invalid_arguments() {
    use crate::object::tokens::FnId;
    let module = module_of(vec![returns("ok", 11), throws("fail", 42)]);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, u32::MAX);
    let mut frame = TestFrame::new(2, &[]);
    for (id, indices) in [(0, &[][..]), (1, &[][..]), (0, &[99][..])] {
        frame.regs_mut()[0] = val_to_abi(Value::FuncRef(FnId(id)));
        frame.regs_mut()[1] = val_to_abi(Value::I64(7));
        let status = unsafe {
            z42_jit::test_hooks::helpers::jit_call_indirect(
                &mut frame,
                thread_handle(&vm),
                1,
                0,
                indices,
                0,
            )
        };
        if !indices.is_empty() {
            assert_eq!(status, 1);
            assert!(crate::exec::stack_guard::is_fatal(&vm));
            let Some(Value::Str(text)) = vm.exec().take_exception() else { panic!() };
            assert!(text.contains("undefined register %99"), "{text}");
        } else if id == 1 {
            assert_eq!(status, 1);
            assert!(!crate::exec::stack_guard::is_fatal(&vm));
            assert!(matches!(vm.exec().take_exception(), Some(Value::I64(42))));
        } else {
            assert_eq!(status, 0);
            assert!(matches!(abi_to_val(frame.regs()[1]), Value::I64(11)));
            continue;
        }
        assert!(matches!(abi_to_val(frame.regs()[1]), Value::I64(7)));
    }
}

#[test]
fn fallback_preserves_struct_slot_only_on_suspension() {
    let module = module_of(vec![returns("f", 1)]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).unwrap();
    let mut regs = [
        val_to_abi(Value::StructRef { idx: 5, frame_id: 9 }),
        val_to_abi(Value::I64(7)),
    ];
    for dst in [0, 1] {
        let status = unsafe {
            z42_jit::test_hooks::helpers::store_abi_outcome(
                engine_handle(&vm),
                thread_handle(&vm),
                &mut regs,
                dst,
                AbiExecOutcome::SUSPENDED,
            )
        };
        assert_eq!(status, z42_jit::test_hooks::helpers::JIT_STATUS_SUSPEND);
    }
    assert!(matches!(abi_to_val(regs[0]), Value::StructRef { idx: 5, frame_id: 9 }));
    assert!(matches!(abi_to_val(regs[1]), Value::Null));
    let status = unsafe {
        z42_jit::test_hooks::helpers::store_abi_outcome(
            engine_handle(&vm),
            thread_handle(&vm),
            &mut regs,
            0,
            AbiExecOutcome::VOID,
        )
    };
    assert_eq!(status, 0);
    assert!(matches!(abi_to_val(regs[0]), Value::Null));
}

#[test]
fn fallback_internal_error_is_not_a_managed_throw() {
    let module = module_of(vec![returns("f", 1)]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).unwrap();
    let mut regs = [val_to_abi(Value::I64(7))];
    let fatal = crate::exec::stack_guard::fatal_error(&vm, "invalid call frame");
    vm.exec().set_exception(Value::Str(fatal.to_string().into()));
    let status = unsafe {
        z42_jit::test_hooks::helpers::store_abi_outcome(
            engine_handle(&vm),
            thread_handle(&vm),
            &mut regs,
            0,
            AbiExecOutcome::INTERNAL_ERROR,
        )
    };
    assert_eq!(status, 4);
    assert!(crate::exec::stack_guard::is_fatal(&vm));
    assert!(matches!(abi_to_val(regs[0]), Value::I64(7)));
    let Some(Value::Str(text)) = vm.exec().take_exception() else { panic!() };
    assert!(text.contains("invalid call frame"), "{text}");
}

#[test]
fn invalid_dispatch_targets_are_internal_but_null_calls_are_managed() {
    use z42_jit::test_hooks::helpers::{jit_call_indirect, jit_vcall};
    let module = super::forward_cross_tests::module_of(vec![returns("f", 11)]);
    for virtual_call in [false, true] {
        for (receiver, register, fatal) in [
            (Value::Null, 0, false),
            (Value::I64(7), 0, true),
            (Value::Null, 99, true),
        ] {
            let vm = VmContext::new();
            install_with_threshold(&vm, &module, u32::MAX);
            let mut frame = TestFrame::new(2, &[val_to_abi(receiver), val_to_abi(Value::I64(42))]);
            let status = unsafe {
                if virtual_call {
                    jit_vcall(
                        &mut frame,
                        thread_handle(&vm),
                        1,
                        register,
                        "Missing",
                        &[],
                        std::ptr::null(),
                        0,
                    )
                } else {
                    jit_call_indirect(&mut frame, thread_handle(&vm), 1, register, &[], 0)
                }
            };
            assert_eq!(status, if fatal { 4 } else { 1 });
            assert!(matches!(abi_to_val(frame.regs()[1]), Value::I64(42)));
            assert_eq!(
                crate::exec::stack_guard::is_fatal(&vm),
                fatal,
                "virtual={virtual_call}, register={register}"
            );
            let exception = vm.exec().take_exception().expect("pending failure");
            if !fatal {
                assert!(matches!(
                    exception,
                    Value::Object(obj) if obj.type_desc().name == "Std.NullReferenceException"
                ));
            } else if register == 99 {
                assert!(matches!(
                    exception,
                    Value::Str(text) if text.contains("undefined register %99")
                ));
            }
        }
    }
}

#[test]
fn jit_mk_clos_invalid_capture_is_internal_and_preserves_destination() {
    let module = super::forward_cross_tests::module_of(vec![returns("f", 11)]);
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, u32::MAX);
    let mut frame = TestFrame::new(1, &[val_to_abi(Value::I64(42))]);
    let status = unsafe {
        z42_jit::test_hooks::helpers::jit_mk_clos(
            &mut frame,
            thread_handle(&vm),
            0,
            0,
            "f",
            std::ptr::null(),
            &[99],
        )
    };
    assert_eq!(status, 4);
    assert!(matches!(abi_to_val(frame.regs()[0]), Value::I64(42)));
    assert!(crate::exec::stack_guard::is_fatal(&vm));
    assert!(matches!(
        vm.exec().take_exception(),
        Some(Value::Str(text)) if text.contains("undefined register %99")
    ));
}

#[cfg(feature = "interp")]
fn suspend_op(name: &str) -> Instruction {
    Instruction::Builtin(Box::new(crate::zpkg::ir::BuiltinInsn {
        name: name.into(),
        dst: 1,
        args: Box::new([0]),
    }))
}

#[cfg(feature = "interp")]
fn capture_pending_call(vm: &VmContext, frame: &mut TestFrame, op: &Instruction) -> u8 {
    let Instruction::Builtin(site) = op else { unreachable!() };
    unsafe {
        z42_jit::test_hooks::helpers::jit_builtin(
            frame,
            thread_handle(vm),
            site.dst,
            crate::object::tokens::UNRESOLVED,
            &site.name,
            &site.args,
        )
    }
}

#[cfg(feature = "interp")]
#[test]
fn jit_suspend_selects_the_actual_instruction_when_registers_are_reused() {
    for earlier in ["__async_suspend", "__await_task"] {
        let function = func(
            "f",
            vec![suspend_op(earlier), suspend_op("__async_suspend")],
            Terminator::Ret { reg: Some(1) },
        );
        let module = module_of(vec![function]);
        let vm = VmContext::new();
        install(&vm, &module, default_config()).unwrap();
        let mut frame = TestFrame::new(2, &[val_to_abi(Value::I64(5)), val_to_abi(Value::Null)]);
        let abi_regs_ptr = unsafe { &(*frame.raw_mut()).regs as *const z42_rs::engine::services::AbiRegBuffer };
        crate::exec::push_frame(&vm, VmFrame::new_abi(&module.functions[0], abi_regs_ptr));
        crate::tasks::async_cont::push_yield_sentinel(&vm).unwrap();
        let status = capture_pending_call(&vm, &mut frame, &module.functions[0].blocks[0].instructions[1]);
        vm.exec().pop_frame();
        assert_eq!(status, z42_jit::test_hooks::helpers::JIT_STATUS_SUSPEND);
        let (_, tail) = vm.exec().take_async_cont().unwrap();
        let meta = crate::object::continuation_meta(&tail).unwrap();
        assert_eq!((meta.resume_block, meta.resume_instr), (0, 2), "earlier {earlier}");
    }
}

#[cfg(feature = "interp")]
#[test]
fn jit_suspend_without_an_activation_discards_the_unowned_chain() {
    let module = module_of(vec![returns("f", 1)]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).unwrap();
    let mut frame = TestFrame::new(2, &[val_to_abi(Value::I64(5)), val_to_abi(Value::Null)]);
    crate::tasks::async_cont::push_yield_sentinel(&vm).unwrap();
    assert_eq!(capture_pending_call(&vm, &mut frame, &suspend_op("__async_suspend")), 4);
    assert!(!vm.exec().has_async_cont());
    assert!(crate::exec::stack_guard::is_fatal(&vm));
}

#[cfg(feature = "interp")]
fn add_consts_fn(name: &str, a: i64, b: i64) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.into(),
        param_count: 0,
        ret_type: "long".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 0, val: a },
                Instruction::ConstI64 { dst: 1, val: b },
                Instruction::Add { dst: 2, a: 0, b: 1 },
            ],
            terminator: Terminator::Ret { reg: Some(2) },
        }],
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 3,
        cold: None,
        reg_types: Box::new([
            crate::zpkg::IrType::I64,
            crate::zpkg::IrType::I64,
            crate::zpkg::IrType::I64,
        ]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

#[cfg(feature = "interp")]
#[test]
fn jit_only_compile_does_not_pin_cached_ir_function() {
    let module = module_of(vec![add_consts_fn("jit_only", 19, 23)]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    let out = call_fn(&vm, &module, &module.functions[0], &[]).expect("jit call");
    assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(42)))));
    assert!(is_compiled(&vm, 0));
    // Never executed on baseline interpreter: transient lowering was freed by drop_lowered_ir.
    assert!(module.functions[0].lowered_ir.get().is_none());
    assert_eq!(vm.core().exec().pending_plan_reclaim_len(), 0);
}

#[cfg(feature = "interp")]
#[test]
fn tiered_plan_reclaimed_on_gc_pause_and_fallback_still_executes() {
    let module = module_of(vec![add_consts_fn("tiered_add", 30, 12)]);
    let vm = VmContext::new();
    // 1. Warm up in baseline interpreter so `lowered_ir` and `PreparedPlan::program` exist.
    let interp_out = invoke_baseline(&vm, &module, &module.functions[0], &[]).expect("baseline");
    assert!(matches!(interp_out, ExecOutcome::Returned(Some(Value::I64(42)))));
    assert!(module.functions[0].lowered_ir.get().is_some());

    // 2. Promote in JIT: normal compile notifies Core to queue baseline bytecode reclamation.
    install(&vm, &module, default_config()).expect("install");
    let jit_out = call_fn(&vm, &module, &module.functions[0], &[]).expect("jit");
    assert!(matches!(jit_out, ExecOutcome::Returned(Some(Value::I64(42)))));
    assert_eq!(vm.core().exec().pending_plan_reclaim_len(), 1);

    // 3. GC pause with zero active frames reclaims the baseline `Program`.
    vm.heap().force_collect();
    assert_eq!(vm.core().exec().pending_plan_reclaim_len(), 0);
    assert_eq!(vm.core().exec().reclaimed_plan_count(), 1);

    // Second GC is idempotent.
    vm.heap().force_collect();
    assert_eq!(vm.core().exec().reclaimed_plan_count(), 1);

    // 4. Subsequent baseline fallback still succeeds via `execute_blocks` over `plan.ir()`.
    let fallback_out = invoke_baseline(&vm, &module, &module.functions[0], &[]).expect("fallback");
    assert!(matches!(fallback_out, ExecOutcome::Returned(Some(Value::I64(42)))));
}

#[cfg(feature = "interp")]
#[test]
fn active_interp_frame_defers_plan_reclaim_until_frame_pops() {
    let module = module_of(vec![add_consts_fn("active_fn", 10, 5)]);
    let vm = VmContext::new();
    let _ = invoke_baseline(&vm, &module, &module.functions[0], &[]).expect("baseline");
    install(&vm, &module, default_config()).expect("install");
    let _ = call_fn(&vm, &module, &module.functions[0], &[]).expect("jit");
    assert_eq!(vm.core().exec().pending_plan_reclaim_len(), 1);

    // Simulate an outer active interpreter frame for the same function during GC.
    let regs: Vec<Value> = Vec::new();
    crate::exec::push_frame(&vm, VmFrame::new(&module.functions[0], &regs));
    vm.heap().force_collect();
    assert_eq!(vm.core().exec().reclaimed_plan_count(), 0);
    assert_eq!(vm.core().exec().pending_plan_reclaim_len(), 1);

    // Once the frame pops, the next GC pause safely reclaims the baseline program.
    vm.exec().pop_frame();
    vm.heap().force_collect();
    assert_eq!(vm.core().exec().reclaimed_plan_count(), 1);
    assert_eq!(vm.core().exec().pending_plan_reclaim_len(), 0);
}

#[cfg(feature = "interp")]
#[test]
fn async_function_keeps_baseline_plan_after_jit_compile() {
    let async_fn = Function::new(crate::zpkg::ir::Function {
        name: "async_keep".into(),
        param_count: 0,
        ret_type: "long".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 0, val: 7 },
                    Instruction::ConstBool { dst: 1, val: true },
                ],
                terminator: Terminator::BrCond {
                    cond: 1,
                    true_label: "done".into(),
                    false_label: "susp".into(),
                },
            },
            BasicBlock {
                label: "susp".into(),
                instructions: vec![suspend_op("__async_suspend")],
                terminator: Terminator::Ret { reg: Some(0) },
            },
            BasicBlock {
                label: "done".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(0) },
            },
        ],
        is_static: false,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 2,
        cold: None,
        reg_types: Box::new([crate::zpkg::IrType::I64, crate::zpkg::IrType::I64]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    });
    let module = module_of(vec![async_fn]);
    let vm = VmContext::new();
    let interp_out = invoke_baseline(&vm, &module, &module.functions[0], &[]).expect("baseline");
    assert!(matches!(interp_out, ExecOutcome::Returned(Some(Value::I64(7)))));
    install(&vm, &module, default_config()).expect("install");
    let jit_out = call_fn(&vm, &module, &module.functions[0], &[]).expect("jit");
    assert!(matches!(jit_out, ExecOutcome::Returned(Some(Value::I64(7)))));
    // Async function keeps its baseline bytecode plan for continuation resume fallback.
    assert_eq!(vm.core().exec().pending_plan_reclaim_len(), 0);
}

#[test]
fn dispatch_vcall_resets_top_frame_pc_on_exit() {
    use crate::exec::frames::{VmFrame, PC_UNSET};
    use crate::exec::services;
    use z42_abi::component::ComponentInterface;
    use z42_abi::types::{AbiOpaqueSpan, AbiValue};
    use z42_rs::engine::layout::NativeFrame;
    use z42_rs::engine::services::{AbiRegBuffer, DispatchService};

    let module = module_of(vec![func("T.Caller", vec![], Terminator::Ret { reg: None })]);
    let vm = VmContext::new();
    let caller = &module.functions[0];
    let _module_guard = vm.exec().swap_active_module_override(&module);
    crate::exec::push_frame(vm.as_ref().get_ref(), VmFrame::new_abi(caller, core::ptr::null()));
    vm.exec().set_top_frame_pc(0x42);

    let dispatch_ptr = services::lookup(DispatchService::ID, DispatchService::VERSION)
        .expect("dispatch service")
        .cast::<DispatchService>();
    let mut regs = [AbiValue::NULL];
    let mut frame = NativeFrame {
        regs: AbiRegBuffer {
            ptr: regs.as_mut_ptr(),
            len: regs.len(),
            cap: regs.len(),
        },
        ret: AbiValue::NULL,
        has_ret: 0,
        _pad: [0; 3],
        frame_id: 0,
        method_type_args: AbiOpaqueSpan::EMPTY,
    };
    let req = z42_rs::engine::services::AbiVCallReq {
        dst: 0,
        obj: 0,
        caller_offset: 0x99,
        _pad: 0,
        method: z42_abi::types::AbiStr {
            ptr: b"Missing".as_ptr(),
            len: 7,
        },
        args_ptr: core::ptr::null(),
        argc: 0,
        ic_ptr: core::ptr::null(),
        mta: AbiOpaqueSpan::EMPTY,
    };
    let rc = unsafe {
        ((*dispatch_ptr).vcall_frame)(
            &mut frame,
            (vm.as_ref().get_ref() as *const VmContext).cast(),
            &req,
        )
    };
    assert_eq!(rc, 1, "null receiver vcall throws");
    let site = vm.exec().top_vm_frame_site();
    vm.exec().pop_frame();
    let _ = vm.exec().swap_active_module_override(_module_guard);
    assert_eq!(
        site.map(|(_, pc)| pc),
        Some(PC_UNSET),
        "caller frame pc must be reset to PC_UNSET after vcall_frame returns"
    );
}



#[test]
fn concurrent_tiered_calls_compile_each_slot_once() {
    const SLOTS: usize = 32;
    const WORKERS: usize = 4;
    let module = module_of((0..SLOTS).map(|id| returns(&format!("f{id}"), 7)).collect());
    let vm = VmContext::new();
    install_with_threshold(&vm, &module, 1);
    let start = std::sync::Barrier::new(WORKERS);
    let attempts = std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..WORKERS {
            let core = vm.core_arc();
            let gate = &start;
            workers.push(scope.spawn(move || {
                let w = VmContext::new_with_core(core);
                for id in 0..SLOTS {
                    gate.wait();
                    // Contending tiered callers may defer to the interpreter.
                    let _ = resolve_id_tiered(&w, id);
                }
                compiled_here(&w)
            }));
        }
        workers.into_iter().map(|worker| worker.join().expect("worker")).sum::<u64>()
    });
    for id in 0..SLOTS {
        assert!(is_compiled(&vm, id));
        assert!(resolve_id_tiered(&vm, id));
    }
    assert_eq!(compiled_here(&vm), 0, "warm calls must reuse the published entries");
    assert_eq!(attempts, SLOTS as u64);
}

#[cfg(feature = "interp")]
#[test]
fn tier0_fallback_reuses_one_lowering_and_releases_only_owned_ir() {
    use crate::exec::services::JIT_IR_COUNTS;

    let mut observations = Vec::new();
    for cached in [false, true] {
        // Unsigned registers require Cranelift even on hosts with Tier 0.
        let mut f = add_consts_fn("unsigned_add", 19, 23);
        f.reg_types = vec![crate::zpkg::IrType::U64; 3].into_boxed_slice();
        let module = module_of(vec![f]);
        let vm = VmContext::new();
        let func = &module.functions[0];
        if cached {
            let out = invoke_baseline(&vm, &module, func, &[]).expect("warm interpreter");
            assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(42)))));
        }
        install_with_threshold(&vm, &module, 1);
        JIT_IR_COUNTS.set((0, 0));
        assert!(resolve_id_tiered(&vm, 0));
        assert_eq!(unsafe { z42_jit::test_hooks::entry_tier(engine_handle(&vm), 0) }, 1);
        let counts = JIT_IR_COUNTS.get();
        let out = call_fn(&vm, &module, func, &[]).expect("compiled fallback");
        assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(42)))));
        assert_eq!(func.lowered_ir.get().is_some(), cached);
        observations.push(counts);
    }
    assert_eq!(observations, [(1, 1), (1, 0)]);
}
