//! Unit tests for JIT ids and slots over lazily loaded functions.

use super::test_support::{
    default_config, fn_of, id_of_func, install, install_with_threshold, invoke_baseline,
    invoke_host, is_compiled, resolve_id, resolve_id_tiered, resolve_name, resolve_osr,
    slot_probe,
};
use crate::exec::ops::call::callback_id;
use crate::metadata::{Function, Module};
use crate::object::tokens::UNRESOLVED;
use crate::vm::VmContext;
use crate::zpkg::ir::ExecMode;
use crate::zpkg::ir::{BasicBlock, Terminator};
use std::sync::Arc;

/// A JIT-translatable `return;` function (no interp-only opcode).
fn empty_fn(name: &str) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: 0,
        ret_type: "void".to_string(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Jit,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: Vec::new(),
            terminator: Terminator::Ret { reg: None },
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
        frame_meta: std::sync::OnceLock::new(),
    })
}

fn module_of(name: &str, functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate().map(|(i, f)| (f.name.clone(), i)).collect();
    Module::new(
        crate::zpkg::image::ModuleData {
            name: name.to_string(),
            string_pool: Vec::new(),
            classes: Vec::new(),
            func_index,
        },
        functions,
        rustc_hash::FxHashMap::default(),
    )
}

fn compiled_count(vm: &VmContext) -> u64 {
    vm.core().diagnostics().snapshot(vm.core().threads()).jit_methods_compiled
}

/// An untranslatable function (`CallNativeVtable` is interp-only).
fn interp_only_fn(name: &str) -> Function {
    let mut f = empty_fn(name);
    f.blocks[0].instructions = vec![crate::zpkg::ir::Instruction::CallNativeVtable {
        dst: 0,
        recv: 0,
        vtable_slot: 0,
        args: Box::new([]),
    }];
    f
}

/// A VM whose entry module is `module` (so `FuncTable::is_entry` holds for the JIT's
/// module), plus one lazily registered function per `lazy` — returns their ids.
fn vm_with_lazy(module: Module, lazy: Vec<Function>) -> (std::pin::Pin<Box<VmContext>>, Vec<usize>) {
    let vm = VmContext::with_module(module);
    let ids = lazy
        .into_iter()
        .map(|f| vm.funcs().register_lazy(&Arc::new(f)).expect("fresh name").0 as usize)
        .collect();
    (vm, ids)
}

fn jit_for(vm: &VmContext) {
    install(vm, vm.module().expect("entry module"), default_config()).expect("install");
}

fn jit_for_tuned(vm: &VmContext, jit_threshold: u32) {
    install_with_threshold(vm, vm.module().expect("entry module"), jit_threshold);
}

