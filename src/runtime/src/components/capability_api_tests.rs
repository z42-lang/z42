use super::{api, api::ComponentOptions, execution_roles::ExecutionBindings};
use crate::{components::abi::*, vm::VmContext};
use std::sync::{Mutex, atomic::{AtomicUsize, Ordering}};

static LOCK: Mutex<()> = Mutex::new(());
static CREATES: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
const FIRST: ComponentId = ComponentId::new(0xc001);
const RENAMED: ComponentId = ComponentId::new(0xc002);
const WRONG_VERSION: ComponentId = ComponentId::new(0xc003);

unsafe extern "C" fn create_engine(
    _: InstanceHandle,
    _: ThreadHandle,
    _: ModuleHandle,
    _: z42_abi::types::AbiTierConfig,
    _: *mut EngineHandle,
) -> ComponentStatus {
    ComponentStatus::OK
}
unsafe extern "C" fn destroy_engine(_: EngineHandle) {}
unsafe extern "C" fn module_of(_: EngineHandle) -> ModuleHandle { core::ptr::null() }
unsafe extern "C" fn osr_threshold(_: EngineHandle) -> u32 { 0 }
unsafe extern "C" fn invoke_entry(
    _: EngineHandle,
    _: ThreadHandle,
    _: ModuleHandle,
    _: FuncHandle,
    _: *const z42_abi::types::AbiCallArgs,
    _: *mut z42_abi::types::AbiExecOutcome,
) -> ComponentStatus {
    ComponentStatus::OK
}
unsafe extern "C" fn try_invoke_tiered(
    _: EngineHandle,
    _: ThreadHandle,
    _: z42_abi::types::AbiTierTargetKind,
    _: usize,
    _: FuncHandle,
    _: *const z42_abi::types::AbiCallArgs,
    _: z42_abi::types::AbiOpaqueSpan,
    _: *mut z42_abi::types::AbiExecOutcome,
) -> z42_abi::types::AbiTryStatus {
    z42_abi::types::AbiTryStatus::Fallthrough
}
unsafe extern "C" fn try_osr(
    _: EngineHandle,
    _: ThreadHandle,
    _: FuncHandle,
    _: usize,
    _: *const z42_abi::types::AbiOsrState,
    _: *mut z42_abi::types::AbiExecOutcome,
) -> z42_abi::types::AbiTryStatus {
    z42_abi::types::AbiTryStatus::Fallthrough
}
static JIT_API: OptimizingEngineApi = OptimizingEngineApi {
    header: ApiHeader::of::<OptimizingEngineApi>(OptimizingEngineApi::VERSION),
    create_engine,
    destroy_engine,
    module_of,
    osr_threshold,
    invoke_entry,
    try_invoke_tiered,
    try_osr,
};
unsafe extern "C" fn create(_: *const ServiceLocator, _: VmHandle, out: *mut InstanceHandle) -> ComponentStatus {
    CREATES.fetch_add(1, Ordering::SeqCst);
    LIVE.fetch_add(1, Ordering::SeqCst);
    unsafe { *out = Box::into_raw(Box::new(0u8)).cast(); }
    ComponentStatus::OK
}
unsafe extern "C" fn destroy(state: InstanceHandle) {
    unsafe { drop(Box::from_raw(state.cast::<u8>())); }
    LIVE.fetch_sub(1, Ordering::SeqCst);
}
unsafe extern "C" fn query(state: InstanceHandle, id: InterfaceId, version: u32, out: *mut InterfaceRef) -> ComponentStatus {
    unsafe { *out = InterfaceRef::NONE; }
    if id != OptimizingEngineApi::ID || version != OptimizingEngineApi::VERSION { return ComponentStatus::UNAVAILABLE; }
    unsafe { *out = InterfaceRef { api: &JIT_API.header, context: state }; }
    ComponentStatus::OK
}
static SPEC: [InterfaceSpec; 1] = [InterfaceSpec::of::<OptimizingEngineApi>()];
static BAD_SPEC: [InterfaceSpec; 1] = [InterfaceSpec { version: 99, ..InterfaceSpec::of::<OptimizingEngineApi>() }];
const fn descriptor(id: ComponentId, specs: &'static [InterfaceSpec]) -> ComponentDescriptor {
    ComponentDescriptor {
        header: ApiHeader::of::<ComponentDescriptor>(COMPONENT_ABI_VERSION), build_id: CABI_COMPONENT_BUILD_ID,
        id, dependencies: IdSpan::EMPTY, interfaces: InterfaceSpan { data: specs.as_ptr(), len: specs.len() },
        create_vm: Some(create), destroy_vm: Some(destroy), query_interface: Some(query),
    }
}
static ORIGINAL: ComponentDescriptor = descriptor(FIRST, &SPEC);
static REPLACEMENT: ComponentDescriptor = descriptor(RENAMED, &SPEC);
static WRONG: ComponentDescriptor = descriptor(WRONG_VERSION, &BAD_SPEC);
unsafe extern "C" fn first() -> *const ComponentDescriptor { &ORIGINAL }
unsafe extern "C" fn renamed() -> *const ComponentDescriptor { &REPLACEMENT }
unsafe extern "C" fn wrong() -> *const ComponentDescriptor { &WRONG }

fn consume(ctx: &VmContext) -> u32 {
    let engine = api::optimizing_engine(ctx).unwrap().unwrap();
    engine.header.version
}

