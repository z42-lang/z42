//! Unit tests for JIT ids and slots over lazily loaded functions (P1-2).
//!
//! Distinct from `lazy_tests.rs` (which covers lazy *compilation* of entry-module
//! functions): these cover the id space the JIT shares with `VmCore.funcs` —
//! name → id, `FnId`-keyed slots for lazily loaded functions, the negative cache,
//! tiering, OSR — and graceful degradation when a name or id resolves nowhere.
//!
//! The end-to-end behaviours the tasks enumerate — JIT loading only the zpkgs it
//! touches, a lazily-loaded stdlib function running native, and dep-package
//! `__static_init__` running under `--mode jit` — require on-disk zpkg fixtures
//! and live in the golden suite (`xtask test e2e --mode jit`, byte-identical to
//! interp). CI is authoritative for those (see tasks.md 3.2 / 3.4). Here we lock
//! the in-process resolution invariants that back them.

use crate::components::bindings::state::JitRuntime;
use super::test_support::{install, install_tuned};
use crate::metadata::{Function, Module};
use crate::zpkg::ir::{BasicBlock, Terminator};
use crate::zpkg::ir::ExecMode;
use crate::object::tokens::UNRESOLVED;
use std::sync::Arc;
use crate::vm::VmContext;

/// A JIT-translatable `return;` function (no interp-only opcode).
fn empty_fn(name: &str) -> Function {
    Function::new(crate::zpkg::ir::Function {
        name: name.to_string(),
        param_count: 0,
        ret_type: "void".to_string(),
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
        frame_meta: None,
    })
}

fn module_of(name: &str, functions: Vec<Function>) -> Module {
    let func_index = functions.iter().enumerate()
        .map(|(i, f)| (f.name.clone(), i))
        .collect();
    Module::new(crate::zpkg::image::ModuleData {
        name: name.to_string(),
        string_pool: Vec::new(),
        classes: Vec::new(),
        func_index,
    }, functions, rustc_hash::FxHashMap::default())
}

fn compiled_count(vm: &VmContext) -> u64 {
    vm.core().diagnostics().snapshot(vm.core().threads()).jit_methods_compiled
}

/// An untranslatable function (`LoadLocalAddr` is interp-only).
fn interp_only_fn(name: &str) -> Function {
    let mut f = empty_fn(name);
    f.blocks[0].instructions = vec![crate::zpkg::ir::Instruction::LoadLocalAddr { dst: 0, slot: 0 }];
    f
}

/// A VM whose entry module is `module` (so `FuncTable::is_entry` holds for the JIT's
/// module), plus one lazily registered function per `lazy` — returns their ids.
fn vm_with_lazy(module: Module, lazy: Vec<Function>) -> (std::pin::Pin<Box<VmContext>>, Vec<usize>) {
    let vm = VmContext::with_module(module);
    let ids = lazy.into_iter()
        .map(|f| vm.funcs().register_lazy(&Arc::new(f)).expect("fresh name").0 as usize)
        .collect();
    (vm, ids)
}

fn jit_for(vm: &VmContext) -> &JitRuntime {
    install(vm, vm.module().expect("entry module"), crate::config::runtime_config().jit_config()).expect("install")
}

fn jit_for_tuned(vm: &VmContext, jit_threshold: u32) -> &JitRuntime {
    install_tuned(vm, vm.module().expect("entry module"), |rt| rt.jit_threshold = jit_threshold)
}

