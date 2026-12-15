//! The VM's JIT across threads: compiled code and the tiering entry points work
//! on any thread of the VM, each thread passing its own `VmContext` as the
//! context parameter.
//!
//! Hand-built functions, as in `lazy_tests.rs`; the end-to-end threading suite
//! (`z42.threading` tests, `--mode jit`) covers real `Thread` workloads.

use std::sync::atomic::Ordering;

use crate::exec::frames::VmFrame;
use crate::components::bindings::runtime::frame::JitFrame;
use crate::components::bindings::runtime::invoke::{call_entry, NativeOutcome};
use super::test_support::install_tuned;
use super::test_support::install;
use crate::metadata::{Function, Module};
use crate::zpkg::ir::{BasicBlock, CallInsn, Instruction, Terminator};
use crate::zpkg::ir::ExecMode;
use crate::object::Value;
use crate::vm::VmContext;

fn func(name: &str, instructions: Vec<Instruction>, terminator: Terminator) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: 0,
        ret_type: "void".to_string(),
        exec_mode: ExecMode::Jit,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions,
            terminator,
        }],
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
        frame_meta: None,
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
    func(name, vec![Instruction::Call(Box::new(CallInsn {
        dst: 0,
        func: callee.to_string(),
        args: Vec::new().into_boxed_slice(),
        method_type_args: Box::default(),
    }))], Terminator::Ret { reg: None })
}

fn module_of(functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    Module::new(crate::zpkg::image::ModuleData {
        name: "M".to_string(),
        string_pool: Vec::new(),
        classes: Vec::new(),
        func_index,
    }, functions, rustc_hash::FxHashMap::default())
}

fn compiled_here(vm: &VmContext) -> u64 {
    vm.counters().jit_methods_compiled.load(Ordering::Relaxed)
}

fn run(vm: &VmContext, entry: &crate::components::bindings::runtime::frame::FnEntry) -> NativeOutcome {
    unsafe { call_entry(vm, entry, JitFrame::new(vm, entry.max_reg, &[])) }
}

