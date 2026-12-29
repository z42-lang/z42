//! Generic call sites pass the bound method arguments to both tiers.
//! Direct reads and forwarded method arguments both compile.

use super::test_support::{
    call_fn, default_config, install, install_with_threshold, invoke_baseline, resolve_id,
};
use crate::exec::ir_lower::unsupported::{jit_unsupported_reason, unsupported_reason};
use crate::exec::outcome::ExecOutcome;
use crate::metadata::{Function, Module};
use crate::object::Value;
use crate::vm::VmContext;
use crate::zpkg::ir::ExecMode;
use crate::zpkg::ir::{BasicBlock, CallInsn, Instruction, Terminator, VCallInsn};

fn func(
    name: &str,
    params: usize,
    is_static: bool,
    instructions: Vec<Instruction>,
    ret: Option<u32>,
) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.into(),
        param_count: params,
        ret_type: "object".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions,
            terminator: Terminator::Ret { reg: ret },
        }],
        is_static,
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

fn mta(names: &[&str]) -> Box<[std::sync::Arc<str>]> {
    names.iter().map(|s| std::sync::Arc::from(*s)).collect()
}

fn call(dst: u32, callee: &str, args: &[u32], type_args: &[&str]) -> Instruction {
    Instruction::Call(Box::new(CallInsn {
        dst,
        func: callee.into(),
        args: args.into(),
        method_type_args: mta(type_args),
    }))
}

fn vcall(dst: u32, obj: u32, method: &str, type_args: &[&str]) -> Instruction {
    Instruction::VCall(Box::new(VCallInsn {
        dst,
        obj,
        method: method.into(),
        args: Box::default(),
        method_type_args: mta(type_args),
    }))
}

/// `T.Def<T>() { return default(T); }` — reads its type arg.
fn def_body() -> Function {
    func("T.Def", 0, true, vec![Instruction::MethodDefault { dst: 0, param_index: 0 }], Some(0))
}

/// `Std.Int32.Def<T>() { return default(T); }` — the same, as an instance method on `int`.
fn int_def_body() -> Function {
    func(
        "Std.Int32.Def",
        1,
        false,
        vec![Instruction::MethodDefault { dst: 1, param_index: 0 }],
        Some(1),
    )
}