#[test]
fn id_by_name_maps_entry_function_to_its_index() {
    let module = module_of("M", vec![empty_fn("entry"), empty_fn("a"), empty_fn("b")]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    assert_eq!(rt.id_by_name(&vm, "entry"), Some(0));
    assert_eq!(rt.id_by_name(&vm, "a"), Some(1));
    assert_eq!(rt.id_by_name(&vm, "b"), Some(2));
    let b = rt.fn_of(2).expect("id 2");
    assert_eq!(rt.id_of_func(b), Some(2), "id_of_func finds an entry function by address");
}

#[test]
fn resolve_fn_by_name_routes_through_id_and_compiles() {
    let module = module_of("M", vec![empty_fn("a")]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    let e = rt.resolve_fn_by_name(&vm, "a");
    assert!(e.is_some(), "entry function resolves via name→id→entry");
    assert_eq!(compiled_count(&vm), 1);
}

#[test]
fn unregistered_id_resolves_to_none() {
    // An id nothing is registered under must return None gracefully — never an
    // out-of-bounds panic, never a compile.
    let module = module_of("M", vec![empty_fn("a")]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    let r = rt.resolve_fn_by_id(&vm, module.functions.len() + 7);
    assert!(r.is_none(), "unregistered id → None, no panic");
    assert_eq!(compiled_count(&vm), 0);
    assert_eq!(rt.slot_probe(module.functions.len() + 7), (0, false), "no slot touched");
}

#[test]
fn id_by_name_unknown_without_loader_is_none() {
    // A name absent from the module, with no lazy loader installed, resolves to
    // None — jit_call's by-name tier then raises the missing-symbol exception.
    let module = module_of("M", vec![empty_fn("a")]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    assert_eq!(rt.id_by_name(&vm, "nonexistent.Fn"), None);
    assert_ne!(0u32, UNRESOLVED);
}

#[test]
fn lazy_function_resolves_by_its_fn_id() {
    // A lazily loaded function's JIT id is its `FnId` (after the entry block); it
    // compiles into its own slot, by id and by name alike.
    let (vm, ids) = vm_with_lazy(module_of("M", vec![empty_fn("entry")]), vec![empty_fn("Lib.f")]);
    let rt = jit_for(&vm);
    let id = ids[0];
    assert_eq!(id, 1, "first lazy FnId follows the entry module's functions");
    assert_eq!(rt.id_by_name(&vm, "Lib.f"), Some(id));
    let f = rt.fn_of(id).expect("lazy fn by id");
    assert_eq!(f.name, "Lib.f");
    assert_eq!(rt.id_of_func(f), Some(id));
    assert!(rt.peek_fn_by_id(id).is_none(), "peek never compiles");
    let e = rt.resolve_fn_by_id(&vm, id).expect("compiles");
    assert!(std::ptr::eq(e.func, f), "entry points at the FuncTable's function");
    assert!(rt.peek_fn_by_id(id).is_some());
    assert!(rt.resolve_fn_by_name(&vm, "Lib.f").is_some());
    assert_eq!(compiled_count(&vm), 1, "compiled once");
}

#[test]
fn lazy_function_without_entry_module_has_no_id() {
    // Under a bare `VmContext::new()` the JIT's module is not the FuncTable's entry
    // module, so lazy FnIds would alias module indices: they are not JIT ids.
    let module = module_of("M", vec![empty_fn("a")]);
    let vm = VmContext::new();
    let lazy = Arc::new(empty_fn("Lib.f"));
    let id = vm.funcs().register_lazy(&lazy).expect("registered").0 as usize;
    let rt = install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    assert_eq!(rt.id_of_func(&lazy), None);
    assert_eq!(rt.id_by_name(&vm, "Lib.f"), None);
    if id >= module.functions.len() {
        assert!(rt.fn_of(id).is_none());
    }
}

#[test]
fn tiered_lazy_function_compiles_at_threshold() {
    let (vm, ids) = vm_with_lazy(module_of("M", vec![empty_fn("entry")]), vec![empty_fn("Lib.f")]);
    let rt = jit_for_tuned(&vm, 3);
    let id = ids[0];
    assert!(rt.resolve_fn_by_id_tiered(&vm, id).is_none(), "call 1: cold");
    assert!(rt.resolve_fn_by_id_tiered(&vm, id).is_none(), "call 2: cold");
    assert_eq!(compiled_count(&vm), 0);
    assert!(rt.resolve_fn_by_id_tiered(&vm, id).is_some(), "call 3: compiles");
    assert!(rt.resolve_fn_by_id_tiered(&vm, id).is_some(), "then hits");
    assert_eq!(compiled_count(&vm), 1);
    assert_eq!(rt.slot_probe(id), (3, false), "counter frozen once compiled");
}

#[test]
fn untranslatable_lazy_function_is_negative_cached() {
    // Rejected at the threshold, then never re-scanned or re-counted.
    let (vm, ids) = vm_with_lazy(module_of("M", vec![empty_fn("entry")]), vec![interp_only_fn("Lib.g")]);
    let rt = jit_for_tuned(&vm, 2);
    let id = ids[0];
    for _ in 0..5 {
        assert!(rt.resolve_fn_by_id_tiered(&vm, id).is_none());
    }
    assert!(rt.resolve_fn_by_id(&vm, id).is_none(), "non-tiered resolve honours the verdict");
    assert!(rt.resolve_osr_entry(&vm, id, 0).is_none(), "no OSR variant either");
    assert_eq!(rt.slot_probe(id), (2, true), "rejected at call 2, counter frozen");
    assert_eq!(compiled_count(&vm), 0);
}

#[test]
fn untranslatable_entry_function_is_negative_cached() {
    let module = module_of("M", vec![interp_only_fn("f")]);
    let vm = VmContext::new();
    let rt = install(&vm, &module, crate::config::runtime_config().jit_config()).expect("install");
    assert!(rt.resolve_fn_by_id(&vm, 0).is_none());
    assert!(rt.resolve_fn_by_id_tiered(&vm, 0).is_none());
    assert_eq!(rt.slot_probe(0), (0, true), "rejected on the first (non-tiered) resolve");
}

#[test]
fn osr_entry_for_lazy_function_compiles_once() {
    let (vm, ids) = vm_with_lazy(module_of("M", vec![empty_fn("entry")]), vec![empty_fn("Lib.f")]);
    let rt = jit_for(&vm);
    let id = ids[0];
    assert!(rt.resolve_osr_entry(&vm, id, 0).is_some(), "lazy functions get OSR entries");
    assert!(rt.resolve_osr_entry(&vm, id, 0).is_some(), "cached");
    assert_eq!(compiled_count(&vm), 1, "one OSR compile per (id, header)");
}

fn lazy_string_receiver(throws: bool) -> (std::pin::Pin<Box<VmContext>>, crate::object::Value) {
    use crate::object::{NativeData, TypeDesc, tokens::{TypeId, alloc_type_id_block}};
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
        id: TypeId(alloc_type_id_block(1)), name: "Lib.Widget".into(), class_flags: 0,
        visibility: 0, base_name: None, fields: vec![], field_index: Default::default(),
        vtable: vec![("ToString".into(), "Lib.Widget.ToString".into())], vtable_index: slots, cold: None,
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
    let baseline = super::test_support::invoke_baseline(&vm, m, &m.functions[0], &[obj]).unwrap();
    let rt = jit_for(&vm);
    assert!(rt.resolve_fn_by_name(&vm, "App.Format").is_some());
    let native = crate::components::bindings::invoke_host(&vm, m, &m.functions[0], crate::exec::args::CallArgs::Values(&[obj]), &[],
        crate::config::runtime_config().jit_config()).unwrap();
    for outcome in [native, baseline] {
        assert!(matches!(outcome, ExecOutcome::Returned(Some(Value::Str(s))) if &*s == "rendered"), "{outcome:?}");
    }
    assert_eq!(stringify::stringify_dispatch(&vm, &obj).unwrap(), "rendered");
    assert_eq!(&*stringify::concat_scalar(&vm, Some(m), vm.heap().alloc_str(":"), &obj, false, false).unwrap(), ":rendered");
}

#[test]
fn lazy_string_override_preserves_thrown_receiver() {
    use crate::exec::{ops::stringify, outcome::ExecOutcome};
    use crate::object::{ObjRef, Value};
    let (vm, obj) = lazy_string_receiver(true);
    let m = vm.module().unwrap();
    let baseline = super::test_support::invoke_baseline(&vm, m, &m.functions[0], &[obj]).unwrap();
    let rt = jit_for(&vm);
    assert!(rt.resolve_fn_by_name(&vm, "App.Format").is_some());
    let Value::Object(expected) = obj else { unreachable!() };
    let native = crate::components::bindings::invoke_host(&vm, m, &m.functions[0], crate::exec::args::CallArgs::Values(&[obj]), &[],
        crate::config::runtime_config().jit_config()).unwrap();
    for outcome in [native, baseline] {
        assert!(matches!(outcome, ExecOutcome::Thrown(Value::Object(o)) if ObjRef::ptr_eq(&o, &expected)), "{outcome:?}");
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
    assert_eq!(crate::exec::ops::call::callback_id(&vm, &local, "Lib.Widget.ToString"), Some(0));
    assert_eq!(crate::exec::ops::call::callback_id(&vm, vm.module().unwrap(), "Lib.Widget.ToString"), Some(1));
}

#[test]
fn lazy_callable_interpolation_agrees_with_concatenation() {
    use crate::exec::{ops::{call, stringify}, outcome::ExecOutcome};
    use crate::object::{Value, tokens::FnId};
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
        let baseline = super::test_support::invoke_baseline(&vm, m, &m.functions[0], &[value]).unwrap();
        let rt = jit_for(&vm);
        assert!(rt.resolve_fn_by_name(&vm, "App.Format").is_some());
        let native = crate::components::bindings::invoke_host(&vm, m, &m.functions[0], crate::exec::args::CallArgs::Values(&[value]), &[],
            crate::config::runtime_config().jit_config()).unwrap();
        assert_eq!(stringify::stringify_dispatch(&vm, &value).unwrap(), text);
        assert_eq!(&*stringify::concat_scalar(&vm, Some(m), vm.heap().alloc_str(""), &value, false, false).unwrap(), text);
        for outcome in [baseline, native] {
            assert!(matches!(outcome, ExecOutcome::Returned(Some(Value::Str(s))) if &*s == text), "{outcome:?}");
        }
    }
    vm.heap().unpin_root(root);
}
