//! Per-VM component instances. Factories own code; instances own state and borrowed
//! service contexts. Worker contexts share this registry through their VmCore.
use crate::vm::VmCore;
use super::catalog::Factory;
use anyhow::{bail, Result};
use parking_lot::Mutex;
use std::{
    collections::BTreeMap, ffi::c_void, marker::PhantomData, ops::Deref, ptr::NonNull, sync::Arc,
};
use crate::components::abi::*;
use super::execution_roles::{ExecutionBindings, ExecutionRole};

#[derive(Clone, Copy)]
struct CheckedInterface {
    value: InterfaceRef,
    spec: InterfaceSpec,
}
// Unsafe factory registration requires immutable tables and thread-safe callbacks.
// Service contexts and the owning instance keep their pointers alive.
unsafe impl Send for CheckedInterface {}
unsafe impl Sync for CheckedInterface {}

struct SharedServices {
    vm_id: u64,
    interfaces: Mutex<BTreeMap<(ComponentId, InterfaceId), CheckedInterface>>,
}
struct ServiceContext {
    shared: Arc<SharedServices>,
    component: ComponentId,
    #[cfg(test)]
    allowed: Vec<ComponentId>,
}

unsafe extern "C" fn vm_id(vm: VmHandle, out: *mut u64) -> ComponentStatus {
    if vm.is_null() || out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe {
        *out = (&*vm.cast::<ServiceContext>()).shared.vm_id;
    }
    ComponentStatus::OK
}
static VM_INFO: VmInfoService = VmInfoService {
    header: ApiHeader::of::<VmInfoService>(1),
    vm_id,
};
#[cfg(feature = "jit")]
unsafe extern "C" fn jit_symbols(out: *mut z42_abi::layout::HelperSymbolSpan) -> ComponentStatus {
    let Some(out) = (unsafe { out.as_mut() }) else { return ComponentStatus::INVALID_ARGUMENT };
    static SYMBOLS: std::sync::OnceLock<Vec<z42_abi::layout::HelperSymbol>> = std::sync::OnceLock::new();
    let symbols = SYMBOLS.get_or_init(crate::exec::jit_rt::helpers::helper_symbols);
    *out = z42_abi::layout::HelperSymbolSpan::from_slice(symbols);
    ComponentStatus::OK
}

// Only the compiler receives native helper addresses. The interpreter keeps
// the layout-only service, even in a process that also has a compiler.
#[cfg(feature = "jit")]
static JIT_CODEGEN: CodegenService = CodegenService {
    header: ApiHeader::of::<CodegenService>(CodegenService::VERSION),
    vm_layout: crate::exec::services::get_vm_layout,
    helper_symbols: jit_symbols,
};

unsafe extern "C" fn get_service(
    vm: VmHandle,
    id: InterfaceId,
    version: u32,
    out: *mut InterfaceRef,
) -> ComponentStatus {
    if vm.is_null() || out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe {
        *out = InterfaceRef::NONE;
    }
    if id == VmInfoService::ID && version == VmInfoService::VERSION {
        unsafe {
            *out = InterfaceRef {
                api: &VM_INFO.header,
                context: vm,
            };
        }
        return ComponentStatus::OK;
    }
    let ctx = unsafe { &*vm.cast::<ServiceContext>() };
    #[cfg(feature = "jit")]
    if ctx.component == JIT_COMPONENT && id == CodegenService::ID && version == CodegenService::VERSION {
        unsafe { (*out).api = &JIT_CODEGEN.header; }
        return ComponentStatus::OK;
    }
    if ctx.component == INTERP_COMPONENT || ctx.component == JIT_COMPONENT {
        if let Some(header) = crate::exec::services::lookup(id, version) {
            unsafe {
                *out = InterfaceRef {
                    api: header,
                    context: core::ptr::null_mut(),
                };
            }
            return ComponentStatus::OK;
        }
    }
    ComponentStatus::UNAVAILABLE
}
/// Internal test builds only: by-ID lookup over the instance's allowed set.
#[cfg(test)]
unsafe extern "C" fn query_component(
    vm: VmHandle,
    component: ComponentId,
    interface: InterfaceId,
    version: u32,
    out: *mut InterfaceRef,
) -> ComponentStatus {
    if vm.is_null() || out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe {
        *out = InterfaceRef::NONE;
    }
    let ctx = unsafe { &*vm.cast::<ServiceContext>() };
    if !ctx.allowed.contains(&component) {
        return ComponentStatus::UNAVAILABLE;
    }
    let map = ctx.shared.interfaces.lock();
    match map.get(&(component, interface)) {
        Some(value) if value.spec.version == version => {
            unsafe {
                *out = value.value;
            }
            ComponentStatus::OK
        }
        _ => ComponentStatus::UNAVAILABLE,
    }
}
/// Production components never query peers by ID: dependencies are resolved
/// through the descriptor's dependency closure by the management layer, so the
/// protocol slot answers UNAVAILABLE outside internal test builds.
#[cfg(not(test))]
unsafe extern "C" fn query_component_unavailable(
    _vm: VmHandle,
    _component: ComponentId,
    _interface: InterfaceId,
    _version: u32,
    out: *mut InterfaceRef,
) -> ComponentStatus {
    if out.is_null() {
        return ComponentStatus::INVALID_ARGUMENT;
    }
    unsafe { *out = InterfaceRef::NONE; }
    ComponentStatus::UNAVAILABLE
}