/// `T.Id<T>(T x) { return x; }` — generic in the signature, blind to its type arg: compiles.
fn id_body() -> Function {
    func("T.Id", 1, true, vec![], Some(0))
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

fn test_module() -> Module {
    module_of(vec![
        def_body(),
        int_def_body(),
        id_body(),
        func("T.CallDef", 0, true, vec![call(0, "T.Def", &[], &["Std.Boolean"])], Some(0)),
        func(
            "T.CallId",
            0,
            true,
            vec![
                Instruction::ConstI64 { dst: 0, val: 7 },
                call(1, "T.Id", &[0], &["Std.Int32"]),
            ],
            Some(1),
        ),
        func(
            "T.VCallDef",
            0,
            true,
            vec![
                Instruction::ConstI64 { dst: 0, val: 5 },
                vcall(1, 0, "Def", &["Std.Boolean"]),
            ],
            Some(1),
        ),
        func("T.Fwd", 0, true, vec![call(0, "T.Def", &[], &["$mta:0"])], Some(0)),
        func("T.CallFwd", 0, true, vec![call(0, "T.Fwd", &[], &["Std.Boolean"])], Some(0)),
        func(
            "T.VFwd",
            0,
            true,
            vec![Instruction::ConstI64 { dst: 0, val: 5 }, vcall(1, 0, "Def", &["$mta:0"])],
            Some(1),
        ),
        func("T.CallVFwd", 0, true, vec![call(0, "T.VFwd", &[], &["Std.Boolean"])], Some(0)),
        func("T.CallMissing", 0, true, vec![call(0, "T.Def", &[], &[])], Some(0)),
    ])
}

fn idx(m: &Module, name: &str) -> usize {
    m.func_index[name]
}

fn interp(vm: &VmContext, m: &Module, name: &str) -> Value {
    match invoke_baseline(vm, m, &m.functions[idx(m, name)], &[]).expect("runs") {
        ExecOutcome::Returned(v) => v.unwrap_or(Value::Null),
        ExecOutcome::Thrown(exc) => panic!("threw {exc:?}"),
        ExecOutcome::Suspended => panic!("unexpected suspend"),
    }
}

#[test]
fn type_arg_reads_and_forwarding_compile() {
    let m = test_module();
    assert_eq!(jit_unsupported_reason(&m.functions[idx(&m, "T.CallDef")]), None, "generic Call site");
    assert_eq!(
        jit_unsupported_reason(&m.functions[idx(&m, "T.VCallDef")]),
        None,
        "generic VCall site"
    );
    assert_eq!(
        jit_unsupported_reason(&m.functions[idx(&m, "T.Id")]),
        None,
        "a generic body blind to its type args"
    );
    assert_eq!(jit_unsupported_reason(&m.functions[idx(&m, "T.Def")]), None);
    assert_eq!(jit_unsupported_reason(&m.functions[idx(&m, "T.Fwd")]), None);
    assert_eq!(unsupported_reason(&vcall(0, 0, "M", &["$mta:1"])), None);
}

#[test]
fn the_interpreter_threads_a_sites_type_args() {
    let m = test_module();
    let vm = VmContext::new();
    assert_eq!(interp(&vm, &m, "T.CallDef"), Value::Bool(false), "default(T) with T = bool");
    assert_eq!(interp(&vm, &m, "T.VCallDef"), Value::Bool(false));
    assert_eq!(interp(&vm, &m, "T.CallId"), Value::I64(7));
}

fn jit(vm: &VmContext, m: &Module, name: &str) -> Value {
    install(vm, m, default_config()).expect("install");
    for i in 0..m.functions.len() {
        resolve_id(vm, i);
    }
    assert!(resolve_id(vm, idx(m, name)), "the caller compiles");
    match call_fn(vm, m, &m.functions[idx(m, name)], &[]).expect("native call") {
        ExecOutcome::Returned(v) => v.unwrap_or(Value::Null),
        ExecOutcome::Thrown(exc) => panic!("threw {exc:?}"),
        ExecOutcome::Suspended => panic!("unexpected suspend"),
    }
}

#[test]
fn compiled_static_and_virtual_sites_pass_bound_type_args() {
    let m = test_module();
    let vm = VmContext::new();
    assert_eq!(jit(&vm, &m, "T.CallDef"), Value::Bool(false));
    assert!(resolve_id(&vm, idx(&m, "T.Def")));

    let vm = VmContext::new();
    assert_eq!(jit(&vm, &m, "T.VCallDef"), Value::Bool(false));
    assert!(resolve_id(&vm, idx(&m, "Std.Int32.Def")));
}

#[test]
fn native_calls_bind_forwarded_type_args_and_preserve_missing_args() {
    let m = test_module();
    let vm = VmContext::new();
    assert_eq!(jit(&vm, &m, "T.CallFwd"), Value::Bool(false));
    assert!(resolve_id(&vm, idx(&m, "T.Fwd")));

    let vm = VmContext::new();
    assert_eq!(jit(&vm, &m, "T.CallVFwd"), Value::Bool(false));
    assert!(resolve_id(&vm, idx(&m, "T.VFwd")));

    let vm = VmContext::new();
    assert_eq!(jit(&vm, &m, "T.CallMissing"), Value::Null);
}

#[test]
fn a_compiled_generic_site_calls_a_compiled_callee_natively() {
    let m = test_module();
    let vm = VmContext::new();
    assert_eq!(jit(&vm, &m, "T.CallId"), Value::I64(7));
    assert!(resolve_id(&vm, idx(&m, "T.Id")), "the type-arg-blind generic body compiled");
}

#[test]
fn the_interpreter_diverts_a_generic_call_to_a_compiled_callee() {
    use std::sync::atomic::Ordering;
    let m = test_module();
    let vm = VmContext::new();
    install(&vm, &m, default_config()).expect("install");
    assert!(resolve_id(&vm, idx(&m, "T.Id")), "callee compiled up front");
    let before = vm.counters().jit_native_from_interp.load(Ordering::Relaxed);
    assert_eq!(interp(&vm, &m, "T.CallId"), Value::I64(7));
    assert_eq!(
        vm.counters().jit_native_from_interp.load(Ordering::Relaxed),
        before + 1,
        "the generic call site diverted to the compiled callee"
    );
    let before = vm.counters().jit_native_from_interp.load(Ordering::Relaxed);
    assert!(resolve_id(&vm, idx(&m, "T.Def")));
    assert!(resolve_id(&vm, idx(&m, "Std.Int32.Def")));
    assert_eq!(interp(&vm, &m, "T.CallDef"), Value::Bool(false));
    assert_eq!(interp(&vm, &m, "T.VCallDef"), Value::Bool(false));
    assert_eq!(vm.counters().jit_native_from_interp.load(Ordering::Relaxed), before + 2);
}

#[test]
fn method_parameter_array_compiles_with_bound_and_missing_args() {
    use crate::object::ElemType;
    use crate::zpkg::ir::ArrayNewInsn;

    let allocation = Instruction::ArrayNew(Box::new(ArrayNewInsn {
        dst: 1,
        size: 0,
        elem_tag: 0,
        element_type: "".into(),
        stack_alloc: false,
        type_param_kind: 1,
        type_param_index: 0,
    }));
    let caller = |name, args: &[&str]| {
        func(
            name,
            0,
            true,
            vec![Instruction::ConstI64 { dst: 0, val: 1 }, call(1, "T.Allocate", &[0], args)],
            Some(1),
        )
    };
    let module = module_of(vec![
        func("T.Allocate", 1, true, vec![allocation], Some(1)),
        caller("T.IntArray", &["Std.Int32"]),
        caller("T.MissingArray", &[]),
    ]);
    for (name, default, element_type) in [
        ("T.IntArray", Value::I64(0), ElemType::intern("Std.Int32")),
        ("T.MissingArray", Value::Null, ElemType::empty()),
    ] {
        let vm = VmContext::new();
        for value in [interp(&vm, &module, name), jit(&vm, &module, name)] {
            let Value::Array(array) = value else { panic!("expected array, got {value:?}") };
            let array = array.borrow();
            assert_eq!(array.len(), 1);
            assert_eq!(array.get_boxed(0), default);
            assert_eq!(array.element_type(), element_type);
        }
        assert!(resolve_id(&vm, idx(&module, "T.Allocate")));
    }
}

fn witness_module() -> Module {
    let body = vec![
        Instruction::LoadMethodWitness { dst: 1, slot: 1 },
        Instruction::CallIndirect { dst: 2, callee: 1, args: Box::new([0]) },
    ];
    let invoke = |name, payload: &[&str]| {
        func(
            name,
            0,
            true,
            vec![
                Instruction::ConstI64 { dst: 0, val: 7 },
                call(1, "T.SharedWitness", &[0], payload),
            ],
            Some(1),
        )
    };
    module_of(vec![
        func("T.SharedWitness", 1, true, body, Some(2)),
        func("T.WitnessA", 1, true, vec![], Some(0)),
        func("T.WitnessB", 1, true, vec![Instruction::ConstI64 { dst: 1, val: 99 }], Some(1)),
        invoke("T.UseWitnessA", &["int", "$witness:T.WitnessA"]),
        invoke("T.UseWitnessB", &["int", "$witness:T.WitnessB"]),
        func(
            "T.ForwardWitness",
            1,
            true,
            vec![call(1, "T.SharedWitness", &[0], &["$mta:0", "$mta:1"])],
            Some(1),
        ),
        func(
            "T.UseForwardedWitness",
            0,
            true,
            vec![
                Instruction::ConstI64 { dst: 0, val: 7 },
                call(1, "T.ForwardWitness", &[0], &["int", "$witness:T.WitnessA"]),
            ],
            Some(1),
        ),
        invoke("T.MissingWitness", &["int"]),
        invoke("T.MalformedWitness", &["int", "T.WitnessA"]),
        invoke("T.UnresolvedWitness", &["int", "$witness:T.Unresolved"]),
    ])
}

#[test]
fn interpreter_loads_the_witness_chosen_for_each_activation() {
    let m = witness_module();
    let vm = VmContext::new();
    assert_eq!(interp(&vm, &m, "T.UseWitnessA"), Value::I64(7));
    assert_eq!(interp(&vm, &m, "T.UseWitnessB"), Value::I64(99));
    assert_eq!(interp(&vm, &m, "T.UseForwardedWitness"), Value::I64(7));
}

#[test]
fn jit_loads_the_witness_chosen_for_each_activation() {
    let m = witness_module();
    let vm = VmContext::new();
    assert_eq!(jit(&vm, &m, "T.UseWitnessA"), Value::I64(7));
    assert!(resolve_id(&vm, idx(&m, "T.SharedWitness")));
    assert_eq!(jit(&VmContext::new(), &m, "T.UseWitnessB"), Value::I64(99));
    assert_eq!(jit(&VmContext::new(), &m, "T.UseForwardedWitness"), Value::I64(7));
}

#[test]
fn malformed_or_missing_witnesses_throw_in_both_engines() {
    let m = witness_module();
    let cases = [
        ("T.MissingWitness", "missing method witness in slot 1"),
        ("T.MalformedWitness", "missing method witness in slot 1"),
        ("T.UnresolvedWitness", "undefined function `T.Unresolved`"),
    ];
    for (name, expected) in cases {
        let vm = VmContext::new();
        let outcome = invoke_baseline(&vm, &m, &m.functions[idx(&m, name)], &[]).unwrap();
        match outcome {
            ExecOutcome::Thrown(exc) => assert_eq!(exc, Value::Str(expected.into())),
            _ => panic!("expected {name} to throw"),
        }

        let vm = VmContext::new();
        install(&vm, &m, default_config()).unwrap();
        assert!(resolve_id(&vm, idx(&m, "T.SharedWitness")), "witness load compiles");
        assert!(resolve_id(&vm, idx(&m, name)), "caller compiles");
        let outcome = call_fn(&vm, &m, &m.functions[idx(&m, name)], &[]).unwrap();
        assert!(
            matches!(outcome, ExecOutcome::Thrown(exc) if exc == Value::Str(expected.into())),
            "expected {name} to throw `{expected}`, got {outcome:?}"
        );
    }
}

fn method_struct_module() -> Module {
    let invoke = |name, ty: &[&str]| {
        func(name, 0, true, vec![call(0, "T.MethodStruct", &[], ty)], Some(0))
    };
    module_of(vec![
        func(
            "T.MethodStruct",
            0,
            true,
            vec![
                Instruction::MethodStructAlloc { dst: 0, param_index: 0 },
                Instruction::IsInstance(Box::new(crate::zpkg::ir::IsInstanceInsn {
                    dst: 1,
                    obj: 0,
                    class_name: "Demo.SmallBlob".into(),
                })),
            ],
            Some(1),
        ),
        invoke("T.SmallBlob", &["Demo.SmallBlob"]),
        invoke("T.LargeBlob", &["Demo.LargeBlob"]),
        invoke("T.MissingStructArg", &[]),
        invoke("T.UnknownStructArg", &["Demo.NotLoaded"]),
        invoke("T.ClassStructArg", &["Demo.PlainClass"]),
    ])
}

fn install_method_struct_types(vm: &VmContext) {
    use crate::object::tokens::TypeId;
    use crate::object::{StructFieldLayout, StructTypeLayout, TypeDesc, TypeDescCold};
    use crate::zpkg::index::name::NameIndex;
    use std::sync::Arc;
    vm.loader().install_lazy_loader(None, 0);
    let mut loader = vm.core().loader().lazy_loader.write();
    let loader = loader.as_mut().unwrap();
    for (name, size) in
        [("Demo.SmallBlob", Some(8)), ("Demo.LargeBlob", Some(24)), ("Demo.PlainClass", None)]
    {
        let td = TypeDesc {
            name: name.into(),
            class_flags: if size.is_some() { crate::zpkg::ir::CLASS_FLAG_STRUCT } else { 0 },
            fields: Vec::new(),
            field_index: NameIndex::new(),
            vtable: Vec::new(),
            owner_assembly: Default::default(), vtable_index: NameIndex::new(),
            base_name: None,
            visibility: 0,
            cold: size.map(|size| {
                Box::new(TypeDescCold {
                    struct_layout: Some(Arc::new(StructTypeLayout {
                        union_layout: None,
                        embedded_unions: Box::new([]),
                        float_field_ranges: Default::default(),
                        size,
                        ref_offsets: Box::new([]),
                        ref_kinds: Box::new([]),
                        fields: Box::new([StructFieldLayout {
                            offset: size as u32 - 4,
                            size: 4,
                            kind: 0,
                        }]),
                    })),
                    ..Default::default()
                })
            }),
            id: TypeId::UNRESOLVED,
        };
        loader.insert_type(name.into(), Arc::new(td));
    }
}

#[test]
fn interpreter_allocates_the_current_method_struct_type() {
    let vm = VmContext::new();
    install_method_struct_types(&vm);
    let module = method_struct_module();
    assert_eq!(interp(&vm, &module, "T.SmallBlob"), Value::Bool(true));
    assert_eq!(interp(&vm, &module, "T.LargeBlob"), Value::Bool(false));
}

#[test]
fn jit_allocates_the_current_method_struct_type() {
    let module = method_struct_module();
    for (name, expected) in [("T.SmallBlob", true), ("T.LargeBlob", false)] {
        let vm = VmContext::new();
        install_method_struct_types(&vm);
        assert_eq!(jit(&vm, &module, name), Value::Bool(expected));
        assert!(resolve_id(&vm, idx(&module, "T.MethodStruct")));
    }
}

#[test]
fn method_struct_alloc_rejects_missing_or_unusable_type_arguments_in_both_engines() {
    let module = method_struct_module();
    let cases = [
        ("T.MissingStructArg", "missing method type argument in slot 0"),
        ("T.UnknownStructArg", "unknown struct type `Demo.NotLoaded` for method type argument 0"),
        ("T.ClassStructArg", "method type argument `Demo.PlainClass` has no struct layout"),
    ];
    for (name, expected) in cases {
        let vm = VmContext::new();
        install_method_struct_types(&vm);
        let outcome = invoke_baseline(&vm, &module, &module.functions[idx(&module, name)], &[]).unwrap();
        assert!(matches!(outcome, ExecOutcome::Thrown(exc) if exc == Value::Str(expected.into())));

        let vm = VmContext::new();
        install_method_struct_types(&vm);
        install(&vm, &module, default_config()).unwrap();
        assert!(resolve_id(&vm, idx(&module, "T.MethodStruct")), "struct allocation compiles");
        assert!(resolve_id(&vm, idx(&module, name)), "caller compiles");
        let outcome = call_fn(&vm, &module, &module.functions[idx(&module, name)], &[]).unwrap();
        assert!(
            matches!(outcome, ExecOutcome::Thrown(exc) if exc == Value::Str(expected.into())),
            "expected {name} to throw `{expected}`, got {outcome:?}"
        );
    }
}

fn dynamic_struct_copy_module() -> Module {
    use crate::object::TAG_I32;
    use crate::zpkg::ir::{StructAllocInsn, StructFieldGetInsn, StructFieldSetInsn};
    let caller = |name: &str, ty: &str, size: u32, value: i32, result_type: &str, result_size: u32| {
        let alloc = |dst, type_name: &str, size| {
            Instruction::StructAlloc(Box::new(StructAllocInsn {
                dst,
                type_name: type_name.into(),
                size,
            }))
        };
        func(
            name,
            0,
            true,
            vec![
                alloc(0, ty, size),
                alloc(1, result_type, result_size),
                Instruction::ConstI32 { dst: 2, val: value },
                Instruction::StructFieldSetPrim(Box::new(StructFieldSetInsn {
                    base: 0,
                    root_type: ty.into(),
                    path: Box::new([0]),
                    kind: TAG_I32,
                    val: 2,
                })),
                call(3, "T.CopyStruct", &[0, 1], &[ty]),
                Instruction::StructFieldGetPrim(Box::new(StructFieldGetInsn {
                    dst: 4,
                    base: 1,
                    root_type: result_type.into(),
                    path: Box::new([0]),
                    kind: TAG_I32,
                })),
            ],
            Some(4),
        )
    };
    module_of(vec![
        func(
            "T.CopyStruct",
            2,
            true,
            vec![
                Instruction::MethodStructAlloc { dst: 2, param_index: 0 },
                Instruction::StructCopyDynamic { dst: 2, src: 0 },
                Instruction::StructCopyDynamic { dst: 1, src: 2 },
            ],
            None,
        ),
        caller("T.CopySmall", "Demo.SmallBlob", 8, 17, "Demo.SmallBlob", 8),
        caller("T.CopyLarge", "Demo.LargeBlob", 24, 31, "Demo.LargeBlob", 24),
        caller("T.CopyMismatch", "Demo.SmallBlob", 8, 42, "Demo.LargeBlob", 24),
    ])
}

#[test]
fn interpreter_executes_dynamic_struct_copy_across_frames() {
    let module = dynamic_struct_copy_module();
    let vm = VmContext::new();
    install_method_struct_types(&vm);
    assert_eq!(interp(&vm, &module, "T.CopySmall"), Value::I64(17));
    assert_eq!(interp(&vm, &module, "T.CopyLarge"), Value::I64(31));
    let function = &module.functions[idx(&module, "T.CopyMismatch")];
    let outcome = invoke_baseline(&vm, &module, function, &[]).unwrap();
    assert!(matches!(
        outcome,
        ExecOutcome::Thrown(Value::Str(s)) if s.starts_with("StructCopyDynamic: incompatible layouts")
    ));
}

#[test]
fn jit_executes_dynamic_struct_copy_across_frames() {
    let module = dynamic_struct_copy_module();
    let vm = VmContext::new();
    install_method_struct_types(&vm);
    install(&vm, &module, default_config()).unwrap();
    assert!(resolve_id(&vm, idx(&module, "T.CopyStruct")), "shared copy compiles");
    for (name, expected) in [("T.CopySmall", 17), ("T.CopyLarge", 31)] {
        assert!(resolve_id(&vm, idx(&module, name)), "caller compiles");
        let outcome = call_fn(&vm, &module, &module.functions[idx(&module, name)], &[]).unwrap();
        assert!(matches!(outcome, ExecOutcome::Returned(Some(Value::I64(actual))) if actual == expected));
    }
    assert!(resolve_id(&vm, idx(&module, "T.CopyMismatch")), "caller compiles");
    let outcome = call_fn(&vm, &module, &module.functions[idx(&module, "T.CopyMismatch")], &[]).unwrap();
    assert!(matches!(
        outcome,
        ExecOutcome::Thrown(Value::Str(s)) if s.starts_with("StructCopyDynamic: incompatible layouts")
    ));
    assert!(!crate::exec::stack_guard::is_fatal(&vm));
}

#[test]
fn native_vcall_keeps_the_source_interface() {
    use crate::object::tokens::{alloc_type_id_block, TypeId};
    use crate::object::{InterfaceRef, NativeData, TypeDesc};

    let module = module_of(vec![
        func("Sink.Put", 1, false, vec![Instruction::ConstI32 { dst: 1, val: 1 }], Some(1)),
        func("Sink.PutCat", 1, false, vec![Instruction::ConstI32 { dst: 1, val: 2 }], Some(1)),
        func("Call", 1, true, vec![vcall(1, 0, "ISink<@Animal>#Put", &[])], Some(1)),
    ]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    let call_idx = idx(&module, "Call");
    assert!(resolve_id(&vm, call_idx), "the caller compiles");
    let td = std::sync::Arc::new(TypeDesc {
        id: TypeId(alloc_type_id_block(1)),
        name: "Sink".into(),
        class_flags: 0,
        visibility: 0,
        base_name: None,
        fields: Vec::new(),
        field_index: Default::default(),
        vtable: vec![
            ("Put".to_owned(), "Sink.Put".to_owned()),
            ("PutCat".to_owned(), "Sink.PutCat".to_owned()),
        ],
        owner_assembly: Default::default(), vtable_index: [
            ("Put".to_owned(), 0),
            ("PutCat".to_owned(), 1),
            ("ISink<@Animal>#Put".to_owned(), 0),
            ("ISink<@Cat>#Put".to_owned(), 1),
            ("ISink#Put".to_owned(), 0),
        ]
        .into_iter()
        .collect(),
        cold: None,
    });
    let object = vm.heap().alloc_object(td, Vec::new(), NativeData::None);
    let Value::Object(receiver) = object else { panic!("object") };
    let source = vm.heap().alloc_str("ISink<@Cat>");
    let view = Value::InterfaceRef(InterfaceRef::new(vm.heap(), receiver, source).unwrap());

    for (value, expected) in [(object, 1), (view, 2), (object, 1), (view, 2)] {
        match call_fn(&vm, &module, &module.functions[call_idx], &[value]).unwrap() {
            ExecOutcome::Returned(Some(Value::I64(n))) => assert_eq!(n, expected),
            ExecOutcome::Thrown(exc) => panic!("threw {exc:?}"),
            other => panic!("expected an integer result, got {other:?}"),
        }
    }
}

#[test]
fn as_cast_distinguishes_mismatch_from_invalid_storage_in_both_engines() {
    use crate::exec::stack_guard;
    use crate::zpkg::ir::AsCastInsn;
    let m = module_of(vec![func(
        "T.Cast",
        1,
        true,
        vec![Instruction::AsCast(Box::new(AsCastInsn {
            dst: 1,
            obj: 0,
            class_name: "T.Other".into(),
        }))],
        Some(1),
    )]);
    let interp = VmContext::new();
    let jit = VmContext::new();
    install(&jit, &m, default_config()).unwrap();
    assert!(resolve_id(&jit, 0), "AsCast must compile without fallback");
    let baseline = |value| invoke_baseline(&interp, &m, &m.functions[0], &[value]);
    let native = |value| call_fn(&jit, &m, &m.functions[0], &[value]);

    for value in [Value::Null, Value::I64(7)] {
        assert!(matches!(baseline(value).unwrap(), ExecOutcome::Returned(Some(Value::Null))));
        assert!(matches!(native(value).unwrap(), ExecOutcome::Returned(Some(Value::Null))));
        assert!(!stack_guard::is_fatal(&interp) && !stack_guard::is_fatal(&jit));
    }

    let stale = Value::StructRefHeap { idx: 0, frame_id: 17 };
    let native_res = native(stale);
    assert!(matches!(native_res, Ok(ExecOutcome::Thrown(_)) | Err(_)));
    assert!(stack_guard::is_fatal(&jit));
    let native_report = stack_guard::take_report(&jit).unwrap();
    assert!(baseline(stale).is_err());
    assert!(stack_guard::is_fatal(&interp));
    let baseline_report = stack_guard::take_report(&interp).unwrap();
    assert!(native_report.contains("transient-value handle used after"));
    assert_eq!(native_report.lines().next(), baseline_report.lines().next());
}

#[test]
fn checked_struct_cast_matches_is_across_method_instantiations() {
    use crate::zpkg::ir::{AsCastInsn, IsInstanceInsn};
    let module = module_of(vec![
        func(
            "T.CastBlob",
            0,
            true,
            vec![
                Instruction::MethodStructAlloc { dst: 0, param_index: 0 },
                Instruction::AsCast(Box::new(AsCastInsn {
                    dst: 1,
                    obj: 0,
                    class_name: "Demo.SmallBlob".into(),
                })),
                Instruction::IsInstance(Box::new(IsInstanceInsn {
                    dst: 2,
                    obj: 1,
                    class_name: "Std.Object".into(),
                })),
            ],
            Some(2),
        ),
        func("T.Small", 0, true, vec![call(0, "T.CastBlob", &[], &["Demo.SmallBlob"])], Some(0)),
        func("T.Large", 0, true, vec![call(0, "T.CastBlob", &[], &["Demo.LargeBlob"])], Some(0)),
    ]);
    for (name, expected) in [("T.Small", true), ("T.Large", false)] {
        let baseline = VmContext::new();
        let native = VmContext::new();
        install_method_struct_types(&baseline);
        install_method_struct_types(&native);
        let results = (interp(&baseline, &module, name), jit(&native, &module, name));
        assert!(resolve_id(&native, idx(&module, "T.CastBlob")));
        assert_eq!(results, (Value::Bool(expected), Value::Bool(expected)), "{name}");
    }
}

#[test]
fn method_object_sites_rebind_on_every_native_activation() {
    use crate::zpkg::ir::{AsCastInsn, IsInstanceInsn, ObjNewInsn};

    let mut functions = vec![
        func(
            "T.Make",
            0,
            true,
            vec![Instruction::ObjNew(Box::new(ObjNewInsn {
                dst: 0,
                class_name: "Demo.PlainClass".into(),
                ctor_name: "".into(),
                args: Box::default(),
                type_args: mta(&["$mta:0", "Demo.Pair<$mta:0,$mta:1>"]),
                stack_alloc: false,
                ctor_known: false,
            }))],
            Some(0),
        ),
        func(
            "T.Test",
            1,
            true,
            vec![Instruction::IsInstance(Box::new(IsInstanceInsn {
                dst: 0,
                obj: 0,
                class_name: "$mta:0".into(),
            }))],
            Some(0),
        ),
        func(
            "T.Cast",
            1,
            true,
            vec![Instruction::AsCast(Box::new(AsCastInsn {
                dst: 0,
                obj: 0,
                class_name: "$mta:0".into(),
            }))],
            Some(0),
        ),
    ];
    for (suffix, args) in [
        ("Int", &["Std.Int32", "Std.Boolean"][..]),
        ("Bool", &["Std.Boolean", "Std.Int32"][..]),
        ("Missing", &[][..]),
    ] {
        for body in ["T.Make", "T.Test", "T.Cast"] {
            let regs: &[u32] = if body == "T.Make" { &[] } else { &[0] };
            functions.push(func(
                &format!("{body}{suffix}"),
                0,
                true,
                vec![Instruction::ConstI64 { dst: 0, val: 7 }, call(1, body, regs, args)],
                Some(1),
            ));
        }
    }
    let module = module_of(functions);
    let baseline = VmContext::new();
    let native = VmContext::new();
    install_method_struct_types(&baseline);
    install_method_struct_types(&native);
    install_with_threshold(&native, &module, 1);
    for body in ["T.Make", "T.Test", "T.Cast"] {
        assert!(resolve_id(&native, idx(&module, body)), "{body} must compile");
    }
    for suffix in ["Int", "Bool", "Missing", "Int"] {
        for body in ["T.Make", "T.Test", "T.Cast"] {
            let name = format!("{body}{suffix}");
            let expected = interp(&baseline, &module, &name);
            let f_idx = idx(&module, &name);
            assert!(resolve_id(&native, f_idx));
            let ExecOutcome::Returned(Some(actual)) =
                call_fn(&native, &module, &module.functions[f_idx], &[]).unwrap()
            else {
                panic!("{name} failed: {:?}", native.exec().take_exception())
            };
            if body == "T.Make" {
                let args = |v: Value| {
                    let Value::Object(obj) = v else { panic!("expected object") };
                    obj.borrow().type_args_handle().as_slice().to_vec()
                };
                assert_eq!(args(actual), args(expected), "{name}");
                if suffix == "Int" {
                    assert_eq!(args(actual), ["Std.Int32", "Demo.Pair<Std.Int32,Std.Boolean>"]);
                }
            } else {
                assert_eq!(actual, expected, "{name}");
                let hit = suffix == "Int";
                assert_eq!(
                    actual,
                    if body == "T.Test" {
                        Value::Bool(hit)
                    } else if hit {
                        Value::I64(7)
                    } else {
                        Value::Null
                    },
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn compiled_virtual_target_reuses_cache_without_reentering_core_dispatch() {
    use crate::exec::services::dispatch_vcall_slow_hits;
    use crate::object::tokens::{alloc_type_id_block, TypeId};
    use crate::object::{NativeData, TypeDesc};

    let site = Instruction::VCall(Box::new(VCallInsn {
        dst: 1,
        obj: 0,
        method: "Echo".into(),
        args: Box::new([1]),
        method_type_args: Box::default(),
    }));
    let module = module_of(vec![
        func("Box.Echo", 2, false, vec![], Some(1)),
        func("Call", 2, true, vec![site], Some(1)),
    ]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).unwrap();
    assert!(resolve_id(&vm, 0) && resolve_id(&vm, 1));
    let td = std::sync::Arc::new(TypeDesc {
        id: TypeId(alloc_type_id_block(1)),
        name: "Box".into(),
        class_flags: 0,
        visibility: 0,
        base_name: None,
        fields: Vec::new(),
        field_index: Default::default(),
        vtable: vec![("Echo".into(), "Box.Echo".into())],
        owner_assembly: Default::default(), vtable_index: [("Echo".into(), 0)].into_iter().collect(),
        cold: None,
    });
    let object = vm.heap().alloc_object(td, Vec::new(), NativeData::None);
    let call = |receiver, arg| call_fn(&vm, &module, &module.functions[1], &[receiver, arg]).unwrap();
    let cold = dispatch_vcall_slow_hits();
    assert!(matches!(call(object, Value::Null), ExecOutcome::Returned(Some(Value::Null))));
    let warm = dispatch_vcall_slow_hits();
    assert_eq!(warm, cold + 1);
    assert!(matches!(call(object, Value::I64(42)), ExecOutcome::Returned(Some(Value::I64(42)))));
    assert_eq!(dispatch_vcall_slow_hits(), warm);
    assert!(matches!(call(Value::Null, Value::Null), ExecOutcome::Thrown(_)));
    assert_eq!(dispatch_vcall_slow_hits(), warm + 1);
}

#[test]
fn virtual_scalar_leaf_reuses_cache_without_reentering_core_dispatch() {
    use crate::exec::services::dispatch_vcall_slow_hits;
    use crate::object::tokens::{alloc_type_id_block, TypeId};
    use crate::object::{NativeData, TypeDesc};
    use crate::zpkg::ir::reg_type::IrType;

    let site = Instruction::VCall(Box::new(VCallInsn {
        dst: 1,
        obj: 0,
        method: "Step".into(),
        args: Box::new([1]),
        method_type_args: Box::default(),
    }));
    let mut inc = func(
        "Inc.Step",
        2,
        false,
        vec![
            Instruction::ConstI64 { dst: 2, val: 5 },
            Instruction::Add { dst: 3, a: 1, b: 2 },
        ],
        Some(3),
    );
    inc.reg_types = Box::from([IrType::Ref, IrType::I64, IrType::I64, IrType::I64]);
    let mut rev = func(
        "Rev.Step",
        2,
        false,
        vec![
            Instruction::ConstI64 { dst: 2, val: 11 },
            Instruction::Sub { dst: 3, a: 2, b: 1 },
        ],
        Some(3),
    );
    rev.reg_types = Box::from([IrType::Ref, IrType::I64, IrType::I64, IrType::I64]);
    let module = module_of(vec![inc, rev, func("Call", 2, true, vec![site], Some(1))]);
    let vm = VmContext::new();
    let mut cfg = default_config();
    cfg.threshold = 1;
    install(&vm, &module, cfg).unwrap();
    assert!(resolve_id(&vm, 2));

    let ids = alloc_type_id_block(2);
    let make_td = |id, name: &str, target: &str| {
        std::sync::Arc::new(TypeDesc {
            id: TypeId(id),
            name: name.into(),
            class_flags: 0,
            visibility: 0,
            base_name: None,
            fields: Vec::new(),
            field_index: Default::default(),
            vtable: vec![("Step".into(), target.into())],
            owner_assembly: Default::default(), vtable_index: [("Step".into(), 0)].into_iter().collect(),
            cold: None,
        })
    };
    let inc_obj = vm.heap().alloc_object(make_td(ids, "Inc", "Inc.Step"), Vec::new(), NativeData::None);
    let rev_obj = vm.heap().alloc_object(make_td(ids + 1, "Rev", "Rev.Step"), Vec::new(), NativeData::None);
    let call = |receiver, arg| call_fn(&vm, &module, &module.functions[2], &[receiver, arg]).unwrap();

    // First call per receiver populates VCallIc via Core slow path.
    assert!(matches!(call(inc_obj, Value::I64(10)), ExecOutcome::Returned(Some(Value::I64(15)))));
    assert!(matches!(call(rev_obj, Value::I64(3)), ExecOutcome::Returned(Some(Value::I64(8)))));
    // Warm calls hit VCallIc + ScalarIntLeaf directly inside z42-jit (zero Core slow hits).
    let warm = dispatch_vcall_slow_hits();
    const WRAPPED: i64 = i64::MIN + 4;
    assert!(matches!(call(inc_obj, Value::I64(i64::MAX)), ExecOutcome::Returned(Some(Value::I64(WRAPPED)))));
    assert!(matches!(call(rev_obj, Value::I64(4)), ExecOutcome::Returned(Some(Value::I64(7)))));
    assert_eq!(dispatch_vcall_slow_hits(), warm);
    // Null receiver still throws via Core slow path.
    assert!(matches!(call(Value::Null, Value::I64(1)), ExecOutcome::Thrown(_)));
    assert_eq!(dispatch_vcall_slow_hits(), warm + 1);
}

#[test]
fn virtual_scalar_leaf_inline_pic_covers_const_ops_and_overflows() {
    use crate::exec::services::dispatch_vcall_slow_hits;
    use crate::object::tokens::{alloc_type_id_block, TypeId};
    use crate::object::{NativeData, TypeDesc};
    use crate::zpkg::ir::reg_type::IrType;

    // 0-arg Const polymorphic VCall (5 subclasses: 4 fill inline PIC, 5th overflows cleanly).
    let const_site = Instruction::VCall(Box::new(VCallInsn {
        dst: 1,
        obj: 0,
        method: "Tag".into(),
        args: Box::default(),
        method_type_args: Box::default(),
    }));
    let make_const_fn = |name: &str, val: i64| {
        let mut f = func(name, 1, false, vec![Instruction::ConstI64 { dst: 1, val }], Some(1));
        f.reg_types = Box::from([IrType::Ref, IrType::I64]);
        f
    };
    let mut call_const = func("CallTag", 1, true, vec![const_site], Some(1));
    call_const.reg_types = Box::from([IrType::Ref, IrType::I64]);

    // 1-arg unary VCall covering Add, Sub (normalized), ReverseSub, Mul, BitXor, and >i28 literal.
    let unary_site = Instruction::VCall(Box::new(VCallInsn {
        dst: 1,
        obj: 0,
        method: "Op".into(),
        args: Box::new([1]),
        method_type_args: Box::default(),
    }));
    let make_unary_fn = |name: &str, val: i64, op: Instruction| {
        let mut f = func(name, 2, false, vec![Instruction::ConstI64 { dst: 2, val }, op], Some(3));
        f.reg_types = Box::from([IrType::Ref, IrType::I64, IrType::I64, IrType::I64]);
        f
    };
    let mut call_unary = func("CallOp", 2, true, vec![unary_site], Some(1));
    call_unary.reg_types = Box::from([IrType::Ref, IrType::I64]);

    let big_lit: i64 = 1i64 << 40;
    let module = module_of(vec![
        make_const_fn("C0.Tag", 1),
        make_const_fn("C1.Tag", -7),
        make_const_fn("C2.Tag", 42),
        make_const_fn("C3.Tag", 0),
        make_const_fn("C4.Tag", 99),
        call_const,
        make_unary_fn("U0.Op", 5, Instruction::Add { dst: 3, a: 1, b: 2 }),
        make_unary_fn("U1.Op", 3, Instruction::Sub { dst: 3, a: 1, b: 2 }),
        make_unary_fn("U2.Op", 20, Instruction::Sub { dst: 3, a: 2, b: 1 }),
        make_unary_fn("U3.Op", 3, Instruction::Mul { dst: 3, a: 1, b: 2 }),
        make_unary_fn("U4.Op", 0xFF, Instruction::BitXor { dst: 3, a: 1, b: 2 }),
        make_unary_fn("U5.Op", big_lit, Instruction::Add { dst: 3, a: 1, b: 2 }),
        call_unary,
    ]);

    let vm = VmContext::new();
    let mut cfg = default_config();
    cfg.threshold = 1;
    install(&vm, &module, cfg).unwrap();
    assert!(resolve_id(&vm, 5));
    assert!(resolve_id(&vm, 12));

    let ids = alloc_type_id_block(11);
    let make_td = |id, name: &str, method: &str, target: &str| {
        std::sync::Arc::new(TypeDesc {
            id: TypeId(id),
            name: name.into(),
            class_flags: 0,
            visibility: 0,
            base_name: None,
            fields: Vec::new(),
            field_index: Default::default(),
            vtable: vec![(method.into(), target.into())],
            owner_assembly: Default::default(), vtable_index: [(method.into(), 0)].into_iter().collect(),
            cold: None,
        })
    };
    let const_objs: Vec<Value> = [
        ("C0", "C0.Tag"),
        ("C1", "C1.Tag"),
        ("C2", "C2.Tag"),
        ("C3", "C3.Tag"),
        ("C4", "C4.Tag"),
    ]
    .iter()
    .enumerate()
    .map(|(i, (n, t))| vm.heap().alloc_object(make_td(ids + i as u32, n, "Tag", t), Vec::new(), NativeData::None))
    .collect();

    let unary_objs: Vec<Value> = [
        ("U0", "U0.Op"),
        ("U1", "U1.Op"),
        ("U2", "U2.Op"),
        ("U3", "U3.Op"),
        ("U4", "U4.Op"),
        ("U5", "U5.Op"),
    ]
    .iter()
    .enumerate()
    .map(|(i, (n, t))| vm.heap().alloc_object(make_td(ids + 5 + i as u32, n, "Op", t), Vec::new(), NativeData::None))
    .collect();

    // Warm the 4 inline PIC types (round 1 populates VCallIc, round 2 compiles & installs inline PIC).
    let expected_const = [1i64, -7, 42, 0, 99];
    for _ in 0..3 {
        for (obj, exp) in const_objs[..4].iter().zip(&expected_const[..4]) {
            let out = call_fn(&vm, &module, &module.functions[5], &[*obj]).unwrap();
            assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == *exp));
        }
    }
    // 5th type overflows the 4-slot PIC and falls back cleanly without evicting inline PIC entries.
    let out_c4 = call_fn(&vm, &module, &module.functions[5], &[const_objs[4]]).unwrap();
    assert!(matches!(out_c4, ExecOutcome::Returned(Some(Value::I64(99)))));

    let warm_const = dispatch_vcall_slow_hits();
    for (obj, exp) in const_objs[..4].iter().zip(&expected_const[..4]) {
        let out = call_fn(&vm, &module, &module.functions[5], &[*obj]).unwrap();
        assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == *exp));
    }
    assert_eq!(dispatch_vcall_slow_hits(), warm_const);

    let expected_unary = [15i64, 7, 10, 30, 10 ^ 0xFF, 10 + big_lit];
    for _ in 0..3 {
        for (obj, exp) in unary_objs[..4].iter().zip(&expected_unary[..4]) {
            let out = call_fn(&vm, &module, &module.functions[12], &[*obj, Value::I64(10)]).unwrap();
            assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == *exp));
        }
    }
    // 5th type (PIC full) and 6th type (>i28 immediate) fall back cleanly.
    for (obj, exp) in unary_objs[4..].iter().zip(&expected_unary[4..]) {
        let out = call_fn(&vm, &module, &module.functions[12], &[*obj, Value::I64(10)]).unwrap();
        assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == *exp));
    }
    let warm_unary = dispatch_vcall_slow_hits();
    for (obj, exp) in unary_objs[..4].iter().zip(&expected_unary[..4]) {
        let out = call_fn(&vm, &module, &module.functions[12], &[*obj, Value::I64(10)]).unwrap();
        assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == *exp));
    }
    assert_eq!(dispatch_vcall_slow_hits(), warm_unary);
}

