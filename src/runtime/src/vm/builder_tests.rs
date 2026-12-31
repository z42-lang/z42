use super::{VmBuilder, VmContext};
use crate::config::RuntimeConfig;
use crate::gc::GcMode;

#[test]
fn construct_uses_supplied_extension_factory() {
    fn injected(mut extensions: crate::vm::VmExtensions) -> crate::vm::ExtensionState {
        extensions.register(String::from("injected")).unwrap();
        extensions.freeze()
    }
    let ctx = VmBuilder {
        module: None,
        vfs: crate::pal::fs::default_vfs(),
        extensions: Default::default(),
        engines: crate::exec::EngineRegistry::new(),
        host_sinks: Default::default(),
        config: crate::config::runtime_config().vm_config(),
    }.build_with(injected, crate::corelib::object_protocol());
    assert_eq!(ctx.ext::<String>().map(String::as_str), Some("injected"));
    assert!(crate::corelib::application::state(&ctx).is_err());
}

#[test]
fn captured_vm_inputs_choose_independent_heap_modes() {
    let mut settings = RuntimeConfig::from_getter(|_| None);
    settings.gc_mode = GcMode::StwMarkSweep;
    let stw = settings.vm_config();
    settings.gc_mode = GcMode::GenerationalMarkSweep;
    let generational = settings.vm_config();
    let first = configured_context(stw);
    let second = configured_context(generational);
    assert_eq!(first.heap().mode(), GcMode::StwMarkSweep);
    assert_eq!(second.heap().mode(), GcMode::GenerationalMarkSweep);
    assert_eq!(first.heap().mode(), GcMode::StwMarkSweep);
}

#[test]
fn worker_retains_facade_resources_until_last_context_drop() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    use crate::pal::fs::Vfs;
    struct Service(Arc<AtomicUsize>);
    impl Drop for Service {
        fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
    }
    let drops = Arc::new(AtomicUsize::new(0));
    let fs = Arc::new(crate::pal::fs::MemoryFs::new());
    fs.mount("/owned", b"shared".to_vec());
    let vfs: Arc<dyn Vfs> = fs;
    let mut extensions = crate::vm::VmExtensions::new();
    extensions.register(Service(drops.clone())).unwrap();
    let primary = VmContext::with_extensions(None, vfs.clone(), extensions);
    let core = Arc::downgrade(&primary.core_arc());
    let worker = VmContext::new_with_core(primary.core_arc());
    assert_eq!(worker.core.threads.registered_context_count(), 2);
    assert!(std::ptr::eq(primary.ext::<Service>().unwrap(), worker.ext::<Service>().unwrap()));
    drop(primary);
    assert!(core.upgrade().is_some());
    assert_eq!(worker.core.threads.registered_context_count(), 1);
    assert!(Arc::ptr_eq(worker.vfs(), &vfs));
    assert_eq!(worker.vfs().read("/owned").unwrap(), b"shared");
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(worker);
    assert!(core.upgrade().is_none());
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

use crate::object::{NativeData, TypeDesc, Value};
use crate::exec::builtin_abi::BuiltinError;
use crate::object::ObjectProtocol;
use crate::exec::ops::{stringify::with_obj_str, vcall::{resolve_vcall, VCallTarget}};
use std::{cell::Cell, sync::Arc};

thread_local! { static PROTOCOL_CALLS: Cell<usize> = const { Cell::new(0) }; }

fn protocol_context(protocol: super::VmObjectProtocol) -> std::pin::Pin<Box<VmContext>> {
    let config = RuntimeConfig::from_getter(|_| None).vm_config();
    VmBuilder::bare(crate::pal::fs::default_vfs(), config)
        .build_with(super::composition::freeze, protocol)
}

fn protocol_module() -> crate::metadata::Module {
    crate::metadata::Module::new(crate::zpkg::image::ModuleData {
        name: "ProtocolTest".into(), string_pool: vec![], classes: vec![],
        func_index: Default::default(),
    }, vec![], Default::default())
}