static RUNTIME_API: ServiceLocator = ServiceLocator {
    header: ApiHeader::of::<ServiceLocator>(COMPONENT_ABI_VERSION),
    get_service,
    #[cfg(test)]
    query_component,
    #[cfg(not(test))]
    query_component: query_component_unavailable,
};

struct Instance {
    factory: Arc<Factory>,
    state: InstanceHandle,
    context: Arc<ServiceContext>,
    interfaces: BTreeMap<InterfaceId, CheckedInterface>,
}
// The unsafe registration contract covers component state and callback concurrency.
// Arc owners prevent destruction while an interface or a VM can call the component.
unsafe impl Send for Instance {}
unsafe impl Sync for Instance {}
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            (self.factory.destroy)(self.state);
        }
        let mut map = self.context.shared.interfaces.lock();
        for id in self.interfaces.keys() {
            map.remove(&(self.factory.id, *id));
        }
    }
}
impl Instance {
    fn create(factory: Arc<Factory>, shared: Arc<SharedServices>) -> Result<Arc<Self>> {
        let context = Arc::new(ServiceContext {
            component: factory.id,
            #[cfg(test)]
            allowed: factory.dependencies.clone(),
            shared,
        });
        let mut state = std::ptr::null_mut();
        let status = unsafe {
            (factory.create)(
                &RUNTIME_API,
                Arc::as_ptr(&context) as *mut c_void,
                &mut state,
            )
        };
        if status != ComponentStatus::OK && state.is_null() {
            bail!(
                "component {} create_vm failed: status {}",
                factory.id,
                status.0
            );
        }
        // Even failed creation can return a destroyable partial instance. The guard
        // owns it before checking status or interfaces, so all exits clean it up.
        let mut instance = Self {
            factory,
            state,
            context,
            interfaces: BTreeMap::new(),
        };
        if status != ComponentStatus::OK {
            bail!(
                "component {} create_vm failed: status {}",
                instance.factory.id,
                status.0
            );
        }
        for spec in &instance.factory.interfaces {
            let mut value = InterfaceRef::NONE;
            let status =
                unsafe { (instance.factory.query)(state, spec.id, spec.version, &mut value) };
            if status != ComponentStatus::OK
                || value.api.is_null()
                || (value.api as usize) % spec.alignment as usize != 0
            {
                bail!(
                    "component {} did not provide interface {}: status {}",
                    instance.factory.id,
                    spec.id,
                    status.0
                );
            }
            let header = unsafe { &*value.api };
            if header.version != spec.version || header.size != spec.size {
                bail!(
                    "component {} interface {} version/size mismatch",
                    instance.factory.id,
                    spec.id
                );
            }
            instance
                .interfaces
                .insert(spec.id, CheckedInterface { value, spec: *spec });
        }
        let instance = Arc::new(instance);
        {
            let mut map = instance.context.shared.interfaces.lock();
            for (id, value) in &instance.interfaces {
                map.insert((instance.factory.id, *id), *value);
            }
        }
        Ok(instance)
    }
}