#[test]
fn every_context_of_a_vm_sees_the_same_jit() {
    let module = module_of(vec![returns("f", 1)]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    let w = VmContext::new_with_core(vm.core_arc());
    assert!(std::ptr::eq(crate::components::bindings::state::runtime(&w).expect("worker sees the JIT"), rt));
    assert!(std::ptr::eq(install(&w, &module, crate::config::runtime_config().jit_config()).expect("reinstall is a no-op"), rt));
    let other = module_of(vec![returns("g", 2)]);
    assert!(install(&w, &other, crate::config::runtime_config().jit_config()).is_err(), "one JIT per VM");
}

#[test]
fn a_context_older_than_the_install_picks_the_jit_up_at_its_next_entry() {
    let module = module_of(vec![returns("f", 5)]);
    let vm = VmContext::new();
    let w = VmContext::new_with_core(vm.core_arc());
    install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    assert!(crate::components::bindings::state::runtime(&w).is_none(), "not until its next bottom frame push");
    let regs: Vec<Value> = Vec::new();
    crate::exec::push_frame(&w, VmFrame::new(&module.functions[0], &regs));
    w.exec().pop_frame();
    assert!(std::ptr::eq(crate::components::bindings::state::runtime(&w).expect("picked up"), crate::components::bindings::state::runtime(&vm).unwrap()));
}

#[test]
fn function_compiled_on_one_thread_runs_natively_on_another() {
    let module = module_of(vec![returns("f", 42)]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    let code = rt.resolve_fn_by_id(&vm, 0).expect("compiles on the main thread").ptr as usize;
    assert_eq!(compiled_here(&vm), 1);
    std::thread::scope(|s| {
        s.spawn(|| {
            let w = VmContext::new_with_core(vm.core_arc());
            let e = crate::components::bindings::state::runtime(&w).expect("shared JIT").resolve_fn_by_id_tiered(&w, 0)
                .expect("already compiled: a hit, no tier counting");
            assert_eq!(e.ptr as usize, code, "the main thread's code");
            match run(&w, e) {
                NativeOutcome::Returned(Some(Value::I64(42))) => {}
                NativeOutcome::Returned(v) => panic!("unexpected return {v:?}"),
                NativeOutcome::Threw => panic!("threw {:?}", w.exec().take_exception()),
                NativeOutcome::Suspended => panic!("unexpected suspend"),
            }
            assert_eq!(compiled_here(&w), 0, "nothing compiled on the worker");
            assert_eq!(w.exec().frame_stack_depth(), 0, "the native frame was pushed on and popped off the worker's stack");
        }).join().expect("worker");
    });
    assert_eq!(vm.core().diagnostics().snapshot(vm.core().threads()).jit_methods_compiled, 1, "compiled exactly once VM-wide");
}

#[test]
fn worker_reaching_the_tier_threshold_compiles_in_thread() {
    // `A` calls `B`; the worker runs `A` on the interpreter three times. The
    // interpreter's per-site divert counts `B` on the shared slot, the worker
    // compiles it at the threshold and runs it natively from then on.
    let module = module_of(vec![calls("A", "B"), returns("B", 7)]);
    let vm = VmContext::new();
    install_tuned(&vm, &module, |rt| rt.jit_threshold = 2);
    crate::metadata::resolve::resolve_function_tokens(&module.functions[0], &module, &vm.resolve_services());
    std::thread::scope(|s| {
        s.spawn(|| {
            let w = VmContext::new_with_core(vm.core_arc());
            for _ in 0..3 {
                let r = super::test_support::invoke_baseline(&w, &module, &module.functions[0], &[]);
                assert!(matches!(r, Ok(crate::exec::outcome::ExecOutcome::Returned(_))), "{r:?}");
            }
            assert_eq!(compiled_here(&w), 1, "B compiled on the worker");
            assert_eq!(w.counters().jit_native_from_interp.load(Ordering::Relaxed), 2,
                "calls 2 and 3 ran natively");
            assert_eq!(crate::components::bindings::state::runtime(&w).unwrap().slot_probe(1), (2, false));
        }).join().expect("worker");
    });
    assert_eq!(compiled_here(&vm), 0, "nothing compiled on the main thread");
    assert!(crate::components::bindings::state::runtime(&vm).unwrap().peek_fn_by_id(1).is_some(), "the main thread sees the worker's code");
}

#[test]
fn exception_thrown_in_jit_code_on_a_worker_stays_on_the_worker() {
    let module = module_of(vec![throws("f", 13)]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    rt.resolve_fn_by_id(&vm, 0).expect("compiles");
    std::thread::scope(|s| {
        s.spawn(|| {
            let w = VmContext::new_with_core(vm.core_arc());
            let e = crate::components::bindings::state::runtime(&w).unwrap().resolve_fn_by_id(&w, 0).expect("compiled");
            assert!(matches!(run(&w, e), NativeOutcome::Threw));
            assert!(matches!(w.exec().take_exception(), Some(Value::I64(13))), "pending on the worker");
            assert_eq!(w.exec().frame_stack_depth(), 0, "unwound");
        }).join().expect("worker");
    });
    assert!(vm.exec().peek_exception().is_none(), "the main thread's pending slot is untouched");
}

#[test]
fn compiled_prologue_checks_the_running_threads_stack_limit() {
    let module = module_of(vec![returns("f", 1), calls("r", "r")]);
    let vm = VmContext::new();
    install_tuned(&vm, &module, |rt| rt.jit_threshold = 1);
    let main_limit = crate::exec::stack_guard::limit();
    let core = vm.core_arc();
    let (stored, own, forced, deep) = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || {
            let w = VmContext::new_with_core(core);
            let rt = crate::components::bindings::state::runtime(&w).unwrap();
            let f = rt.resolve_fn_by_id(&w, 0).expect("compiled");
            // The bottom push stores this thread's limit; the call succeeds.
            assert!(matches!(run(&w, f), NativeOutcome::Returned(Some(Value::I64(1)))));
            let stored = w.exec().jit_head.stack_limit.load(Ordering::Relaxed);
            // Under an outer frame (so no bottom push resets it), a limit above every
            // stack address makes the prologue report an overflow: it reads the
            // context's own head.
            let regs: Vec<Value> = Vec::new();
            crate::exec::push_frame(&w, VmFrame::new(f.func, &regs));
            w.exec().jit_head.stack_limit.store(usize::MAX, Ordering::Relaxed);
            let forced = matches!(run(&w, f), NativeOutcome::Threw)
                && matches!(w.exec().take_exception(), Some(Value::Str(s)) if s.as_str().contains("stack overflow"));
            w.exec().pop_frame();
            // Unbounded recursion on this thread's 8 MiB stack stops at its own limit.
            // Exercise the prologue directly: the prior forced overflow closed
            // the public entry boundary and must not satisfy this assertion.
            let r = rt.resolve_fn_by_id(&w, 1).expect("compiled recursion");
            assert!(matches!(run(&w, r), NativeOutcome::Threw));
            let Some(Value::Str(message)) = w.exec().take_exception() else { panic!("missing overflow") };
            let deep = message.to_string();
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
    }).jit_config();
    let slow_config = crate::config::RuntimeConfig::from_getter(|key| match key {
        "Z42_JIT_THRESHOLD" => Some("3".to_string()),
        _ => None,
    }).jit_config();
    let fast_module = module_of(vec![returns("f", 7)]);
    let slow_module = module_of(vec![returns("f", 7)]);
    let fast = VmContext::new();
    let slow = VmContext::new();
    let fast_rt = install(&fast, &fast_module, fast_config).unwrap();
    let slow_rt = install(&slow, &slow_module, slow_config).unwrap();
    assert!(fast_rt.resolve_fn_by_id_tiered(&fast, 0).is_some());
    assert!(slow_rt.resolve_fn_by_id_tiered(&slow, 0).is_none());
    assert!(slow_rt.resolve_fn_by_id_tiered(&slow, 0).is_none());
    assert_eq!(compiled_here(&fast), 1);
    assert_eq!(compiled_here(&slow), 0);
    let slow_entry = slow_rt.resolve_fn_by_id_tiered(&slow, 0).unwrap();
    assert!(matches!(run(&slow, slow_entry), NativeOutcome::Returned(Some(Value::I64(7)))));
    assert_eq!(compiled_here(&slow), 1);
}

#[test]
fn reinstall_keeps_the_published_config_and_tier() {
    let config = crate::config::RuntimeConfig::from_getter(|key| match key {
        "Z42_JIT_THRESHOLD" => Some("3".to_string()),
        _ => None,
    }).jit_config();
    let module = module_of(vec![returns("f", 9)]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, config).unwrap();
    let mut later = config;
    later.threshold = 1;
    assert!(std::ptr::eq(rt, install(&vm, &module, later).unwrap()));
    assert!(rt.resolve_fn_by_id_tiered(&vm, 0).is_none());
    assert!(rt.resolve_fn_by_id_tiered(&vm, 0).is_none());
    assert!(rt.resolve_fn_by_id_tiered(&vm, 0).is_some());
    assert_eq!(compiled_here(&vm), 1);
}

#[test]
fn explicit_mixed_entry_config_counts_before_compiling() {
    use crate::exec::{TierBackend, TierTarget};
    use crate::exec::{args::CallArgs, outcome::ExecOutcome};
    let config = crate::config::RuntimeConfig::from_getter(|key| match key {
        "Z42_JIT_THRESHOLD" => Some("10".to_string()),
        "Z42_JIT_INTERP_TIERUP" => Some("2".to_string()),
        "Z42_OSR_THRESHOLD" => Some("7".to_string()),
        _ => None,
    }).jit_config();
    let module = module_of(vec![returns("f", 11)]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, config).unwrap();
    assert_eq!(rt.osr_threshold(), 7);
    assert!(rt.invoke(&vm, TierTarget::Existing(&module.functions[0]), CallArgs::Values(&[]), &[]).is_none());
    assert_eq!(compiled_here(&vm), 0);
    let outcome = rt.invoke(&vm, TierTarget::Existing(&module.functions[0]), CallArgs::Values(&[]), &[]).unwrap().unwrap();
    assert!(matches!(outcome, ExecOutcome::Returned(Some(Value::I64(11)))));
    assert_eq!(compiled_here(&vm), 1);
}

#[cfg(z42_test_facade)]
#[test]
fn jit_mk_clos_strict_limit_boundaries() {
    crate::exec::exception::tests::check_closure_limits(
        || module_of(vec![returns("Entry.F$0", 1)]),
        |vm, module| {
            install(vm, module, crate::config::runtime_config().jit_config()).expect("install");
        },
        |vm, _, captures| {
            let mut frame = JitFrame::new(vm, 3, &[Value::I64(29)]);
            let name = b"Entry.F$0";
            let token = std::sync::atomic::AtomicU32::new(0);
            // SAFETY: the installed module, frame, name and register list live
            // through this synchronous call. Target 0 is already bound.
            let status = unsafe {
                crate::components::bindings::helpers::closure::jit_mk_clos(
                    &mut frame, vm, 0, 0, name.as_ptr(), name.len(), &token,
                    captures.as_ptr(), captures.len(),
                )
            };
            let thrown = vm.exec().take_exception();
            assert_eq!(status, u8::from(thrown.is_some()));
            (frame.regs[0], thrown)
        },
    );
}

#[test]
fn mixed_entry_rejects_missing_register_before_entering_native_code() {
    use crate::exec::{args::CallArgs, TierBackend, TierTarget};
    let module = module_of(vec![func("f", vec![Instruction::ConstI64 { dst: 2, val: 11 }],
        Terminator::Ret { reg: Some(2) })]);
    let vm = VmContext::new();
    let rt = install_tuned(&vm, &module, |rt| rt.jit_threshold = 1);
    rt.resolve_fn_by_id(&vm, 0).expect("compiled");
    let before = vm.counters().jit_native_from_interp.load(Ordering::Relaxed);
    for args in [
        CallArgs::Registers { regs: &[], indices: &[3] },
        CallArgs::Receiver { receiver: Value::Null, regs: &[], indices: &[3] },
    ] {
        let result = rt.invoke(&vm, TierTarget::Site(0), args, &[]).expect("compiled site");
        let error = result.err().expect("invalid register must fail");
        assert_eq!(error.to_string(), "undefined register %3");
    }
    assert_eq!(vm.counters().jit_native_from_interp.load(Ordering::Relaxed), before);
    assert!(crate::components::bindings::helpers::take_exception(&vm).is_none());
}

#[test]
fn native_argument_failure_bypasses_managed_catches() {
    use crate::exec::args::CallArgs;
    let module = module_of(vec![returns("f", 11)]);
    let vm = VmContext::new();
    let rt = install_tuned(&vm, &module, |rt| rt.jit_threshold = 1);
    let entry = rt.resolve_fn_by_id(&vm, 0).expect("compiled");
    let args = CallArgs::Registers { regs: &[], indices: &[3] };
    let outcome = unsafe { crate::components::bindings::helpers::call_with_args(&vm, entry, args, &[]) };
    assert!(matches!(outcome, NativeOutcome::Threw));
    assert!(crate::exec::stack_guard::is_fatal(&vm));
    let Some(Value::Str(text)) = crate::components::bindings::helpers::take_exception(&vm) else { panic!() };
    assert!(text.contains("undefined register %3"));
}

#[test]
fn cold_indirect_call_preserves_throw_and_rejects_invalid_arguments() {
    use crate::object::tokens::FnId;
    let module = module_of(vec![returns("ok", 11), throws("fail", 42)]);
    let vm = VmContext::new();
    install_tuned(&vm, &module, |rt| rt.jit_threshold = u32::MAX);
    let mut frame = JitFrame::new(&vm, 2, &[]);
    for (id, indices) in [(0, &[][..]), (1, &[][..]), (0, &[99][..])] {
        frame.regs[0] = Value::FuncRef(FnId(id));
        frame.regs[1] = Value::I64(7);
        let status = unsafe {
            crate::components::bindings::helpers::closure::jit_call_indirect(
                &mut frame, &*vm, 1, 0, indices.as_ptr(), indices.len(), 0,
            )
        };
        if !indices.is_empty() {
            assert_eq!(status, 1);
            assert!(crate::exec::stack_guard::is_fatal(&vm));
            let Some(Value::Str(text)) = vm.exec().take_exception() else { panic!() };
            assert!(text.contains("undefined register %99"));
        } else if id == 1 {
            assert_eq!(status, 1);
            assert!(!crate::exec::stack_guard::is_fatal(&vm));
            assert!(matches!(vm.exec().take_exception(), Some(Value::I64(42))));
        } else {
            assert_eq!(status, 0);
            assert!(matches!(frame.regs[1], Value::I64(11)));
            continue;
        }
        assert!(matches!(frame.regs[1], Value::I64(7)));
    }
}

#[test]
fn fallback_preserves_struct_slot_only_on_suspension() {
    use crate::components::bindings::helpers::store_fallback;
    use crate::exec::outcome::ExecOutcome;
    let vm = VmContext::new();
    let mut regs = [Value::StructRef { idx: 5, frame_id: 9 }, Value::I64(7)];
    for dst in [0, 1] {
        assert_eq!(store_fallback(&vm, &mut regs, dst, Ok(ExecOutcome::Suspended)), 0);
    }
    assert!(matches!(regs[0], Value::StructRef { idx: 5, frame_id: 9 }));
    assert!(matches!(regs[1], Value::Null));
    assert_eq!(store_fallback(&vm, &mut regs, 0, Ok(ExecOutcome::Returned(None))), 0);
    assert!(matches!(regs[0], Value::Null));
}

#[test]
fn fallback_internal_error_is_not_a_managed_throw() {
    let vm = VmContext::new();
    let mut regs = [Value::I64(7)];
    let result = Err(anyhow::anyhow!("invalid call frame"));
    assert_eq!(crate::components::bindings::helpers::store_fallback(&vm, &mut regs, 0, result), 1);
    assert!(crate::exec::stack_guard::is_fatal(&vm));
    assert!(matches!(regs[0], Value::I64(7)));
    let Some(Value::Str(text)) = vm.exec().take_exception() else { panic!() };
    assert!(text.contains("invalid call frame"));
}

#[test]
fn invalid_dispatch_targets_are_internal_but_null_calls_are_managed() {
    use crate::components::bindings::helpers::{closure::jit_call_indirect, vcall::jit_vcall};
    let module = super::forward_cross_tests::module_of(vec![returns("f", 11)]);
    let method = b"Missing";
    let args = [0u32; 0];
    for virtual_call in [false, true] {
        for (receiver, register, fatal) in [
            (Value::Null, 0, false),
            (Value::I64(7), 0, true),
            (Value::Null, 99, true),
        ] {
            let vm = VmContext::new();
            install_tuned(&vm, &module, |rt| rt.jit_threshold = u32::MAX);
            let mut frame = JitFrame::new(&vm, 2, &[receiver, Value::I64(42)]);
            let status = unsafe {
                if virtual_call {
                    jit_vcall(&mut frame, &*vm, 1, register, method.as_ptr(), method.len(),
                        args.as_ptr(), 0, std::ptr::null(), 0)
                } else {
                    jit_call_indirect(&mut frame, &*vm, 1, register, args.as_ptr(), 0, 0)
                }
            };
            assert_eq!(status, 1);
            assert!(matches!(frame.regs[1], Value::I64(42)));
            assert_eq!(crate::exec::stack_guard::is_fatal(&vm), fatal, "virtual={virtual_call}, register={register}");
            let exception = vm.exec().take_exception().expect("pending failure");
            if !fatal {
                assert!(matches!(exception, Value::Object(obj) if obj.type_desc().name == "Std.NullReferenceException"));
            } else if register == 99 {
                assert!(matches!(exception, Value::Str(text) if text.contains("undefined register %99")));
            }
        }
    }
}

#[test]
fn jit_mk_clos_invalid_capture_is_internal_and_preserves_destination() {
    let module = super::forward_cross_tests::module_of(vec![returns("f", 11)]);
    let vm = VmContext::new();
    install_tuned(&vm, &module, |rt| rt.jit_threshold = u32::MAX);
    let mut frame = JitFrame::new(&vm, 1, &[Value::I64(42)]);
    let captures = [99u32];
    // SAFETY: target 0 is bound, and both input slices outlive the call.
    let status = unsafe {
        crate::components::bindings::helpers::closure::jit_mk_clos(
            &mut frame, &*vm, 0, 0, b"f".as_ptr(), 1, std::ptr::null(),
            captures.as_ptr(), captures.len(),
        )
    };
    assert_eq!(status, 1);
    assert!(matches!(frame.regs[0], Value::I64(42)));
    assert!(crate::exec::stack_guard::is_fatal(&vm));
    assert!(matches!(vm.exec().take_exception(), Some(Value::Str(text)) if text.contains("undefined register %99")));
}

#[cfg(feature = "interp")]
fn suspend_op(name: &str) -> Instruction {
    Instruction::Builtin(Box::new(crate::zpkg::ir::BuiltinInsn {
        name: name.into(), dst: 1, args: Box::new([0]),
    }))
}

#[cfg(feature = "interp")]
fn capture_pending_call(vm: &VmContext, frame: &mut JitFrame<'_>, op: &Instruction) -> u8 {
    let Instruction::Builtin(site) = op else { unreachable!() };
    // SAFETY: both spans refer to the instruction owned by the active function.
    unsafe {
        crate::components::bindings::helpers::call::jit_builtin(
            frame, vm, site.dst, crate::object::tokens::UNRESOLVED,
            site.name.as_ptr(), site.name.len(), site.args.as_ptr(), site.args.len(),
        )
    }
}

#[cfg(feature = "interp")]
#[test]
fn jit_suspend_selects_the_actual_instruction_when_registers_are_reused() {
    for earlier in ["__async_suspend", "__await_task"] {
        let function = func("f", vec![suspend_op(earlier), suspend_op("__async_suspend")],
            Terminator::Ret { reg: Some(1) });
        let vm = VmContext::new();
        let mut frame = JitFrame::new(&vm, 2, &[Value::I64(5), Value::Null]);
        crate::exec::push_frame(&vm, VmFrame::new(&function, &frame.regs));
        crate::exec::async_cont::push_yield_sentinel(&vm).unwrap();
        let status = capture_pending_call(&vm, &mut frame, &function.blocks[0].instructions[1]);
        vm.exec().pop_frame();
        assert_eq!(status, crate::components::bindings::runtime::invoke::JIT_STATUS_SUSPEND);
        let (_, tail) = vm.exec().take_async_cont().unwrap();
        let meta = crate::object::continuation_meta(&tail).unwrap();
        assert_eq!((meta.resume_block, meta.resume_instr), (0, 2), "earlier {earlier}");
    }
}

#[cfg(feature = "interp")]
#[test]
fn jit_suspend_without_an_activation_discards_the_unowned_chain() {
    let vm = VmContext::new();
    let mut frame = JitFrame::new(&vm, 2, &[Value::I64(5), Value::Null]);
    crate::exec::async_cont::push_yield_sentinel(&vm).unwrap();
    assert_eq!(capture_pending_call(&vm, &mut frame, &suspend_op("__async_suspend")), 1);
    assert!(!vm.exec().has_async_cont());
    assert!(crate::exec::stack_guard::is_fatal(&vm));
}