#[test]
fn virtual_scalar_leaf_pic_forwards_ref_array_receiver_and_handles_null_slot() {
    use crate::exec::services::dispatch_vcall_slow_hits;
    use crate::object::tokens::{alloc_type_id_block, TypeId};
    use crate::object::{NativeData, TypeDesc};
    use crate::zpkg::ir::reg_type::IrType;

    // Driver: `r2 = arr[idx]; r3 = r2.Step(r3)` (tests adjacent ArrayGet(Ref) -> VCall
    // receiver forwarding into the 2+2 branchless VCall leaf PIC across slots 0..3 and Null).
    let make_unary_fn = |name: &str, val: i64, op: Instruction| {
        let mut f = func(
            name,
            2,
            false,
            vec![Instruction::ConstI64 { dst: 2, val }, op],
            Some(3),
        );
        f.reg_types = Box::from([IrType::Ref, IrType::I64, IrType::I64, IrType::I64]);
        f
    };
    let mut driver = func(
        "DispatchFromArray",
        3,
        true,
        vec![
            Instruction::ArrayGet {
                dst: 3,
                arr: 0,
                idx: 1,
            },
            Instruction::VCall(Box::new(VCallInsn {
                dst: 4,
                obj: 3,
                method: "Step".into(),
                args: Box::new([2]),
                method_type_args: Box::default(),
            })),
        ],
        Some(4),
    );
    driver.reg_types = Box::from([
        IrType::Ref,
        IrType::I32,
        IrType::I64,
        IrType::Ref,
        IrType::I64,
    ]);

    let module = module_of(vec![
        make_unary_fn("S0.Step", 1, Instruction::Add { dst: 3, a: 1, b: 2 }),
        make_unary_fn("S1.Step", 1, Instruction::Sub { dst: 3, a: 1, b: 2 }),
        make_unary_fn("S2.Step", 2, Instruction::Mul { dst: 3, a: 1, b: 2 }),
        make_unary_fn("S3.Step", 7, Instruction::BitXor { dst: 3, a: 1, b: 2 }),
        driver,
    ]);

    let vm = VmContext::new();
    let mut cfg = default_config();
    cfg.threshold = 1;
    install(&vm, &module, cfg).unwrap();
    assert!(resolve_id(&vm, 4));

    let ids = alloc_type_id_block(4);
    let make_obj = |offset: u32, name: &str, target: &str| {
        let td = std::sync::Arc::new(TypeDesc {
            id: TypeId(ids + offset),
            name: name.into(),
            class_flags: 0,
            visibility: 0,
            base_name: None,
            fields: Vec::new(),
            field_index: Default::default(),
            vtable: vec![("Step".into(), target.into())],
            owner_assembly: Default::default(), vtable_index: [("Step".into(), 0)].into_iter().collect(),
            cold: None,
        });
        vm.heap().alloc_object(td, Vec::new(), NativeData::None)
    };
    let arr = vm.heap().alloc_array_typed(
        "Stepper",
        vec![
        make_obj(0, "S0", "S0.Step"),
        make_obj(1, "S1", "S1.Step"),
        make_obj(2, "S2", "S2.Step"),
        make_obj(3, "S3", "S3.Step"),
        Value::Null,
    ]);
    let expected = [11i64, 9, 20, 10 ^ 7];

    // Warm all 4 PIC slots (slots 0..1 hot branchless select, slots 2..3 cold branchless select).
    for _ in 0..2 {
        for (i, &exp) in expected.iter().enumerate() {
            let out = call_fn(
                &vm,
                &module,
                &module.functions[4],
                &[arr, Value::I64(i as i64), Value::I64(10)],
            )
            .unwrap();
            assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == exp));
        }
    }
    let warm = dispatch_vcall_slow_hits();
    for (i, &exp) in expected.iter().enumerate() {
        let out = call_fn(
            &vm,
            &module,
            &module.functions[4],
            &[arr, Value::I64(i as i64), Value::I64(10)],
        )
        .unwrap();
        assert!(matches!(out, ExecOutcome::Returned(Some(Value::I64(v))) if v == exp));
    }
    assert_eq!(dispatch_vcall_slow_hits(), warm);

    // Null element forwarded from ArrayGet(Ref) must still trip slow path and throw.
    let null_out = call_fn(
        &vm,
        &module,
        &module.functions[4],
        &[arr, Value::I64(4), Value::I64(10)],
    )
    .unwrap();
    assert!(matches!(null_out, ExecOutcome::Thrown(_)));
    assert_eq!(dispatch_vcall_slow_hits(), warm + 1);
}