#[test]
fn changing_provider_identity_does_not_change_the_role_consumer() {
    let _guard = LOCK.lock().unwrap();
    CREATES.store(0, Ordering::SeqCst);
    for (id, init) in [(FIRST, first as ComponentInit), (RENAMED, renamed as ComponentInit)] {
        let ctx = VmContext::new();
        assert!(api::optimizing_engine(&ctx).unwrap().is_none());
        let options = unsafe { ComponentOptions::default().with_static(id, init) };
        let bindings = ExecutionBindings::new([(api::ExecutionRole::Optimizing, id)]).unwrap();
        options.install_bound(&ctx, bindings).unwrap();
        assert_eq!(consume(&ctx), OptimizingEngineApi::VERSION);
    }
    assert_eq!(CREATES.load(Ordering::SeqCst), 2);
    assert_eq!(LIVE.load(Ordering::SeqCst), 0);
}

#[test]
fn invalid_or_ambiguous_bindings_fail_before_instances_are_created() {
    let _guard = LOCK.lock().unwrap();
    CREATES.store(0, Ordering::SeqCst);
    assert!(ExecutionBindings::new([
        (api::ExecutionRole::Baseline, FIRST), (api::ExecutionRole::Baseline, RENAMED),
    ]).is_err());
    assert!(ExecutionBindings::new([
        (api::ExecutionRole::Optimizing, FIRST), (api::ExecutionRole::Optimizing, RENAMED),
    ]).is_err());
    for (id, init, requested) in [
        (FIRST, first as ComponentInit, RENAMED),
        (WRONG_VERSION, wrong as ComponentInit, WRONG_VERSION),
    ] {
        let ctx = VmContext::new();
        let options = unsafe { ComponentOptions::default().with_static(id, init) };
        let bindings = ExecutionBindings::new([(api::ExecutionRole::Optimizing, requested)]).unwrap();
        assert!(options.install_bound(&ctx, bindings).is_err());
        assert!(ctx.core().components().get().is_none());
        assert!(api::optimizing_engine(&ctx).unwrap().is_none());
    }
    for specs in [
        vec![],
        vec![InterfaceSpec { size: SPEC[0].size + 8, ..SPEC[0] }],
        vec![InterfaceSpec { alignment: SPEC[0].alignment * 2, ..SPEC[0] }],
    ] {
        let factory = unsafe { super::catalog::Factory::from_validated_descriptor(&ORIGINAL, vec![], specs) }.unwrap();
        let bindings = ExecutionBindings::new([(api::ExecutionRole::Optimizing, FIRST)]).unwrap();
        assert!(api::VmComponents::create_bound(&[std::sync::Arc::new(factory)], 1, bindings).is_err());
    }
    assert_eq!(CREATES.load(Ordering::SeqCst), 0);
}

#[test]
fn role_queries_are_read_only_and_worker_leases_preserve_lifetime() {
    let _guard = LOCK.lock().unwrap();
    CREATES.store(0, Ordering::SeqCst);
    let ctx = VmContext::new();
    let options = unsafe { ComponentOptions::default().with_static(RENAMED, renamed) };
    for _ in 0..4 { assert!(api::optimizing_engine(&ctx).unwrap().is_none()); }
    assert_eq!(CREATES.load(Ordering::SeqCst), 0);
    options.install_bound(&ctx, ExecutionBindings::new([(api::ExecutionRole::Optimizing, RENAMED)]).unwrap()).unwrap();
    let weak = std::sync::Arc::downgrade(ctx.core());
    let worker = VmContext::new_with_core(ctx.core_arc());
    let lease = api::optimizing_engine(&worker).unwrap().unwrap();
    assert_eq!(consume(&ctx), consume(&worker));
    assert_eq!(CREATES.load(Ordering::SeqCst), 1);
    drop(ctx); drop(worker);
    assert!(weak.upgrade().is_some());
    assert_eq!(LIVE.load(Ordering::SeqCst), 1);
    assert_eq!(lease.header.version, OptimizingEngineApi::VERSION);
    drop(lease);
    assert!(weak.upgrade().is_none());
    assert_eq!(LIVE.load(Ordering::SeqCst), 0);
}

#[cfg(feature = "component-loading")]
#[test]
fn checking_a_real_library_candidate_does_not_open_it() {
    let fixture = super::component_tests::fixture();
    let path = fixture.with_file_name(crate::pal::dynlib::file_name(&format!("z42_query_probe_{}", std::process::id())));
    std::fs::copy(fixture, &path).unwrap();
    assert!(!crate::loader::code::is_loaded(&path));
    assert!(super::backends::known_source(&path));
    assert!(!crate::loader::code::is_loaded(&path), "a presence query loaded native code");
    let _image = unsafe { crate::loader::code::open(&path, &Default::default()) }.unwrap();
    assert!(crate::loader::code::is_loaded(&path), "explicit preparation loads the same valid image");
    // Windows keeps mapped DLL files locked; the build directory owns this copy
    // until the test process exits and releases its process-lifetime image cache.
}

#[test]
fn component_vm_imports_stay_on_the_consumption_contract() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("crates");
    for component in ["z42-jit"] {
        let mut directories = vec![root.join(component).join("src")];
        while let Some(directory) = directories.pop() {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { directories.push(path); continue; }
                if path.extension().is_none_or(|ext| ext != "rs") { continue; }
                let source = std::fs::read_to_string(&path).unwrap();
                let grouped_owner = source.split("use z42::{").skip(1).any(|imports| {
                    imports.split('}').next().unwrap().split(',').any(|name| name.trim() == "vm")
                });
                assert!(!grouped_owner && !source.contains("crate::vm::")
                    && !source.contains("z42::vm::") && !source.contains("use z42::vm;"),
                    "{} imports the VM implementation; use components::bridge", path.display());
            }
        }
    }
}