fn protocol_type(name: &str) -> Arc<TypeDesc> {
    Arc::new(TypeDesc {
        class_flags: 0, visibility: 0, name: name.into(), base_name: None,
        fields: vec![], field_index: Default::default(), vtable: vec![],
        owner_assembly: Default::default(), vtable_index: Default::default(), cold: None,
        id: crate::object::tokens::TypeId(
            crate::object::tokens::alloc_type_id_block(1)),
    })
}

fn protocol_box(ctx: &VmContext, name: &str) -> Value {
    let Value::Object(obj) = ctx.heap().alloc_boxed_prim(
        protocol_type(name), &42i64.to_le_bytes(),
    ) else { panic!("expected allocated object") };
    Value::BoxedStruct(obj)
}

fn registered_get_type(ctx: &VmContext, value: &Value) -> Result<Value, BuiltinError> {
    PROTOCOL_CALLS.with(|calls| calls.set(calls.get() + 1));
    let Value::BoxedStruct(obj) = value else { panic!("receiver must remain boxed") };
    assert!(ctx.module().is_none(), "the consumer must pass its own context");
    Ok(Value::I64(if obj.type_desc().name == "Std.Int64" { 64 } else { 42 }))
}

fn registered_string(value: &Value) -> Result<String, BuiltinError> {
    PROTOCOL_CALLS.with(|calls| calls.set(calls.get() + 1));
    assert!(matches!(value, Value::Object(_)));
    Ok("registered default".into())
}

#[test]
fn object_protocol_boxed_get_type_consumes_registration_for_both_receiver_kinds() {
    PROTOCOL_CALLS.with(|calls| calls.set(0));
    let ctx = protocol_context(ObjectProtocol {
        get_type: registered_get_type, ..crate::corelib::object_protocol()
    });
    let module = protocol_module();
    for (name, expected) in [("Std.Int64", 64), ("Demo.Pair", 42)] {
        let boxed = protocol_box(&ctx, name);
        let root = ctx.heap().pin_root(boxed.clone());
        let result = resolve_vcall(&ctx, &module, &boxed, "GetType", 0, None).unwrap();
        assert!(matches!(result.target, VCallTarget::Immediate(Value::I64(n)) if n == expected));
        let (Value::BoxedStruct(before), Value::BoxedStruct(after)) = (&boxed, result.this) else {
            panic!("resolved receiver must remain boxed")
        };
        assert!(crate::object::ObjRef::ptr_eq(before, &after));
        ctx.heap().unpin_root(root);
    }
    assert_eq!(PROTOCOL_CALLS.with(Cell::get), 2);
}

#[test]
fn object_protocol_string_fallback_uses_registration_but_scalars_bypass_it() {
    PROTOCOL_CALLS.with(|calls| calls.set(0));
    let ctx = protocol_context(ObjectProtocol {
        default_to_string: registered_string, ..crate::corelib::object_protocol()
    });
    let module = protocol_module();
    let object = ctx.heap().alloc_object(protocol_type("Demo.Plain"), vec![], NativeData::None);
    let root = ctx.heap().pin_root(object.clone());
    assert_eq!(with_obj_str(&ctx, &module, &object, str::to_owned).unwrap(), "registered default");
    assert_eq!(with_obj_str(&ctx, &module, &Value::I64(19), str::to_owned).unwrap(), "19");
    assert_eq!(PROTOCOL_CALLS.with(Cell::get), 1);
    ctx.heap().unpin_root(root);
}

