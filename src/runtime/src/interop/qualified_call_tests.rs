//! Qualified dispatch across independent modules and real interpreter/JIT frames.
use crate::{vm::VmContext, metadata::{Function, Module}, object::Value};
use crate::exec::{builtin_dispatch::invoke_module, builtin_abi::BuiltinError};
use z42_abi::module as abi;
use z42_rs::module::{self as sdk, Value as NativeValue};

unsafe extern "C" fn first(raw: *mut abi::Z42NativeCall) -> u32 {
    unsafe { sdk::dispatch(raw, |_| Ok(NativeValue::I64(11))) }
}
unsafe extern "C" fn second(raw: *mut abi::Z42NativeCall) -> u32 {
    unsafe { sdk::dispatch(raw, |_| Ok(NativeValue::I64(22))) }
}
unsafe extern "C" fn void(raw: *mut abi::Z42NativeCall) -> u32 {
    unsafe { sdk::dispatch(raw, |_| Ok(NativeValue::Void)) }
}
unsafe extern "C" fn null(raw: *mut abi::Z42NativeCall) -> u32 {
    unsafe { sdk::dispatch(raw, |_| Ok(NativeValue::Null)) }
}
const fn function(name: &'static str, result: u32, invoke: abi::Z42NativeInvokeFn) -> abi::Z42NativeFunction {
    abi::Z42NativeFunction { name: abi::Z42NativeText::new(name), parameters: abi::Z42NativeParameters::new(&[]),
        result, flags: 0, invoke: Some(invoke) }
}
static FIRST_FUNCTIONS: &[abi::Z42NativeFunction] = &[
    function("__qualified_same", abi::Z42_NATIVE_VALUE_I64, first),
    function("__qualified_void", abi::Z42_NATIVE_VALUE_VOID, void),
    function("__qualified_null", abi::Z42_NATIVE_VALUE_OPT_STR, null),
];
static SECOND_FUNCTIONS: &[abi::Z42NativeFunction] = &[function("__qualified_same", abi::Z42_NATIVE_VALUE_I64, second)];
static FIRST: abi::Z42NativeModule = abi::Z42NativeModule {
    abi_version: abi::Z42_NATIVE_MODULE_ABI_VERSION, struct_size: std::mem::size_of::<abi::Z42NativeModule>() as u32,
    name: abi::Z42NativeText::new("qualified.first"), functions: FIRST_FUNCTIONS.as_ptr(),
    function_count: FIRST_FUNCTIONS.len(), create_state: None, destroy_state: None,
};
static SECOND: abi::Z42NativeModule = abi::Z42NativeModule {
    name: abi::Z42NativeText::new("qualified.second"), functions: SECOND_FUNCTIONS.as_ptr(),
    function_count: SECOND_FUNCTIONS.len(), ..FIRST
};
fn register(ctx: &VmContext) {
    unsafe {
        super::register_native_module(ctx, &FIRST).unwrap();
        super::register_native_module(ctx, &SECOND).unwrap();
    }
}

#[test]
fn qualified_dispatch_never_uses_a_bare_name_winner() {
    let ctx = VmContext::new(); register(&ctx);
    for (provider, expected) in [("qualified.first", 11), ("qualified.second", 22)] {
        assert_eq!(invoke_module(&ctx, provider, "__qualified_same", &[], &[]).unwrap(), Some(Value::I64(expected)));
    }
    assert!(super::invoke_export(&ctx, None, "__qualified_same", &[]).is_none());
    for (provider, name) in [("missing.provider", "__qualified_same"),
        ("qualified.second", "__qualified_void"), ("z42_repl", "__println")] {
        let error = invoke_module(&ctx, provider, name, &[], &[]).unwrap_err();
        assert!(matches!(*error, BuiltinError::Exception { class: "Std.MissingSymbolException", ref message }
            if message.contains(provider) && message.contains(name)), "{error:?}");
    }
    assert!(matches!(*invoke_module(&ctx, "qualified.first", "__qualified_same", &[], &[9]).unwrap_err(),
        BuiltinError::Internal(_)));
}