#[derive(Clone)]
pub(crate) struct VmComponents {
    instances: Vec<Arc<Instance>>,
    execution: ExecutionBindings,
}
impl Drop for VmComponents {
    fn drop(&mut self) {
        // Dependency users stop before their providers, on rollback and normal drop.
        while let Some(instance) = self.instances.pop() {
            drop(instance);
        }
    }
}
impl VmComponents {
    pub(super) fn create_bound(factories: &[Arc<Factory>], vm_id: u64, execution: ExecutionBindings) -> Result<Self> {
        execution.validate(factories)?;
        let mut result = Self {
            instances: Vec::new(),
            execution,
        };
        if factories.is_empty() {
            return Ok(result);
        }
        let shared = Arc::new(SharedServices {
            vm_id,
            interfaces: Mutex::new(BTreeMap::new()),
        });
        for factory in factories {
            result
                .instances
                .push(Instance::create(Arc::clone(factory), Arc::clone(&shared))?);
        }
        Ok(result)
    }
    #[cfg(any(test, feature = "jit"))]
    pub(super) fn jit_compiler(&self, core: Arc<VmCore>) -> Result<Option<ComponentLease<crate::components::abi::JitCompilerApi>>> {
        match self.execution.provider(ExecutionRole::Optimizing) {
            Some(id) => self.lease(id, core),
            None => Ok(None),
        }
    }
    pub(super) fn execution_code(&self, role: ExecutionRole) -> Option<Arc<dyn Send + Sync>> {
        self.execution.provider(role).and_then(|id| self.code_lease(id))
    }
    /// Borrow only code ownership, without retaining the VM or instance state.
    pub(crate) fn code_lease(&self, id: ComponentId) -> Option<Arc<dyn Send + Sync>> {
        self.instances.iter().find(|x| x.factory.id == id).map(|x| x.factory.clone() as Arc<dyn Send + Sync>)
    }
    pub(crate) fn ids(&self) -> Vec<ComponentId> {
        self.instances.iter().map(|x| x.factory.id).collect()
    }
    pub(crate) fn lease<T: ComponentInterface>(
        &self,
        id: ComponentId,
        core: Arc<VmCore>,
    ) -> Result<Option<ComponentLease<T>>> {
        let Some(instance) = self.instances.iter().find(|x| x.factory.id == id) else {
            return Ok(None);
        };
        let Some(value) = instance.interfaces.get(&T::ID) else {
            return Ok(None);
        };
        if value.spec.version != T::VERSION
            || value.spec.size as usize != std::mem::size_of::<T>()
            || value.spec.alignment as usize != std::mem::align_of::<T>()
            || (value.value.api as usize) % std::mem::align_of::<T>() != 0
        {
            bail!(
                "component {id} interface {} does not match requested table",
                T::ID
            );
        }
        let table = NonNull::new(value.value.api as *mut T)
            .ok_or_else(|| anyhow::anyhow!("component {id} returned a null table"))?;
        Ok(Some(ComponentLease {
            _instance: Arc::clone(instance),
            _core: core,
            table,
            #[cfg(any(test, feature = "jit"))]
            context: value.value.context,
            marker: PhantomData,
        }))
    }
}

/// A borrowed component table with ownership of its VM, instance and loaded code.
/// Drop this lease after its last callback; copied function pointers alone do not
/// extend component lifetime. Execution callbacks use their bound execution state.
pub(crate) struct ComponentLease<T: ComponentInterface> {
    // Release the extra instance reference before releasing the VM; the VM then
    // destroys the unique instances in dependency order while all services live.
    _instance: Arc<Instance>,
    _core: Arc<VmCore>,
    table: NonNull<T>,
    #[cfg(any(test, feature = "jit"))]
    context: InstanceHandle,
    marker: PhantomData<T>,
}
unsafe impl<T: ComponentInterface> Send for ComponentLease<T> {}
unsafe impl<T: ComponentInterface> Sync for ComponentLease<T> {}
#[cfg(any(test, feature = "jit"))]
impl<T: ComponentInterface> ComponentLease<T> {
    pub(crate) fn context(&self) -> InstanceHandle {
        self.context
    }
}
impl<T: ComponentInterface> Deref for ComponentLease<T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { self.table.as_ref() }
    }
}