#[test]
fn virtual_scalar_leaf_pic_handles_primitive_i64_identity_and_eq() {
    use crate::exec::services::dispatch_vcall_slow_hits;
    use crate::object::tokens::{alloc_type_id_block, TypeId};
    use crate::object::{NativeData, TypeDesc};
    use crate::zpkg::ir::reg_type::IrType;

    let make_module = || {
        // `Std.Int32.GetHashCode`: identity leaf (`return this`), with `IrType::Ref` on reg 0
        // matching `z42c` FunctionEmitter's convention for all instance methods.
        let mut int_hash = func("Std.Int32.GetHashCode", 1, false, vec![], Some(0));
        int_hash.reg_types = Box::from([IrType::Ref]);

        // `BoxedHash.GetHashCode`: object constant leaf coexisting in the same polymorphic PIC.
        let mut obj_hash = func(
            "BoxedHash.GetHashCode",
            1,
            false,
            vec![Instruction::ConstI64 { dst: 1, val: 777 }],
            Some(1),
        );
        obj_hash.reg_types = Box::from([IrType::Ref, IrType::I32]);

        // `Std.Int32.Equals`: equality leaf (`return this == other`), `IrType::Ref` on reg 0.
        let mut int_eq = func(
            "Std.Int32.Equals",
            2,
            false,
            vec![Instruction::Eq { dst: 2, a: 0, b: 1 }],
            Some(2),
        );
        int_eq.reg_types = Box::from([IrType::Ref, IrType::I32, IrType::Bool]);

        let mut call_hash = func(
            "CallHash",
            1,
            true,
            vec![Instruction::VCall(Box::new(VCallInsn {
                dst: 1,
                obj: 0,
                method: "GetHashCode".into(),
                args: Box::default(),
                method_type_args: Box::default(),
            }))],
            Some(1),
        );
        call_hash.reg_types = Box::from([IrType::Unknown, IrType::I32]);

        let mut call_eq = func(
            "CallEq",
            2,
            true,
            vec![Instruction::VCall(Box::new(VCallInsn {
                dst: 2,
                obj: 0,
                method: "Equals".into(),
                args: Box::new([1]),
                method_type_args: Box::default(),
            }))],
            Some(2),
        );
        call_eq.reg_types = Box::from([IrType::Unknown, IrType::Unknown, IrType::Bool]);

        // `if (a.Equals(b)) return 1; else return 0;` — the Bool is only consumed by the
        // tail `BrCond`, so the JIT may forward it without a `frame.regs` store.
        let branch_eq = |name: &str, keep_bool: bool| {
            let mut f = func(
                name,
                2,
                true,
                vec![Instruction::VCall(Box::new(VCallInsn {
                    dst: 2,
                    obj: 0,
                    method: "Equals".into(),
                    args: Box::new([1]),
                    method_type_args: Box::default(),
                }))],
                None,
            );
            f.blocks[0].terminator = Terminator::BrCond {
                cond: 2,
                true_label: "yes".into(),
                false_label: "no".into(),
            };
            let arm = |label: &'static str, val: i64| BasicBlock {
                label: label.into(),
                instructions: if keep_bool {
                    vec![]
                } else {
                    vec![Instruction::ConstI64 { dst: 3, val }]
                },
                terminator: Terminator::Ret { reg: Some(if keep_bool { 2 } else { 3 }) },
            };
            f.blocks.push(arm("yes", 1));
            f.blocks.push(arm("no", 0));
            f.reg_types =
                Box::from([IrType::Unknown, IrType::Unknown, IrType::Bool, IrType::I64]);
            f.prepare();
            f
        };

        module_of(vec![
            int_hash,
            obj_hash,
            int_eq,
            call_hash,
            call_eq,
            branch_eq("CallEqBranch", false),
            branch_eq("CallEqBranchKeep", true),
        ])
    };

    for use_jit in [false, true] {
        let module = make_module();
        let vm = VmContext::new();
        if use_jit {
            let mut cfg = default_config();
            cfg.threshold = 1;
            install(&vm, &module, cfg).unwrap();
            assert!(resolve_id(&vm, 3));
            assert!(resolve_id(&vm, 4));
        }

        let td = std::sync::Arc::new(TypeDesc {
            id: TypeId(alloc_type_id_block(1)),
            name: "BoxedHash".into(),
            class_flags: 0,
            visibility: 0,
            base_name: None,
            fields: Vec::new(),
            field_index: Default::default(),
            vtable: vec![("GetHashCode".into(), "BoxedHash.GetHashCode".into())],
            owner_assembly: Default::default(), vtable_index: [("GetHashCode".into(), 0)].into_iter().collect(),
            cold: None,
        });
        let boxed = vm.heap().alloc_object(td, Vec::new(), NativeData::None);

        let invoke = |func_idx: usize, args: &[Value]| -> ExecOutcome {
            if use_jit {
                call_fn(&vm, &module, &module.functions[func_idx], args).unwrap()
            } else {
                crate::exec::engine::invoke_args(
                    &vm,
                    &module,
                    &module.functions[func_idx],
                    crate::exec::args::CallArgs::Values(args),
                    &[],
                )
                .unwrap()
            }
        };

        // Warm both Identity (I64) and Const (Object) in the same PIC.
        for _ in 0..3 {
            let out_i = invoke(3, &[Value::I64(42)]);
            assert!(matches!(out_i, ExecOutcome::Returned(Some(Value::I64(42)))));
            let out_o = invoke(3, &[boxed]);
            assert!(matches!(out_o, ExecOutcome::Returned(Some(Value::I64(777)))));
        }
        let warm_hash = dispatch_vcall_slow_hits();
        assert!(matches!(
            invoke(3, &[Value::I64(-99)]),
            ExecOutcome::Returned(Some(Value::I64(-99)))
        ));
        assert!(matches!(
            invoke(3, &[boxed]),
            ExecOutcome::Returned(Some(Value::I64(777)))
        ));
        assert_eq!(
            dispatch_vcall_slow_hits(),
            warm_hash,
            "warm Identity/Const VCall PIC should avoid Core slow path (use_jit={use_jit})"
        );

        // Warm Eq (I64, I64) -> Bool.
        for _ in 0..3 {
            assert!(matches!(
                invoke(4, &[Value::I64(17), Value::I64(17)]),
                ExecOutcome::Returned(Some(Value::Bool(true)))
            ));
            assert!(matches!(
                invoke(4, &[Value::I64(17), Value::I64(18)]),
                ExecOutcome::Returned(Some(Value::Bool(false)))
            ));
        }
        let warm_eq = dispatch_vcall_slow_hits();
        assert!(matches!(
            invoke(4, &[Value::I64(0), Value::I64(0)]),
            ExecOutcome::Returned(Some(Value::Bool(true)))
        ));
        assert!(matches!(
            invoke(4, &[Value::I64(-5), Value::I64(5)]),
            ExecOutcome::Returned(Some(Value::Bool(false)))
        ));
        assert_eq!(
            dispatch_vcall_slow_hits(),
            warm_eq,
            "warm Eq VCall PIC should avoid Core slow path (use_jit={use_jit})"
        );

        // Non-I64 argument with zero payload (Null) must NOT match I64(0) in the fast path.
        assert!(matches!(
            invoke(4, &[Value::I64(0), Value::Null]),
            ExecOutcome::Returned(Some(Value::Bool(false)))
        ));

        // Bool result consumed directly by `BrCond` (dead and live bool variants):
        // fast path, PIC hit without slow dispatch, and slow fallback must agree.
        if use_jit {
            assert!(resolve_id(&vm, 5));
            assert!(resolve_id(&vm, 6));
        }
        for _ in 0..3 {
            assert!(matches!(
                invoke(5, &[Value::I64(9), Value::I64(9)]),
                ExecOutcome::Returned(Some(Value::I64(1)))
            ));
            assert!(matches!(
                invoke(6, &[Value::I64(9), Value::I64(8)]),
                ExecOutcome::Returned(Some(Value::Bool(false)))
            ));
        }
        let warm_br = dispatch_vcall_slow_hits();
        for (a, b, want) in [(3i64, 3i64, true), (3, -3, false), (i64::MIN, i64::MIN, true)] {
            assert!(matches!(
                invoke(5, &[Value::I64(a), Value::I64(b)]),
                ExecOutcome::Returned(Some(Value::I64(n))) if n == want as i64
            ));
            assert!(matches!(
                invoke(6, &[Value::I64(a), Value::I64(b)]),
                ExecOutcome::Returned(Some(Value::Bool(v))) if v == want
            ));
        }
        assert_eq!(
            dispatch_vcall_slow_hits(),
            warm_br,
            "warm branch-consumed Eq VCall PIC should avoid Core slow path (use_jit={use_jit})"
        );
        assert!(matches!(
            invoke(5, &[Value::I64(0), Value::Null]),
            ExecOutcome::Returned(Some(Value::I64(0)))
        ));
        assert!(matches!(
            invoke(6, &[Value::I64(0), Value::Null]),
            ExecOutcome::Returned(Some(Value::Bool(false)))
        ));
    }
}

