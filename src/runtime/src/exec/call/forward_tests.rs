//! `[Native]` stub folding end to end on hand-built modules, both engines: a call of a
//! wrapper runs its builtin directly, returns the same value, and a failing builtin's
//! exception carries the same stack trace as the unfolded call (the wrapper's row
//! synthesized for a frameless builtin, a light frame for an old-table one). Internal
//! builtin errors are fatal in both engines.
//!
//! The builtins are the test-only ones of `exec::call::builtin_abi::test_builtins`.

use std::sync::Arc;

use crate::metadata::{Function, Module};
use crate::zpkg::ir::{BasicBlock, BuiltinInsn, CallInsn, Instruction, Terminator};
use crate::object::tokens::TypeId;
use crate::zpkg::ir::ExecMode;
use crate::object::{FieldSlot, TypeDesc};
use crate::object::Value;
use crate::vm::VmContext;
use crate::exec::call::outcome::ExecOutcome;

fn func(name: &str, params: usize, instructions: Vec<Instruction>, terminator: Terminator) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.into(),
        param_count: params,
        ret_type: "object".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions,
            terminator,
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xFF,
        max_reg: 8,
        cold: None,
        reg_types: Box::new([]),
        block_index: std::collections::HashMap::new(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    })
}

/// `%n = builtin <name>(%0..%n-1); ret %n` (or `ret` void).
fn wrapper(name: &str, builtin: &str, params: usize, void: bool) -> Function {
    let dst = params as u32;
    func(name, params, vec![Instruction::Builtin(Box::new(BuiltinInsn {
        dst, name: builtin.into(), args: (0..params as u32).collect(),
    }))], Terminator::Ret { reg: (!void).then_some(dst) })
}

/// `%n = call <target>(%0..%n-1); ret %n` — a chained forwarder.
fn chain(name: &str, target: &str, params: usize) -> Function {
    let dst = params as u32;
    func(name, params, vec![Instruction::Call(Box::new(CallInsn {
        dst, func: target.into(), args: (0..params as u32).collect(), method_type_args: Box::default(),
    }))], Terminator::Ret { reg: Some(dst) })
}

/// `%i = const args[i] …; %n = call <callee>(%0..); ret %n`.
fn caller(name: &str, callee: &str, args: &[i64]) -> Function {
    let n = args.len() as u32;
    let mut ins: Vec<Instruction> = args.iter().enumerate()
        .map(|(i, &v)| Instruction::ConstI64 { dst: i as u32, val: v }).collect();
    ins.push(Instruction::Call(Box::new(CallInsn {
        dst: n, func: callee.into(), args: (0..n).collect(), method_type_args: Box::default(),
    })));
    func(name, 0, ins, Terminator::Ret { reg: Some(n) })
}

fn exception_type(name: &str, base: Option<&str>) -> Arc<TypeDesc> {
    let fields = vec![
        FieldSlot { name: "Message".into(),        type_tag: "str".into(), visibility: 0 },
        FieldSlot { name: "StackTrace".into(),     type_tag: "str".into(), visibility: 0 },
        FieldSlot { name: "InnerException".into(), type_tag: "Std.Exception".into(), visibility: 0 },
    ];
    let mut field_index = crate::zpkg::NameIndex::new();
    for (i, f) in fields.iter().enumerate() { field_index.insert(f.name.to_string(), i); }
    let own: Box<[FieldSlot]> = fields.clone().into();
    Arc::new(TypeDesc {
        class_flags: 0, visibility: 0, name: name.into(), id: TypeId::UNRESOLVED,
        base_name: base.map(str::to_owned), fields, field_index,
        vtable: vec![], owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: Some(Box::new(crate::object::TypeDescCold { own_fields: own, ..Default::default() })),
    })
}