#[test]
fn object_protocol_consumer_errors_keep_the_original_channels() {
    fn get_type(_: &VmContext, _: &Value) -> Result<Value, BuiltinError> {
        Err(BuiltinError::Internal("registered GetType failure".into()))
    }
    fn default_to_string(_: &Value) -> Result<String, BuiltinError> {
        Err(BuiltinError::Internal("registered ToString failure".into()))
    }
    let ctx = protocol_context(ObjectProtocol { get_type, default_to_string, ..crate::corelib::object_protocol() });
    let module = protocol_module();
    let boxed = protocol_box(&ctx, "Std.Int64");
    let root = ctx.heap().pin_root(boxed.clone());
    let Err(error) = resolve_vcall(&ctx, &module, &boxed, "GetType", 0, None) else {
        panic!("registered error must propagate")
    };
    assert!(error.to_string().contains("registered GetType failure"));
    ctx.heap().unpin_root(root);
    let object = ctx.heap().alloc_object(protocol_type("Demo.Plain"), vec![], NativeData::None);
    let root = ctx.heap().pin_root(object.clone());
    let error = with_obj_str(&ctx, &module, &object, str::to_owned).unwrap_err();
    assert!(error.to_string().contains("registered ToString failure"));
    ctx.heap().unpin_root(root);
}

#[test]
fn object_protocol_default_services_are_shared_with_workers_without_retaining_the_core() {
    let primary = VmContext::new();
    let other = VmContext::with_vfs(crate::pal::fs::default_vfs());
    let worker = VmContext::new_with_core(primary.core_arc());
    assert!(std::ptr::eq(primary.core().object_protocol(), worker.core().object_protocol()));
    assert!(!std::ptr::eq(primary.core().object_protocol(), other.core().object_protocol()));
    let weak = Arc::downgrade(&primary.core_arc());
    drop(primary);
    let protocol = *worker.core().object_protocol();
    assert_eq!((protocol.default_to_string)(&Value::Null).unwrap(), "null");
    // Reflection needs the Std.Type shell; a bare VM deliberately returns null.
    worker.loader().install_lazy_loader(None, 0);
    worker.core.loader.lazy_loader.write().as_mut().unwrap()
        .insert_type("Std.Type".into(), protocol_type("Std.Type"));
    let receiver = protocol_box(&worker, "Std.Int64");
    let root = worker.heap().pin_root(receiver);
    let reflected = (protocol.get_type)(&worker, &receiver).unwrap();
    let Value::Object(ty) = reflected else { panic!("registered provider must materialize Std.Type") };
    assert_eq!(ty.type_desc().name, "Std.Type");
    worker.heap().unpin_root(root);
    assert!(matches!((protocol.get_type)(&worker, &Value::Null), Err(BuiltinError::Exception { .. })));
    drop(worker);
    assert!(weak.upgrade().is_none());
}

#[test]
fn method_type_materialization_uses_registered_providers_on_primary_and_worker() {
    fn named(ctx: &VmContext, name: &str) -> Value {
        assert!(ctx.module().is_none());
        assert_eq!(name, "Demo.Named");
        PROTOCOL_CALLS.with(|calls| calls.set(calls.get() + 1));
        Value::I64(41)
    }
    fn constructed(ctx: &VmContext, name: &str, args: &[Arc<str>]) -> Value {
        assert!(ctx.module().is_none());
        assert_eq!(name, "T");
        assert!(args.is_empty());
        PROTOCOL_CALLS.with(|calls| calls.set(calls.get() + 1));
        Value::I64(42)
    }
    PROTOCOL_CALLS.with(|calls| calls.set(0));
    let primary = protocol_context(ObjectProtocol {
        make_type_from_name: named,
        make_constructed_type: constructed,
        ..crate::corelib::object_protocol()
    });
    let args = vec![std::sync::Arc::from("Demo.Named")];
    use crate::exec::type_param_env::method_type_value;
    assert!(matches!(method_type_value(&primary, &args, 0), Value::I64(41)));
    assert!(matches!(method_type_value(&primary, &args, 1), Value::I64(42)));
    let worker = VmContext::new_with_core(primary.core_arc());
    drop(primary);
    assert!(matches!(method_type_value(&worker, &args, 0), Value::I64(41)));
    assert!(matches!(method_type_value(&worker, &[], 0), Value::I64(42)));
    assert_eq!(PROTOCOL_CALLS.with(Cell::get), 4);
}