#[test]
fn vcall_direct_ic_handles_type_id_zero_and_polymorphic_fallback() {
    use crate::exec::services::dispatch_vcall_slow_hits;
    use crate::object::tokens::TypeId;
    use crate::object::{FieldSlot, NativeData, TypeDesc};
    use crate::zpkg::ir::FieldGetInsn;
    use crate::zpkg::IrType;

    let make_td = |id: u32, name: &str, base_name: Option<&str>, target: &str| {
        std::sync::Arc::new(TypeDesc {
            id: TypeId(id),
            name: name.into(),
            class_flags: 0,
            visibility: 0,
            base_name: base_name.map(Into::into),
            fields: vec![FieldSlot {
                name: "Step".into(),
                type_tag: "int".into(),
                visibility: 0,
            }],
            field_index: [("Step".into(), 0)].into_iter().collect(),
            vtable: vec![("Advance".into(), target.into())],
            owner_assembly: Default::default(), vtable_index: [("Advance".into(), 0)].into_iter().collect(),
            cold: None,
        })
    };

    let make_advance = |fn_name: &str, doubled: bool| {
        let mut insns = vec![Instruction::FieldGet(Box::new(FieldGetInsn {
            dst: 2,
            obj: 0,
            field_name: "Step".into(),
        }))];
        if doubled {
            insns.push(Instruction::Add { dst: 2, a: 2, b: 2 });
        }
        insns.push(Instruction::Add { dst: 3, a: 1, b: 2 });
        let mut f = func(fn_name, 2, false, insns, Some(3));
        f.reg_types = Box::from([IrType::Ref, IrType::I32, IrType::I32, IrType::I32]);
        f.max_reg = 3;
        f.prepare();
        f
    };

    let mut drive = Function::new(crate::zpkg::ir::Function {
        name: "Drive".into(),
        param_count: 2,
        ret_type: "int".to_string(),
        param_types: Box::new([]),
        param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![
            BasicBlock {
                label: "entry".into(),
                instructions: vec![
                    Instruction::ConstI64 { dst: 2, val: 0 },
                    Instruction::ConstI64 { dst: 3, val: 0 },
                    Instruction::ConstI64 { dst: 4, val: 1 },
                    Instruction::Lt { dst: 5, a: 3, b: 1 },
                ],
                terminator: Terminator::BrCond {
                    cond: 5,
                    true_label: "body".into(),
                    false_label: "done".into(),
                },
            },
            BasicBlock {
                label: "body".into(),
                instructions: vec![
                    Instruction::VCall(Box::new(VCallInsn {
                        dst: 2,
                        obj: 0,
                        method: "Advance".into(),
                        args: Box::new([2]),
                        method_type_args: Box::default(),
                    })),
                    Instruction::Add { dst: 3, a: 3, b: 4 },
                    Instruction::Lt { dst: 5, a: 3, b: 1 },
                ],
                terminator: Terminator::BrCond {
                    cond: 5,
                    true_label: "body".into(),
                    false_label: "done".into(),
                },
            },
            BasicBlock {
                label: "done".into(),
                instructions: vec![],
                terminator: Terminator::Ret { reg: Some(2) },
            },
        ],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 2,
        params_from: 0xFF,
        max_reg: 5,
        cold: None,
        reg_types: Box::from([
            IrType::Ref,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::I32,
            IrType::Bool,
        ]),
        block_index: [
            ("entry".to_string(), 0),
            ("body".to_string(), 1),
            ("done".to_string(), 2),
        ]
        .into_iter()
        .collect(),
        branch_targets: Vec::new(),
        frame_meta: std::sync::OnceLock::new(),
    });
    drive.prepare();

    let base_td = make_td(0, "Base", None, "Base.Advance");
    let sub_td = make_td(1, "Sub", Some("Base"), "Sub.Advance");
    let sub2_td = make_td(2, "Sub2", Some("Base"), "Sub2.Advance");
    let module = module_of(vec![
        make_advance("Base.Advance", false),
        make_advance("Sub.Advance", true),
        make_advance("Sub2.Advance", false),
        drive,
    ]);
    let drive_fn = &module.functions[3];

    let vm = VmContext::new();
    let mut cfg = default_config();
    cfg.threshold = 1;
    install(&vm, &module, cfg).unwrap();
    assert!(resolve_id(&vm, 0));
    assert!(resolve_id(&vm, 1));
    assert!(resolve_id(&vm, 2));
    assert!(resolve_id(&vm, 3));

    let base_obj = vm.heap().alloc_object(base_td, vec![Value::I64(3)], NativeData::None);
    let sub_obj = vm.heap().alloc_object(sub_td, vec![Value::I64(3)], NativeData::None);
    let sub2_obj = vm.heap().alloc_object(sub2_td, vec![Value::I64(5)], NativeData::None);

    // Warm bimorphic slots: TypeId(0) -> slot 0, TypeId(1) -> slot 1.
    assert!(matches!(
        call_fn(&vm, &module, drive_fn, &[base_obj, Value::I64(8)]),
        Ok(ExecOutcome::Returned(Some(Value::I64(24))))
    ));
    assert!(matches!(
        call_fn(&vm, &module, drive_fn, &[sub_obj, Value::I64(10)]),
        Ok(ExecOutcome::Returned(Some(Value::I64(60))))
    ));
    let warm_slow = dispatch_vcall_slow_hits();
    assert!(matches!(
        call_fn(&vm, &module, drive_fn, &[base_obj, Value::I64(100)]),
        Ok(ExecOutcome::Returned(Some(Value::I64(300))))
    ));
    assert!(matches!(
        call_fn(&vm, &module, drive_fn, &[sub_obj, Value::I64(50)]),
        Ok(ExecOutcome::Returned(Some(Value::I64(300))))
    ));
    assert_eq!(
        dispatch_vcall_slow_hits(),
        warm_slow,
        "warm bimorphic TypeId(0)/TypeId(1) non-leaf VCalls must stay on inline direct-call IC"
    );

    // Third subclass (TypeId(2)) at the same call site must fall back cleanly (megamorphic)
    // without evicting the first two cached slots.
    let sub2_jit = call_fn(&vm, &module, drive_fn, &[sub2_obj, Value::I64(10)]);
    let sub2_interp = invoke_baseline(&vm, &module, drive_fn, &[sub2_obj, Value::I64(10)]);
    assert!(matches!(
        (sub2_jit, sub2_interp),
        (
            Ok(ExecOutcome::Returned(Some(Value::I64(50)))),
            Ok(ExecOutcome::Returned(Some(Value::I64(50)))),
        )
    ));
    let after_mega = dispatch_vcall_slow_hits();
    assert!(matches!(
        call_fn(&vm, &module, drive_fn, &[base_obj, Value::I64(20)]),
        Ok(ExecOutcome::Returned(Some(Value::I64(60))))
    ));
    assert!(matches!(
        call_fn(&vm, &module, drive_fn, &[sub_obj, Value::I64(20)]),
        Ok(ExecOutcome::Returned(Some(Value::I64(120))))
    ));
    assert_eq!(
        dispatch_vcall_slow_hits(),
        after_mega,
        "megamorphic receiver must not evict pinned bimorphic direct-call IC slots"
    );

    // Null receiver must throw identically in both engines.
    assert!(matches!(
        call_fn(&vm, &module, drive_fn, &[Value::Null, Value::I64(1)]),
        Ok(ExecOutcome::Thrown(_))
    ));
    assert!(matches!(
        invoke_baseline(&vm, &module, drive_fn, &[Value::Null, Value::I64(1)]),
        Ok(ExecOutcome::Thrown(_))
    ));
}