/// A module of `functions` that knows the exception classes the tests throw.
pub(crate) fn module_of(functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    let mut type_registry = rustc_hash::FxHashMap::default();
    for (n, b) in [
        ("Std.Exception", None),
        ("Std.FormatException", Some("Std.Exception")),
        ("Std.ArgumentException", Some("Std.Exception")),
        ("Std.ArgumentNullException", Some("Std.ArgumentException")),
    ] {
        type_registry.insert(n.to_string(), exception_type(n, b));
    }
    Module::new(crate::zpkg::image::ModuleData {
        name: "M".into(),
        string_pool: Vec::new(),
        classes: Vec::new(),
        func_index,
    }, functions, type_registry)
}

fn idx(m: &Module, name: &str) -> usize { m.func_index[name] }

/// Run `name` on the interpreter.
fn interp(vm: &VmContext, m: &Module, name: &str) -> anyhow::Result<ExecOutcome> {
    crate::exec::engine::invoke(vm, m, &m.functions[idx(m, name)], &[])
}

/// What a run produced: `Ok(value)` or `Err(trace / error text)`.
fn outcome(vm: &VmContext, m: &Module, r: anyhow::Result<ExecOutcome>) -> Result<Value, String> {
    match r {
        Ok(ExecOutcome::Returned(v)) => Ok(v.unwrap_or(Value::Null)),
        Ok(ExecOutcome::Thrown(exc)) => Err(thrown_text(vm, m, &exc)),
        Ok(ExecOutcome::Suspended) => Err("unexpected suspend".into()),
        Err(e) => Err(format!("error: {e}")),
    }
}

fn thrown_text(vm: &VmContext, m: &Module, exc: &Value) -> String {
    match exc {
        Value::Object(o) => format!(
            "{}: {}\n{}",
            o.type_desc().name,
            crate::exec::exception::read_message(exc, vm, m).unwrap_or_default(),
            crate::exec::exception::read_stack_trace(exc, vm, m).unwrap_or_default()),
        other => format!("raw: {}", crate::corelib::core::convert::value_to_str(other)),
    }
}

fn add_module() -> Module {
    module_of(vec![wrapper("T.C.Add", "__test_abi_add", 2, false), caller("T.Main", "T.C.Add", &[2, 3])])
}

#[test]
fn unknown_builtin_stays_unresolved_during_token_resolution() {
    let m = module_of(vec![wrapper("T.C.Missing", "__no_such_builtin", 0, false)]);
    let vm = VmContext::new();
    crate::metadata::resolve::resolve_module(&m, &vm.resolve_services());
    let tokens = m.functions[0].resolved.get().unwrap();
    assert_eq!(tokens.builtin_tokens, [crate::object::tokens::UNRESOLVED]);
}

#[test]
fn a_wrapper_call_folds_to_its_builtin() {
    let m = add_module();
    let vm = VmContext::new();
    assert_eq!(outcome(&vm, &m, interp(&vm, &m, "T.Main")).map(|v| format!("{v:?}")), Ok("I64(5)".into()));
    let id = crate::vm::core_catalog().id_of("__test_abi_add").unwrap().0;
    assert_eq!(m.functions[idx(&m, "T.C.Add")].forward.get(), Some(Some(id)), "the call folded");
}

fn fail_module() -> Module {
    module_of(vec![
        wrapper("T.C.Fail", "__test_abi_fail", 1, true),
        caller("T.Main", "T.C.Fail", &[0]),
    ])
}

#[test]
fn a_folded_failure_has_the_unfolded_trace() {
    let m = fail_module();
    let vm = VmContext::new();
    let folded = outcome(&vm, &m, interp(&vm, &m, "T.Main")).unwrap_err();
    assert!(folded.starts_with("Std.FormatException: kind 0\n"), "{folded}");
    let lines: Vec<&str> = folded.lines().skip(1).collect();
    assert!(lines[0].starts_with("  at T.C.Fail"), "the wrapper's row, innermost: {folded}");
    assert!(lines[1].starts_with("  at T.Main"), "{folded}");

    // The same call unfolded (the wrapper's activation runs): identical text.
    let m2 = fail_module();
    m2.functions[idx(&m2, "T.C.Fail")].forward.set(None);
    let vm2 = VmContext::new();
    assert_eq!(outcome(&vm2, &m2, interp(&vm2, &m2, "T.Main")).unwrap_err(), folded);
}

