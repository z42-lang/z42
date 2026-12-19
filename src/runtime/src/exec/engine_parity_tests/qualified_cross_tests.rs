//! Qualified dispatch across independent modules and real interpreter/JIT frames.
use super::test_support::{call_fn, default_config, install, is_compiled, resolve_id};
use crate::{
    components::bridge::VmContext,
    exec::outcome::ExecOutcome,
    metadata::{Function, Module},
    object::Value,
};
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
    abi::Z42NativeFunction {
        name: abi::Z42NativeText::new(name),
        parameters: abi::Z42NativeParameters::new(&[]),
        result,
        flags: 0,
        invoke: Some(invoke),
    }
}
static FIRST_FUNCTIONS: &[abi::Z42NativeFunction] = &[
    function("__qualified_same", abi::Z42_NATIVE_VALUE_I64, first),
    function("__qualified_void", abi::Z42_NATIVE_VALUE_VOID, void),
    function("__qualified_null", abi::Z42_NATIVE_VALUE_OPT_STR, null),
];
static SECOND_FUNCTIONS: &[abi::Z42NativeFunction] = &[function("__qualified_same", abi::Z42_NATIVE_VALUE_I64, second)];
static FIRST: abi::Z42NativeModule = abi::Z42NativeModule {
    abi_version: abi::Z42_NATIVE_MODULE_ABI_VERSION,
    struct_size: std::mem::size_of::<abi::Z42NativeModule>() as u32,
    name: abi::Z42NativeText::new("qualified.first"),
    functions: FIRST_FUNCTIONS.as_ptr(),
    function_count: FIRST_FUNCTIONS.len(),
    create_state: None,
    destroy_state: None,
};
static SECOND: abi::Z42NativeModule = abi::Z42NativeModule {
    name: abi::Z42NativeText::new("qualified.second"),
    functions: SECOND_FUNCTIONS.as_ptr(),
    function_count: SECOND_FUNCTIONS.len(),
    ..FIRST
};
fn register(ctx: &VmContext) {
    unsafe {
        crate::interop::register_native_module(ctx, &FIRST).unwrap();
        crate::interop::register_native_module(ctx, &SECOND).unwrap();
    }
}

fn script(provider: &str, symbol: &str) -> Module {
    use crate::zpkg::{BasicBlock, CallNativeInsn, ExecMode, Instruction, Terminator};
    let function = Function::new(crate::zpkg::ir::Function {
        name: "Test.Main".into(),
        param_count: 0,
        ret_type: "object".into(), param_types: Box::new([]), param_names: Box::new([]),
        exec_mode: ExecMode::Interp,
        blocks: vec![BasicBlock {
            label: "entry".into(),
            instructions: vec![
                Instruction::ConstI64 { dst: 0, val: 99 },
                Instruction::CallNative(Box::new(CallNativeInsn {
                    dst: 0,
                    module: provider.into(),
                    type_name: "".into(),
                    symbol: symbol.into(),
                    args: Box::new([]),
                })),
            ],
            terminator: Terminator::Ret { reg: Some(0) },
        }],
        is_static: true,
        visibility: 0,
        method_flags: 0,
        min_arg: 0,
        params_from: 0xff,
        max_reg: 1,
        cold: None,
        reg_types: Box::new([]),
        block_index: Default::default(),
        branch_targets: vec![],
        frame_meta: std::sync::OnceLock::new(),
    });
    Module::new(
        crate::zpkg::image::ModuleData {
            name: "Test".into(),
            string_pool: vec![],
            classes: vec![],
            func_index: [("Test.Main".into(), 0)].into_iter().collect(),
        },
        vec![function],
        Default::default(),
    )
}

#[test]
fn jit_module_calls_compile_and_preserve_provider_void_and_null() {
    for (provider, name, expected) in [
        ("qualified.first", "__qualified_same", Value::I64(11)),
        ("qualified.second", "__qualified_same", Value::I64(22)),
        ("qualified.first", "__qualified_void", Value::I64(99)),
        ("qualified.first", "__qualified_null", Value::Null),
    ] {
        let ctx = VmContext::with_module(script(provider, name));
        register(&ctx);
        let module = ctx.module().unwrap();
        install(&ctx, module, default_config()).unwrap();
        assert!(resolve_id(&ctx, 0), "module call must compile, not fall back");
        assert!(is_compiled(&ctx, 0));
        match call_fn(&ctx, module, &module.functions[0], &[]).expect("native call") {
            ExecOutcome::Returned(value) => assert_eq!(value, Some(expected)),
            ExecOutcome::Thrown(exc) => panic!("unexpected native throw: {exc:?}"),
            ExecOutcome::Suspended => panic!("unexpected suspend"),
        }
    }
}