#[test]
fn id_by_name_maps_entry_function_to_its_index() {
    let module = module_of("M", vec![empty_fn("entry"), empty_fn("a"), empty_fn("b")]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    assert_eq!(callback_id(&vm, &module, "entry"), Some(0));
    assert_eq!(callback_id(&vm, &module, "a"), Some(1));
    assert_eq!(callback_id(&vm, &module, "b"), Some(2));
    let b = fn_of(&vm, 2).expect("id 2");
    assert_eq!(id_of_func(&vm, b), Some(2), "id_of_func finds an entry function by address");
}

#[test]
fn resolve_fn_by_name_routes_through_id_and_compiles() {
    let module = module_of("M", vec![empty_fn("a")]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    assert!(resolve_name(&vm, &module, "a"), "entry function resolves via name→id→entry");
    assert_eq!(compiled_count(&vm), 1);
}

#[test]
fn unregistered_id_resolves_to_none() {
    let module = module_of("M", vec![empty_fn("a")]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    assert!(!resolve_id(&vm, module.functions.len() + 7), "unregistered id → None, no panic");
    assert_eq!(compiled_count(&vm), 0);
    assert_eq!(slot_probe(&vm, module.functions.len() + 7), (0, false), "no slot touched");
}

#[test]
fn id_by_name_unknown_without_loader_is_none() {
    let module = module_of("M", vec![empty_fn("a")]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    assert_eq!(callback_id(&vm, &module, "nonexistent.Fn"), None);
    assert_ne!(0u32, UNRESOLVED);
}

#[test]
fn lazy_function_resolves_by_its_fn_id() {
    let (vm, ids) = vm_with_lazy(module_of("M", vec![empty_fn("entry")]), vec![empty_fn("Lib.f")]);
    jit_for(&vm);
    let m = vm.module().unwrap();
    let id = ids[0];
    assert_eq!(id, 1, "first lazy FnId follows the entry module's functions");
    assert_eq!(callback_id(&vm, m, "Lib.f"), Some(id));
    let f = fn_of(&vm, id).expect("lazy fn by id");
    assert_eq!(f.name, "Lib.f");
    assert_eq!(id_of_func(&vm, f), Some(id));
    assert!(!is_compiled(&vm, id), "peek never compiles");
    assert!(resolve_id(&vm, id), "compiles");
    assert!(is_compiled(&vm, id));
    assert!(resolve_name(&vm, m, "Lib.f"));
    assert_eq!(compiled_count(&vm), 1, "compiled once");
}

#[test]
fn lazy_function_without_entry_module_has_no_id() {
    let module = module_of("M", vec![empty_fn("a")]);
    let vm = VmContext::new();
    let lazy = Arc::new(empty_fn("Lib.f"));
    let id = vm.funcs().register_lazy(&lazy).expect("registered").0 as usize;
    install(&vm, &module, default_config()).expect("install");
    assert_eq!(id_of_func(&vm, &lazy), None);
    assert_eq!(callback_id(&vm, &module, "Lib.f"), None);
    if id >= module.functions.len() {
        assert!(fn_of(&vm, id).is_none());
    }
}

#[test]
fn tiered_lazy_function_compiles_at_threshold() {
    let (vm, ids) = vm_with_lazy(module_of("M", vec![empty_fn("entry")]), vec![empty_fn("Lib.f")]);
    jit_for_tuned(&vm, 3);
    let id = ids[0];
    assert!(!resolve_id_tiered(&vm, id), "call 1: cold");
    assert!(!resolve_id_tiered(&vm, id), "call 2: cold");
    assert_eq!(compiled_count(&vm), 0);
    assert!(resolve_id_tiered(&vm, id), "call 3: compiles");
    assert!(resolve_id_tiered(&vm, id), "then hits");
    assert_eq!(compiled_count(&vm), 1);
    assert_eq!(slot_probe(&vm, id), (3, false), "counter frozen once compiled");
}

#[test]
fn untranslatable_lazy_function_is_negative_cached() {
    let (vm, ids) = vm_with_lazy(module_of("M", vec![empty_fn("entry")]), vec![interp_only_fn("Lib.g")]);
    jit_for_tuned(&vm, 2);
    let id = ids[0];
    for _ in 0..5 {
        assert!(!resolve_id_tiered(&vm, id));
    }
    assert!(!resolve_id(&vm, id), "non-tiered resolve honours the verdict");
    assert!(!resolve_osr(&vm, id, 0), "no OSR variant either");
    assert_eq!(slot_probe(&vm, id), (2, true), "rejected at call 2, counter frozen");
    assert_eq!(compiled_count(&vm), 0);
}

#[test]
fn untranslatable_entry_function_is_negative_cached() {
    let module = module_of("M", vec![interp_only_fn("f")]);
    let vm = VmContext::new();
    install(&vm, &module, default_config()).expect("install");
    assert!(!resolve_id(&vm, 0));
    assert!(!resolve_id_tiered(&vm, 0));
    assert_eq!(slot_probe(&vm, 0), (0, true), "rejected on the first (non-tiered) resolve");
}

#[test]
fn osr_entry_for_lazy_function_compiles_once() {
    let (vm, ids) = vm_with_lazy(module_of("M", vec![empty_fn("entry")]), vec![empty_fn("Lib.f")]);
    jit_for(&vm);
    let id = ids[0];
    assert!(resolve_osr(&vm, id, 0), "lazy functions get OSR entries");
    assert!(resolve_osr(&vm, id, 0), "cached");
    assert_eq!(compiled_count(&vm), 1, "one OSR compile per (id, header)");
}

fn lazy_string_receiver(throws: bool) -> (std::pin::Pin<Box<VmContext>>, crate::object::Value) {
    use crate::object::{
        tokens::{alloc_type_id_block, TypeId},
        NativeData, TypeDesc,
    };
    use crate::zpkg::ir::Instruction;
    let mut caller = empty_fn("App.Format");
    caller.param_count = 1;
    caller.ret_type = "string".into();
    caller.max_reg = 1;
    caller.blocks[0].instructions = vec![Instruction::ToStr { dst: 0, src: 0 }];
    caller.blocks[0].terminator = Terminator::Ret { reg: Some(0) };
    let mut callback = empty_fn("Lib.Widget.ToString");
    callback.param_count = 1;
    callback.is_static = false;
    callback.ret_type = "string".into();
    callback.max_reg = 1;
    if throws {
        callback.blocks[0].terminator = Terminator::Throw { reg: 0 };
    } else {
        callback.blocks[0].instructions = vec![Instruction::ConstStr { dst: 1, idx: 0 }];
        callback.blocks[0].terminator = Terminator::Ret { reg: Some(1) };
    }
    let mut m = module_of("App", vec![caller]);
    m.string_pool.push("rendered".into());
    let (vm, _) = vm_with_lazy(m, vec![callback]);
    let mut slots = crate::zpkg::NameIndex::new();
    slots.insert("ToString".into(), 0);
    let desc = Arc::new(TypeDesc {
        id: TypeId(alloc_type_id_block(1)),
        name: "Lib.Widget".into(),
        class_flags: 0,
        visibility: 0,
        base_name: None,
        fields: vec![],
        field_index: Default::default(),
        vtable: vec![("ToString".into(), "Lib.Widget.ToString".into())],
        owner_assembly: Default::default(), vtable_index: slots,
        cold: None,
    });
    let obj = vm.heap().alloc_object(desc, vec![], NativeData::None);
    (vm, obj)
}

#[test]
fn lazy_string_override_is_shared_by_formatting_and_both_engines() {
    use crate::exec::{ops::stringify, outcome::ExecOutcome};
    use crate::object::Value;
    let (vm, obj) = lazy_string_receiver(false);
    let m = vm.module().unwrap();
    let baseline = invoke_baseline(&vm, m, &m.functions[0], &[obj]).unwrap();
    jit_for(&vm);
    assert!(resolve_name(&vm, m, "App.Format"));
    let native = invoke_host(&vm, m, &m.functions[0], &[obj], default_config()).unwrap();
    for outcome in [native, baseline] {
        assert!(
            matches!(outcome, ExecOutcome::Returned(Some(Value::Str(s))) if &*s == "rendered"),
            "{outcome:?}"
        );
    }
    assert_eq!(stringify::stringify_dispatch(&vm, &obj).unwrap(), "rendered");
    assert_eq!(
        &*stringify::concat_scalar(&vm, Some(m), vm.heap().alloc_str(":"), &obj, false, false)
            .unwrap(),
        ":rendered"
    );
}

#[test]
fn lazy_string_override_preserves_thrown_receiver() {
    use crate::exec::{ops::stringify, outcome::ExecOutcome};
    use crate::object::{ObjRef, Value};
    let (vm, obj) = lazy_string_receiver(true);
    let m = vm.module().unwrap();
    let baseline = invoke_baseline(&vm, m, &m.functions[0], &[obj]).unwrap();
    jit_for(&vm);
    assert!(resolve_name(&vm, m, "App.Format"));
    let Value::Object(expected) = obj else { unreachable!() };
    let native = invoke_host(&vm, m, &m.functions[0], &[obj], default_config()).unwrap();
    for outcome in [native, baseline] {
        assert!(
            matches!(outcome, ExecOutcome::Thrown(Value::Object(o)) if ObjRef::ptr_eq(&o, &expected)),
            "{outcome:?}"
        );
    }
    let err = stringify::stringify_dispatch(&vm, &obj).unwrap_err();
    assert!(matches!(stringify::thrown(err), Ok(Value::Object(o)) if ObjRef::ptr_eq(&o, &expected)));
    assert!(vm.exec().peek_exception().is_none());
    assert_eq!(vm.exec().frame_stack_depth(), 0);
}

#[test]
fn lazy_string_override_is_scoped_to_the_entry_module() {
    use crate::exec::ops::stringify::obj_to_gc_str;
    let (vm, obj) = lazy_string_receiver(false);
    let foreign = module_of("Other", vec![empty_fn("Other.Main"), empty_fn("Other.Unrelated")]);
    assert_eq!(&*obj_to_gc_str(&vm, &foreign, &obj).unwrap(), "Widget");
    let local = module_of("Local", vec![empty_fn("Lib.Widget.ToString")]);
    assert_eq!(callback_id(&vm, &local, "Lib.Widget.ToString"), Some(0));
    assert_eq!(callback_id(&vm, vm.module().unwrap(), "Lib.Widget.ToString"), Some(1));
}

#[test]
fn lazy_callable_interpolation_agrees_with_concatenation() {
    use crate::exec::{
        ops::{call, stringify},
        outcome::ExecOutcome,
    };
    use crate::object::{tokens::FnId, Value};
    let (vm, _) = lazy_string_receiver(false);
    let m = vm.module().unwrap();
    let id = FnId(1);
    let closure = call::make_closure(&vm, m, "Lib.Widget.ToString", id, vec![Value::I64(7)]).unwrap();
    let root = vm.heap().pin_root(closure);
    for (value, text) in [
        (Value::FuncRef(id), "<fn Lib.Widget.ToString>"),
        (closure, "<closure Lib.Widget.ToString>"),
        (Value::FuncRef(FnId(42)), "<fn #42>"),
    ] {
        let baseline = invoke_baseline(&vm, m, &m.functions[0], &[value]).unwrap();
        jit_for(&vm);
        assert!(resolve_name(&vm, m, "App.Format"));
        let native = invoke_host(&vm, m, &m.functions[0], &[value], default_config()).unwrap();
        assert_eq!(stringify::stringify_dispatch(&vm, &value).unwrap(), text);
        assert_eq!(
            &*stringify::concat_scalar(&vm, Some(m), vm.heap().alloc_str(""), &value, false, false)
                .unwrap(),
            text
        );
        for outcome in [baseline, native] {
            assert!(
                matches!(outcome, ExecOutcome::Returned(Some(Value::Str(s))) if &*s == text),
                "{outcome:?}"
            );
        }
    }
    vm.heap().unpin_root(root);
}