fn chain_module() -> Module {
    module_of(vec![
        wrapper("T.C.Inner", "__test_abi_fail", 1, true),
        chain("T.C.Outer", "T.C.Inner", 1),
        caller("T.Main", "T.C.Outer", &[0]),
    ])
}

#[test]
fn a_chained_forward_folds_and_keeps_both_rows() {
    let m = chain_module();
    let vm = VmContext::new();
    let folded = outcome(&vm, &m, interp(&vm, &m, "T.Main")).unwrap_err();
    let id = crate::vm::core_catalog().id_of("__test_abi_fail").unwrap().0;
    assert_eq!(m.functions[idx(&m, "T.C.Outer")].forward.get(), Some(Some(id)));
    let rows: Vec<&str> = folded.lines().skip(1).map(str::trim).collect();
    assert!(rows[0].starts_with("at T.C.Inner") && rows[1].starts_with("at T.C.Outer")
        && rows[2].starts_with("at T.Main"), "{folded}");

    let m2 = chain_module();
    for f in &m2.functions { f.forward.set(None); }
    let vm2 = VmContext::new();
    assert_eq!(outcome(&vm2, &m2, interp(&vm2, &m2, "T.Main")).unwrap_err(), folded);
}

/// A builtin that may run z42 code (`reenters`) folds under a light frame for the
/// wrapper: its error's trace shows the wrapper exactly as the unfolded call; one that
/// cannot run z42 code folds frameless.
#[test]
fn a_reentrant_old_table_builtin_folds_under_a_light_frame() {
    // `__load_module` given an integer: a typed builtin's argument error (P1-8 批次 6
    // 迁入 `#[builtin(reenters)]`;此前是旧表 + `LEGACY_REENTERS` 的样板,文案不同)。
    let build = || module_of(vec![
        wrapper("T.C.Load", "__load_module", 1, false),
        caller("T.Main", "T.C.Load", &[7]),
    ]);
    let id = crate::vm::core_catalog().id_of("__load_module").unwrap().0;
    assert!(!crate::vm::core_catalog().folds_frameless(id), "reflection / module loading may run z42 code");
    assert!(crate::vm::core_catalog().folds_frameless(crate::vm::core_catalog().id_of("__math_sqrt").unwrap().0));
    let m = build();
    let vm = VmContext::new();
    let folded = outcome(&vm, &m, interp(&vm, &m, "T.Main")).unwrap_err();
    assert!(folded.starts_with("Std.Exception: __load_module: argument `path` expects a string"), "{folded}");
    assert!(folded.lines().nth(1).is_some_and(|l| l.trim_start().starts_with("at T.C.Load")), "{folded}");
    assert_ne!(m.functions[idx(&m, "T.C.Load")].forward.get(), Some(Some(id)), "a framed fold token");
    assert_eq!(vm.exec().frame_stack_depth(), 0, "the light frame is popped");

    let m2 = build();
    m2.functions[idx(&m2, "T.C.Load")].forward.set(None);
    let vm2 = VmContext::new();
    assert_eq!(outcome(&vm2, &m2, interp(&vm2, &m2, "T.Main")).unwrap_err(), folded);
}

fn internal_module() -> Module {
    module_of(vec![wrapper("T.C.Bad", "__test_abi_internal", 0, false), caller("T.Main", "T.C.Bad", &[])])
}

#[test]
fn an_internal_error_is_fatal_in_the_interpreter() {
    let m = internal_module();
    let vm = VmContext::new();
    let err = interp(&vm, &m, "T.Main").expect_err("not a z42 exception");
    assert!(err.to_string().contains("fatal error: internal error in builtin `__test_abi_internal`"), "{err}");
    assert!(crate::exec::stack_guard::is_fatal(&vm));
    let report = crate::exec::stack_guard::take_report(&vm).expect("a fatal report");
    assert!(report.contains("broken invariant (test)") && report.contains("T.Main"), "{report}");
}