#[test]
fn vcall_field_expr_pic_handles_nullary_unary_and_polymorphic_fallback() {
    use crate::exec::services::dispatch_vcall_slow_hits;
    use crate::object::tokens::TypeId;
    use crate::object::{FieldSlot, NativeData, TypeDesc};
    use crate::zpkg::ir::FieldGetInsn;
    use crate::zpkg::IrType;

    let make_td = |id: u32, name: &str, base_name: Option<&str>, count_fn: &str, adv_fn: &str| {
        std::sync::Arc::new(TypeDesc {
            id: TypeId(id),
            name: name.into(),
            class_flags: 0,
            visibility: 0,
            base_name: base_name.map(Into::into),
            fields: vec![
                FieldSlot { name: "Cap".into(), type_tag: "int".into(), visibility: 0 },
                FieldSlot { name: "Top".into(), type_tag: "int".into(), visibility: 0 },
            ],
            field_index: [("Cap".into(), 0), ("Top".into(), 1)].into_iter().collect(),
            vtable: vec![
                ("Count".into(), count_fn.into()),
                ("Advance".into(), adv_fn.into()),
            ],
            owner_assembly: Default::default(), vtable_index: [("Count".into(), 0), ("Advance".into(), 1)].into_iter().collect(),
            cold: None,
        })
    };

    let make_count = |fn_name: &str, is_add: bool| {
        let op = if is_add {
            Instruction::Add { dst: 3, a: 1, b: 2 }
        } else {
            Instruction::Sub { dst: 3, a: 1, b: 2 }
        };
        let mut f = func(
            fn_name,
            1,
            false,
            vec![
                Instruction::FieldGet(Box::new(FieldGetInsn { dst: 1, obj: 0, field_name: "Cap".into() })),
                Instruction::FieldGet(Box::new(FieldGetInsn { dst: 2, obj: 0, field_name: "Top".into() })),
                op,
            ],
            Some(3),
        );
        f.reg_types = Box::from([IrType::Ref, IrType::Unknown, IrType::Unknown, IrType::I32]);
        f.max_reg = 3;
        f.prepare();
        f
    };

    let make_adv = |fn_name: &str, reverse: bool| {
        let op = if reverse {
            Instruction::Sub { dst: 3, a: 2, b: 1 }
        } else {
            Instruction::Add { dst: 3, a: 1, b: 2 }
        };
        let mut f = func(
            fn_name,
            2,
            false,
            vec![
                Instruction::FieldGet(Box::new(FieldGetInsn { dst: 2, obj: 0, field_name: "Cap".into() })),
                op,
            ],
            Some(3),
        );
        f.reg_types = Box::from([IrType::Ref, IrType::I32, IrType::Unknown, IrType::I32]);
        f.max_reg = 3;
        f.prepare();
        f
    };

    let make_loop = |name: &str, vcall: Instruction| {
        let mut f = Function::new(crate::zpkg::ir::Function {
            name: name.into(),
            param_count: 2,
            ret_type: "int".to_string(),
            param_types: Box::new([]),
            param_names: Box::new([]),
            exec_mode: ExecMode::Interp,
            blocks: vec![
                BasicBlock {
                    label: "entry".into(),
                    instructions: vec![
                        Instruction::ConstI64 { dst: 2, val: 0 },
                        Instruction::ConstI64 { dst: 3, val: 0 },
                        Instruction::ConstI64 { dst: 4, val: 1 },
                        Instruction::Lt { dst: 5, a: 3, b: 1 },
                    ],
                    terminator: Terminator::BrCond {
                        cond: 5,
                        true_label: "body".into(),
                        false_label: "done".into(),
                    },
                },
                BasicBlock {
                    label: "body".into(),
                    instructions: vec![
                        vcall,
                        Instruction::Add { dst: 6, a: 6, b: 2 },
                        Instruction::Add { dst: 3, a: 3, b: 4 },
                        Instruction::Lt { dst: 5, a: 3, b: 1 },
                    ],
                    terminator: Terminator::BrCond {
                        cond: 5,
                        true_label: "body".into(),
                        false_label: "done".into(),
                    },
                },
                BasicBlock {
                    label: "done".into(),
                    instructions: vec![],
                    terminator: Terminator::Ret { reg: Some(6) },
                },
            ],
            is_static: true,
            visibility: 0,
            method_flags: 0,
            min_arg: 2,
            params_from: 0xFF,
            max_reg: 6,
            cold: None,
            reg_types: Box::from([
                IrType::Ref, IrType::I32, IrType::I32, IrType::I32, IrType::I32, IrType::Bool, IrType::I32,
            ]),
            block_index: [("entry".into(), 0), ("body".into(), 1), ("done".into(), 2)].into_iter().collect(),
            branch_targets: Vec::new(),
            frame_meta: std::sync::OnceLock::new(),
        });
        f.prepare();
        f
    };

    let c_vcall = Instruction::VCall(Box::new(VCallInsn {
        dst: 2, obj: 0, method: "Count".into(), args: Box::new([]), method_type_args: Box::default(),
    }));
    let a_vcall = Instruction::VCall(Box::new(VCallInsn {
        dst: 2, obj: 0, method: "Advance".into(), args: Box::new([2]), method_type_args: Box::default(),
    }));
    let mut drive_count = make_loop("DriveCount", c_vcall);
    let mut drive_adv = make_loop("DriveAdv", a_vcall);
    // Initialize accumulator reg 6 in entry block.
    drive_count.blocks[0].instructions.insert(0, Instruction::ConstI64 { dst: 6, val: 0 });
    drive_adv.blocks[0].instructions.insert(0, Instruction::ConstI64 { dst: 6, val: 0 });

    let t0 = make_td(0, "T0", None, "T0.Count", "T0.Advance");
    let t1 = make_td(1, "T1", Some("T0"), "T1.Count", "T1.Advance");
    let t2 = make_td(2, "T2", Some("T0"), "T2.Count", "T2.Advance");
    let module = module_of(vec![
        make_count("T0.Count", false), // Cap - Top
        make_count("T1.Count", true),  // Cap + Top
        make_count("T2.Count", false), // Cap - Top
        make_adv("T0.Advance", false), // arg + Cap
        make_adv("T1.Advance", true),  // Cap - arg
        make_adv("T2.Advance", false), // arg + Cap
        drive_count,
        drive_adv,
    ]);
    let dc_fn = &module.functions[6];
    let da_fn = &module.functions[7];

    let vm = VmContext::new();
    let mut cfg = default_config();
    cfg.threshold = 1;
    install(&vm, &module, cfg).unwrap();
    for i in 0..8 {
        assert!(resolve_id(&vm, i));
    }

    let o0 = vm.heap().alloc_object(t0, vec![Value::I64(10), Value::I64(3)], NativeData::None);
    let o1 = vm.heap().alloc_object(t1, vec![Value::I64(10), Value::I64(3)], NativeData::None);
    let o2 = vm.heap().alloc_object(t2, vec![Value::I64(9), Value::I64(4)], NativeData::None);

    // Warm nullary Count() (Cap - Top = 7, Cap + Top = 13) and megamorphic o2 (9 - 4 = 5).
    for (obj, n, expected) in [(o0, 4, 28), (o1, 4, 52), (o0, 10, 70), (o1, 10, 130), (o2, 4, 20)] {
        let jit = call_fn(&vm, &module, dc_fn, &[obj, Value::I64(n)]);
        let interp = invoke_baseline(&vm, &module, dc_fn, &[obj, Value::I64(n)]);
        assert!(
            matches!((jit, interp), (Ok(ExecOutcome::Returned(Some(Value::I64(a)))), Ok(ExecOutcome::Returned(Some(Value::I64(b))))) if a == expected && b == expected),
            "Count mismatch for expected={expected}"
        );
    }
    let slow_before = dispatch_vcall_slow_hits();
    assert!(matches!(call_fn(&vm, &module, dc_fn, &[o0, Value::I64(20)]), Ok(ExecOutcome::Returned(Some(Value::I64(140))))));
    assert!(matches!(call_fn(&vm, &module, dc_fn, &[o1, Value::I64(20)]), Ok(ExecOutcome::Returned(Some(Value::I64(260))))));
    assert_eq!(dispatch_vcall_slow_hits(), slow_before);

    // Warm unary Advance(arg): o0 is arg+10 (0->10->20->30, sum=60), o1 is 10-arg (0->10->0->10, sum=20), o2 is arg+9 (0->9->18, sum=27).
    for (obj, n, expected) in [(o0, 3, 60), (o1, 3, 20), (o0, 3, 60), (o1, 3, 20), (o2, 2, 27)] {
        let jit = call_fn(&vm, &module, da_fn, &[obj, Value::I64(n)]);
        let interp = invoke_baseline(&vm, &module, da_fn, &[obj, Value::I64(n)]);
        assert!(
            matches!((jit, interp), (Ok(ExecOutcome::Returned(Some(Value::I64(a)))), Ok(ExecOutcome::Returned(Some(Value::I64(b))))) if a == expected && b == expected),
            "Advance mismatch for expected={expected}"
        );
    }
    let slow_before = dispatch_vcall_slow_hits();
    assert!(matches!(call_fn(&vm, &module, da_fn, &[o0, Value::I64(3)]), Ok(ExecOutcome::Returned(Some(Value::I64(60))))));
    assert!(matches!(call_fn(&vm, &module, da_fn, &[o1, Value::I64(3)]), Ok(ExecOutcome::Returned(Some(Value::I64(20))))));
    assert_eq!(dispatch_vcall_slow_hits(), slow_before);

    // Null receiver throws identically in both engines.
    assert!(matches!(call_fn(&vm, &module, dc_fn, &[Value::Null, Value::I64(1)]), Ok(ExecOutcome::Thrown(_))));
    assert!(matches!(call_fn(&vm, &module, da_fn, &[Value::Null, Value::I64(1)]), Ok(ExecOutcome::Thrown(_))));
}