#[test]
fn internal_descriptors_follow_their_declared_provider() {
    let registry = crate::vm::core_registry();
    for (provider, name) in [("z42_diagnostics", "__diag_counters"),
        ("z42_harness", "__test_io_take_stdout_buffer"), ("z42.core", "__println")] {
        assert!(registry.resolve(provider, name).is_some());
    }
    assert!(registry.resolve("z42.core", "__diag_counters").is_none());
    let ctx = VmContext::new();
    assert_eq!(invoke_module(&ctx, "z42_harness", "__test_io_install_stdout_sink", &[], &[]).unwrap(), None);
    assert_eq!(invoke_module(&ctx, "z42_harness", "__test_io_take_stdout_buffer", &[], &[]).unwrap(),
        Some(Value::Str("".into())));
}

#[test]
fn module_calls_reach_runtime_observers() {
    use crate::diagnostics::{RuntimeEvent, RuntimeObserver};
    use std::sync::{Arc, Mutex};

    #[derive(Debug)]
    struct Seen(Mutex<Vec<String>>);
    impl RuntimeObserver for Seen {
        fn on_event(&self, event: &RuntimeEvent) {
            if let RuntimeEvent::NativeCallEntered { module, symbol } = event {
                self.0.lock().unwrap().push(format!("{module}/{symbol}"));
            }
        }
    }

    let ctx = VmContext::new(); register(&ctx);
    let seen = Arc::new(Seen(Mutex::new(Vec::new())));
    crate::diagnostics::add_runtime_observer(&ctx, seen.clone());
    invoke_module(&ctx, "qualified.first", "__qualified_same", &[], &[]).unwrap();
    let error = invoke_module(&ctx, "missing.provider", "__qualified_same", &[], &[]).unwrap_err();
    assert!(matches!(*error, BuiltinError::Exception { .. }));
    assert_eq!(*seen.0.lock().unwrap(),
        ["qualified.first/__qualified_same", "missing.provider/__qualified_same"]);
}

fn script(provider: &str, symbol: &str) -> Module {
    use crate::zpkg::{BasicBlock, CallNativeInsn, ExecMode, Instruction, Terminator};
    let function = Function::new(crate::zpkg::ir::Function {
        name: "Test.Main".into(), param_count: 0, ret_type: "object".into(), param_types: Box::new([]), param_names: Box::new([]), exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock { label: "entry".into(), instructions: vec![
            Instruction::ConstI64 { dst: 0, val: 99 },
            Instruction::CallNative(Box::new(CallNativeInsn { dst: 0, module: provider.into(),
                type_name: "".into(), symbol: symbol.into(), args: Box::new([]) })),
        ], terminator: Terminator::Ret { reg: Some(0) } }],
        is_static: true, visibility: 0, method_flags: 0, min_arg: 0, params_from: 0xff,
        max_reg: 1, cold: None, reg_types: Box::new([]), block_index: Default::default(),
        branch_targets: vec![], frame_meta: std::sync::OnceLock::new(),
    });
    Module::new(crate::zpkg::image::ModuleData { name: "Test".into(), string_pool: vec![],
        classes: vec![], func_index: [("Test.Main".into(), 0)].into_iter().collect() },
        vec![function], Default::default())
}

#[test]
fn interpreter_module_calls_preserve_provider_void_and_null_without_typed_ffi() {
    for (provider, name, expected) in [
        ("qualified.first", "__qualified_same", Value::I64(11)),
        ("qualified.second", "__qualified_same", Value::I64(22)),
        ("qualified.first", "__qualified_void", Value::I64(99)),
        ("qualified.first", "__qualified_null", Value::Null),
    ] {
        let module = script(provider, name);
        let ctx = VmContext::new(); register(&ctx);
        assert_eq!(crate::exec::engine::run_returning(&ctx, &module, &module.functions[0], &[]).unwrap(), Some(expected));
        assert_eq!(ctx.counters().native_calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    }
}