/// While a fatal error unwinds, a failing builtin does not become a z42 exception
/// (both engines share `abi::error::raise`; the JIT used to skip this check).
#[test]
fn no_exception_is_built_while_a_fatal_error_unwinds() {
    let m = fail_module();
    let vm = VmContext::new();
    let _ = crate::exec::stack_guard::fatal_error(&vm, "test: already unwinding");
    let _ = crate::exec::stack_guard::take_report(&vm);
    match crate::exec::call::builtin_abi::error::raise(&vm, &m, "__test_abi_fail",
        crate::exec::call::builtin_abi::BuiltinError::Format("x".into()), &[]) {
        crate::exec::call::builtin_abi::error::Raised::Fatal(_) => {}
        _ => panic!("expected the raw fatal error"),
    }
}

#[test]
fn field_read_fold_loads_current_value_and_rejects_ineligible_calls() {
    use crate::zpkg::ir::{FieldGetInsn, METHOD_FLAG_NO_INLINING};
    use crate::object::NativeData;

    let vm = VmContext::new();
    let recv = vm.heap().alloc_object(
        exception_type("Demo.Payload", None),
        vec![Value::Str("first".into()), Value::Null, Value::Null],
        NativeData::None,
    );
    let mut getter = func(
        "Demo.Payload.get_Message",
        1,
        vec![Instruction::FieldGet(Box::new(FieldGetInsn {
            dst: 1,
            obj: 0,
            field_name: "Message".into(),
        }))],
        Terminator::Ret { reg: Some(1) },
    );
    getter.is_static = false;

    let first = super::try_direct_field_read(&vm, &getter, &[recv], &[0]);
    assert!(matches!(first, Some(Value::Str(s)) if s.as_ref() == "first"));
    crate::exec::ops::object::field::field_set(&vm, &recv, "Message", &Value::Str("second".into()), None).unwrap();
    let second = super::try_direct_field_read(&vm, &getter, &[recv], &[0]);
    assert!(matches!(second, Some(Value::Str(s)) if s.as_ref() == "second"));
    assert!(super::try_direct_field_read(&vm, &getter, &[Value::Null], &[0]).is_none());
    assert!(super::try_direct_field_read(&vm, &getter, &[recv], &[]).is_none());

    getter.method_flags = METHOD_FLAG_NO_INLINING;
    assert!(super::try_direct_field_read(&vm, &getter, &[recv], &[0]).is_none());
    getter.method_flags = 0;
    getter.blocks[0].terminator = Terminator::Ret { reg: Some(0) };
    assert!(super::try_direct_field_read(&vm, &getter, &[recv], &[0]).is_none());
}

#[test]
fn virtual_field_reader_cache_keeps_the_first_scalar_or_ref_receiver() {
    use crate::object::{FieldLoc, TAG_I32};
    use crate::metadata::dispatch::ic::{FieldIc, VCallIc, field_ic_install};

    let fields = FieldIc::default();
    let site = VCallIc::default();
    let tparam = FieldLoc { offset: 0, width: 16, kind: FieldLoc::KIND_TPARAM };
    let first = FieldLoc { offset: 8, width: 4, kind: TAG_I32 };
    let second = FieldLoc { offset: 16, width: 4, kind: TAG_I32 };
    field_ic_install(&fields, 1, tparam);
    field_ic_install(&fields, 2, first);
    field_ic_install(&fields, 3, second);

    assert_eq!(site.field_reader.reader_location(2), None);
    site.field_reader.remember_reader(1, &fields);
    assert_eq!(site.field_reader.reader_location(1), None);
    site.field_reader.remember_reader(2, &fields);
    site.field_reader.remember_reader(3, &fields);
    assert_eq!(site.field_reader.reader_location(2), Some(first));
    assert_eq!(site.field_reader.reader_location(3), None);

    let ref_site = VCallIc::default();
    let ref_fields = FieldIc::default();
    let reference = FieldLoc { offset: 8, width: 8, kind: FieldLoc::KIND_REF };
    field_ic_install(&ref_fields, 4, reference);
    ref_site.field_reader.remember_reader(4, &ref_fields);
    assert_eq!(ref_site.field_reader.reader_location(4), Some(reference));
}