#[test]
fn vcall_expr_specialized_pic_handles_f64_arg_field_str_len_and_fallbacks() {
    use crate::exec::services::dispatch_vcall_slow_hits;
    use crate::object::tokens::TypeId;
    use crate::object::{FieldSlot, NativeData, TypeDesc};
    use crate::zpkg::ir::{BuiltinInsn, FieldGetInsn};
    use crate::zpkg::IrType;

    let make_td = |id: u32, name: &str, base_name: Option<&str>, adj: &str, read: &str, size: &str| {
        std::sync::Arc::new(TypeDesc {
            id: TypeId(id),
            name: name.into(),
            class_flags: 0,
            visibility: 0,
            base_name: base_name.map(Into::into),
            fields: Vec::new(),
            field_index: Default::default(),
            vtable: vec![
                ("Adjust".into(), adj.into()),
                ("Read".into(), read.into()),
                ("Size".into(), size.into()),
            ],
            owner_assembly: Default::default(), vtable_index: [("Adjust".into(), 0), ("Read".into(), 1), ("Size".into(), 2)]
                .into_iter()
                .collect(),
            cold: None,
        })
    };

    let make_item_td = |id: u32, name: &str, leading_pad: bool| {
        let mut fields = Vec::new();
        let mut field_index = Vec::new();
        if leading_pad {
            fields.push(FieldSlot { name: "Pad".into(), type_tag: "int".into(), visibility: 0 });
            field_index.push(("Pad".into(), 0usize));
        }
        let amount_idx = fields.len();
        fields.push(FieldSlot { name: "Amount".into(), type_tag: "int".into(), visibility: 0 });
        field_index.push(("Amount".into(), amount_idx));
        std::sync::Arc::new(TypeDesc {
            id: TypeId(id),
            name: name.into(),
            class_flags: 0,
            visibility: 0,
            base_name: None,
            fields,
            field_index: field_index.into_iter().collect(),
            vtable: Vec::new(),
            owner_assembly: Default::default(), vtable_index: Default::default(),
            cold: None,
        })
    };

    let make_adjust = |name: &str, imm: f64, is_add: bool| {
        let op = if is_add {
            Instruction::Add { dst: 3, a: 1, b: 2 }
        } else {
            Instruction::Sub { dst: 3, a: 1, b: 2 }
        };
        let mut f = func(
            name,
            2,
            false,
            vec![Instruction::ConstF64 { dst: 2, val: imm }, op],
            Some(3),
        );
        f.reg_types = Box::from([IrType::Ref, IrType::F64, IrType::F64, IrType::F64]);
        f.max_reg = 3;
        f.prepare();
        f
    };
    let make_read = |name: &str, imm: i64, is_add: bool| {
        let op = if is_add {
            Instruction::Add { dst: 4, a: 2, b: 3 }
        } else {
            Instruction::Sub { dst: 4, a: 2, b: 3 }
        };
        let mut f = func(
            name,
            2,
            false,
            vec![
                Instruction::FieldGet(Box::new(FieldGetInsn {
                    dst: 2,
                    obj: 1,
                    field_name: "Amount".into(),
                })),
                Instruction::ConstI64 { dst: 3, val: imm },
                op,
            ],
            Some(4),
        );
        f.reg_types = Box::from([IrType::Ref, IrType::Ref, IrType::Unknown, IrType::I64, IrType::I32]);
        f.max_reg = 4;
        f.prepare();
        f
    };
    let make_size = |name: &str, imm: i64, is_add: bool| {
        let op = if is_add {
            Instruction::Add { dst: 4, a: 2, b: 3 }
        } else {
            Instruction::Sub { dst: 4, a: 2, b: 3 }
        };
        let mut f = func(
            name,
            2,
            false,
            vec![
                Instruction::VCall(Box::new(VCallInsn {
                    dst: 2,
                    obj: 1,
                    method: "get_Length".into(),
                    args: Box::new([]),
                    method_type_args: Box::default(),
                })),
                Instruction::ConstI64 { dst: 3, val: imm },
                op,
            ],
            Some(4),
        );
        f.reg_types = Box::from([IrType::Ref, IrType::Str, IrType::Unknown, IrType::I64, IrType::I32]);
        f.max_reg = 4;
        f.prepare();
        f
    };

    let mut str_len_fn = func(
        "Std.String.get_Length",
        1,
        false,
        vec![Instruction::Builtin(Box::new(BuiltinInsn {
            dst: 1,
            name: "__str_length".into(),
            args: Box::new([0]),
        }))],
        Some(1),
    );
    str_len_fn.reg_types = Box::from([IrType::Str, IrType::I64]);
    str_len_fn.max_reg = 1;
    str_len_fn.prepare();

    // `value = target.Adjust(value)` exercises dst == arg0 in-place overwrite.
    let mut call_adj = func(
        "CallAdjust",
        2,
        true,
        vec![Instruction::VCall(Box::new(VCallInsn {
            dst: 1,
            obj: 0,
            method: "Adjust".into(),
            args: Box::new([1]),
            method_type_args: Box::default(),
        }))],
        Some(1),
    );
    call_adj.reg_types = Box::from([IrType::Ref, IrType::F64]);
    call_adj.max_reg = 1;
    call_adj.prepare();

    let mut call_read = func(
        "CallRead",
        2,
        true,
        vec![Instruction::VCall(Box::new(VCallInsn {
            dst: 2,
            obj: 0,
            method: "Read".into(),
            args: Box::new([1]),
            method_type_args: Box::default(),
        }))],
        Some(2),
    );
    call_read.reg_types = Box::from([IrType::Ref, IrType::Ref, IrType::I32]);
    call_read.max_reg = 2;
    call_read.prepare();

    let mut call_size = func(
        "CallSize",
        2,
        true,
        vec![Instruction::VCall(Box::new(VCallInsn {
            dst: 2,
            obj: 0,
            method: "Size".into(),
            args: Box::new([1]),
            method_type_args: Box::default(),
        }))],
        Some(2),
    );
    call_size.reg_types = Box::from([IrType::Ref, IrType::Str, IrType::I32]);
    call_size.max_reg = 2;
    call_size.prepare();

    let mut module = module_of(vec![
        str_len_fn,
        make_adjust("T0.Adjust", 5.0, true),
        make_adjust("T1.Adjust", 3.0, false),
        make_adjust("T2.Adjust", 2.0, true),
        make_read("T0.Read", 1, true),
        make_read("T1.Read", 1, false),
        make_read("T2.Read", 2, true),
        make_size("T0.Size", 1, true),
        make_size("T1.Size", 1, false),
        make_size("T2.Size", 2, true),
        call_adj,
        call_read,
        call_size,
    ]);
    let std_str = std::sync::Arc::new(TypeDesc {
        id: TypeId::UNRESOLVED,
        name: "Std.String".into(),
        class_flags: 0,
        visibility: 0,
        base_name: None,
        fields: Vec::new(),
        field_index: Default::default(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: Default::default(),
        cold: None,
    });
    module.type_registry.insert("Std.String".into(), std_str.clone());

    let vm = VmContext::new();
    // Register `Std.String` (no cctor) so `CompileLookup` recognizes `get_Length` as barrier-free.
    vm.loader().install_lazy_loader(None, 0);
    vm.core()
        .loader()
        .lazy_loader
        .write()
        .as_mut()
        .unwrap()
        .insert_type("Std.String".into(), std_str);
    let mut cfg = default_config();
    cfg.threshold = 1;
    install(&vm, &module, cfg).unwrap();
    for i in 0..module.functions.len() {
        assert!(resolve_id(&vm, i), "fn {i} ({}) must compile", module.functions[i].name);
    }

    let t0 = make_td(100, "P0", None, "T0.Adjust", "T0.Read", "T0.Size");
    let t1 = make_td(101, "P1", Some("P0"), "T1.Adjust", "T1.Read", "T1.Size");
    let t2 = make_td(102, "P2", Some("P0"), "T2.Adjust", "T2.Read", "T2.Size");
    let o0 = vm.heap().alloc_object(t0, Vec::new(), NativeData::None);
    let o1 = vm.heap().alloc_object(t1, Vec::new(), NativeData::None);
    let o2 = vm.heap().alloc_object(t2, Vec::new(), NativeData::None);
    let item_a = vm.heap().alloc_object(
        make_item_td(200, "ItemA", false),
        vec![Value::I64(10)],
        NativeData::None,
    );
    let item_b = vm.heap().alloc_object(
        make_item_td(201, "ItemB", true),
        vec![Value::I64(99), Value::I64(25)],
        NativeData::None,
    );
    let ascii_s = Value::Str(vm.heap().alloc_str("hello"));
    let utf8_s = Value::Str(vm.heap().alloc_str("αβγ"));

    let adj_fn = &module.functions[idx(&module, "CallAdjust")];
    let read_fn = &module.functions[idx(&module, "CallRead")];
    let size_fn = &module.functions[idx(&module, "CallSize")];

    // F64: bimorphic warm + megamorphic o2 + zero slow hits on warm o0/o1.
    for (obj, x, expected) in [(o0, 2.5, 7.5), (o1, 10.0, 7.0), (o0, 1.0, 6.0), (o1, 4.0, 1.0), (o2, 3.0, 5.0)] {
        let j = call_fn(&vm, &module, adj_fn, &[obj, Value::F64(x)]);
        let i = invoke_baseline(&vm, &module, adj_fn, &[obj, Value::F64(x)]);
        assert!(
            matches!((j, i), (Ok(ExecOutcome::Returned(Some(Value::F64(a)))), Ok(ExecOutcome::Returned(Some(Value::F64(b))))) if a == expected && b == expected),
            "Adjust mismatch for expected={expected}"
        );
    }
    let slow_before = dispatch_vcall_slow_hits();
    assert!(matches!(call_fn(&vm, &module, adj_fn, &[o0, Value::F64(3.0)]), Ok(ExecOutcome::Returned(Some(Value::F64(v)))) if v == 8.0));
    assert!(matches!(call_fn(&vm, &module, adj_fn, &[o1, Value::F64(8.0)]), Ok(ExecOutcome::Returned(Some(Value::F64(v)))) if v == 5.0));
    assert_eq!(dispatch_vcall_slow_hits(), slow_before);

    // ArgFieldConst: bimorphic warm on item_a, arg_tid mismatch fallback on item_b, megamorphic o2.
    for (obj, item, expected) in [
        (o0, item_a, 11),
        (o1, item_a, 9),
        (o0, item_a, 11),
        (o1, item_a, 9),
        (o0, item_b, 26),
        (o1, item_b, 24),
        (o2, item_a, 12),
    ] {
        let j = call_fn(&vm, &module, read_fn, &[obj, item]);
        let i = invoke_baseline(&vm, &module, read_fn, &[obj, item]);
        assert!(
            matches!((j, i), (Ok(ExecOutcome::Returned(Some(Value::I64(a)))), Ok(ExecOutcome::Returned(Some(Value::I64(b))))) if a == expected && b == expected),
            "Read mismatch for expected={expected}"
        );
    }
    let slow_before = dispatch_vcall_slow_hits();
    assert!(matches!(call_fn(&vm, &module, read_fn, &[o0, item_a]), Ok(ExecOutcome::Returned(Some(Value::I64(11))))));
    assert!(matches!(call_fn(&vm, &module, read_fn, &[o1, item_a]), Ok(ExecOutcome::Returned(Some(Value::I64(9))))));
    assert_eq!(dispatch_vcall_slow_hits(), slow_before);

    // StrLenConst: bimorphic ASCII fast path, non-ASCII fallback, megamorphic o2.
    for (obj, s, expected) in [
        (o0, ascii_s, 6),
        (o1, ascii_s, 4),
        (o0, ascii_s, 6),
        (o1, ascii_s, 4),
        (o0, utf8_s, 4),
        (o1, utf8_s, 2),
        (o2, ascii_s, 7),
    ] {
        let j = call_fn(&vm, &module, size_fn, &[obj, s]);
        let i = invoke_baseline(&vm, &module, size_fn, &[obj, s]);
        assert!(
            matches!((j, i), (Ok(ExecOutcome::Returned(Some(Value::I64(a)))), Ok(ExecOutcome::Returned(Some(Value::I64(b))))) if a == expected && b == expected),
            "Size mismatch for expected={expected}"
        );
    }
    let slow_before = dispatch_vcall_slow_hits();
    assert!(matches!(call_fn(&vm, &module, size_fn, &[o0, ascii_s]), Ok(ExecOutcome::Returned(Some(Value::I64(6))))));
    assert!(matches!(call_fn(&vm, &module, size_fn, &[o1, ascii_s]), Ok(ExecOutcome::Returned(Some(Value::I64(4))))));
    assert_eq!(dispatch_vcall_slow_hits(), slow_before);

    // Null receiver and null arg0 throw identically in both engines.
    for (f, args) in [
        (adj_fn, [Value::Null, Value::F64(1.0)]),
        (read_fn, [Value::Null, item_a]),
        (read_fn, [o0, Value::Null]),
        (size_fn, [Value::Null, ascii_s]),
        (size_fn, [o0, Value::Null]),
    ] {
        assert!(matches!(call_fn(&vm, &module, f, &args), Ok(ExecOutcome::Thrown(_))));
        assert!(matches!(invoke_baseline(&vm, &module, f, &args), Ok(ExecOutcome::Thrown(_))));
    }
}