#[test]
fn stack_allocation_policy_is_per_vm_and_shared_with_workers() {
    use crate::exec::stack_alloc::{stack_alloc_enabled, stats_enabled};
    let mut contexts = Vec::new();
    for (value, enabled, stats) in [("on", true, false), ("off", false, false), ("stats", true, true)] {
        let mut settings = RuntimeConfig::from_getter(|_| None);
        settings.stackalloc = Some(value.into());
        let ctx = configured_context(settings.vm_config());
        let worker = VmContext::new_with_core(ctx.core.clone());
        assert_eq!(stack_alloc_enabled(&ctx), enabled);
        assert_eq!(stats_enabled(&ctx), stats);
        assert_eq!(stack_alloc_enabled(&worker), enabled);
        assert_eq!(stats_enabled(&worker), stats);
        contexts.push((ctx, enabled, stats));
    }
    for (ctx, enabled, stats) in contexts {
        assert_eq!(stack_alloc_enabled(&ctx), enabled);
        assert_eq!(stats_enabled(&ctx), stats);
    }
}

#[test]
fn safepoint_policy_is_per_vm_and_shared_by_worker_resets() {
    use crate::threads::safepoint::{throttle_n, check_safepoint};
    let mut contexts = Vec::new();
    for throttle in [1, 7, 1024] {
        let mut settings = RuntimeConfig::from_getter(|_| None);
        settings.safepoint_throttle = throttle;
        let ctx = configured_context(settings.vm_config());
        let worker = VmContext::new_with_core(ctx.core.clone());
        for view in [&ctx, &worker] {
            assert_eq!(throttle_n(view), throttle);
            assert_eq!(view.threads.safepoint_counter_for_test(), throttle);
            view.threads.force_safepoint();
            check_safepoint(view);
            assert_eq!(view.threads.safepoint_counter_for_test(), throttle);
        }
        contexts.push((ctx, throttle));
    }
    for (ctx, throttle) in contexts { assert_eq!(throttle_n(&ctx), throttle); }
}


fn configured_context(config: crate::config::VmConfig) -> std::pin::Pin<Box<VmContext>> {
    VmBuilder::bare(crate::pal::fs::default_vfs(), config).build()
}

#[test]
fn typeof_forwards_the_original_argument_to_the_registered_provider() {
    let ctx = protocol_context(ObjectProtocol {
        make_constructed_type: |_, name, args| {
            assert_eq!(args.len(), 1);
            assert!(std::ptr::eq(name, args[0].as_ref()));
            assert_eq!(Arc::strong_count(&args[0]), 1);
            Value::I64(42)
        },
        ..crate::corelib::object_protocol()
    });
    let args: [Arc<str>; 1] = [Arc::from("Demo.记录")];
    let env = crate::exec::type_param_env::TypeParamEnv::new(&args, None);
    assert!(matches!(env.reflect_type(&ctx, "$mta:0", &args), Value::I64(42)));
}

#[test]
#[ignore = "run optimized with --ignored --nocapture"]
fn vm_cost_reflection_args() {
    use crate::exec::type_param_env::TypeParamEnv;
    use std::hint::black_box;
    let args: [Arc<str>; 3] = ["int", "Demo.Box<string>", "Demo.记录[]"].map(Arc::from);
    let env = TypeParamEnv::new(&[], None);
    let transport = protocol_context(ObjectProtocol {
        make_constructed_type: |_, _, args| Value::I64(black_box(args).len() as i64),
        ..crate::corelib::object_protocol()
    });
    const N: usize = 200_000;
    for count in [0, 1, 3] {
        let start = std::time::Instant::now();
        for _ in 0..N {
            black_box(env.reflect_type(&transport, black_box("Demo.Generic"), black_box(&args[..count])));
        }
        println!("transport{count} {:.2} ns/op", start.elapsed().as_secs_f64() * 1e9 / N as f64);
    }
}
