//! Load and validate factories before creating any per-VM instances.
use anyhow::{bail, Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, OnceLock},
};
use crate::components::abi::*;

pub(crate) struct Factory {
    pub(crate) id: ComponentId,
    pub(crate) dependencies: Vec<ComponentId>,
    pub(crate) interfaces: Vec<InterfaceSpec>,
    pub(crate) create: CreateVm,
    pub(crate) destroy: DestroyVm,
    pub(crate) query: QueryInterface,
    #[cfg(feature = "component-loading")]
    pub(crate) library: Option<Arc<crate::loader::code::CodeImage>>,
}

impl Factory {
    /// # Safety
    /// Descriptor callbacks, interfaces and dependency metadata have been validated;
    /// native code and immutable tables remain alive until this factory is released.
    pub(crate) unsafe fn from_validated_descriptor(descriptor: &ComponentDescriptor,
        dependencies: Vec<ComponentId>, interfaces: Vec<InterfaceSpec>) -> Result<Self> {
        Ok(Self {
            id: descriptor.id, dependencies, interfaces,
            create: descriptor.create_vm.ok_or_else(|| anyhow::anyhow!("component {} has no create_vm", descriptor.id))?,
            destroy: descriptor.destroy_vm.ok_or_else(|| anyhow::anyhow!("component {} has no destroy_vm", descriptor.id))?,
            query: descriptor.query_interface.ok_or_else(|| anyhow::anyhow!("component {} has no query_interface", descriptor.id))?,
            #[cfg(feature = "component-loading")]
            library: None,
        })
    }
    pub(crate) fn id(&self) -> ComponentId { self.id }
    pub(crate) fn dependencies(&self) -> &[ComponentId] { &self.dependencies }
    #[cfg(all(test, feature = "component-loading"))]
    pub(crate) fn library(&self) -> Option<&Arc<crate::loader::code::CodeImage>> { self.library.as_ref() }
    /// # Safety
    /// This library owns every callback and table retained by the factory.
    #[cfg(feature = "component-loading")]
    pub(crate) unsafe fn with_library(mut self, library: Arc<crate::loader::code::CodeImage>) -> Self {
        self.library = Some(library); self
    }
}

#[derive(Clone)]
pub(super) enum Registration {
    Linked {
        origin: crate::loader::NativeOrigin,
        id: ComponentId,
        init: ComponentInit,
        cache: Arc<OnceLock<Result<Arc<Factory>, String>>>,
    },
    Runtime {
        id: ComponentId,
        path: PathBuf,
        symbol: String,
        cache: Arc<OnceLock<Result<Arc<Factory>, String>>>,
    },
}
pub(super) struct Catalog {
    pub(crate) factories: Vec<Arc<Factory>>,
}

/// Safety comes from unsafe registration: descriptors/spans are immutable and valid
/// while the factory's code is retained. Header validation precedes full reads.
unsafe fn copy_span<T: Copy>(data: *const T, len: usize) -> Result<Vec<T>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    if data.is_null()
        || (data as usize) % std::mem::align_of::<T>() != 0
        || len > isize::MAX as usize / std::mem::size_of::<T>().max(1)
    {
        bail!("invalid descriptor span");
    }
    Ok(unsafe { std::slice::from_raw_parts(data, len) }.to_vec())
}
unsafe fn read_descriptor(id: ComponentId, init: ComponentInit) -> Result<Factory> {
    let ptr = unsafe { init() };
    if ptr.is_null() || (ptr as usize) % std::mem::align_of::<ComponentDescriptor>() != 0 {
        bail!("component {id} returned a null or misaligned descriptor");
    }
    let header = unsafe { ptr.cast::<ApiHeader>().read() };
    if header.version != COMPONENT_ABI_VERSION
        || header.size as usize != std::mem::size_of::<ComponentDescriptor>()
    {
        bail!("component {id} descriptor ABI version/size mismatch");
    }
    let descriptor = unsafe { ptr.read() };
    if descriptor.id != id {
        bail!("component {id} returned unexpected ID {}", descriptor.id);
    }
    if descriptor.build_id != COMPONENT_BUILD_ID
        && descriptor.build_id != CABI_COMPONENT_BUILD_ID
    {
        bail!("component {id} build identity mismatch");
    }
    let dependencies =
        unsafe { copy_span(descriptor.dependencies.data, descriptor.dependencies.len) }?;
    let interfaces = unsafe { copy_span(descriptor.interfaces.data, descriptor.interfaces.len) }?;
    let mut ids = BTreeSet::new();
    for dependency in &dependencies {
        if !ids.insert(*dependency) {
            bail!("component {id} has duplicate dependency {dependency}");
        }
    }
    let mut ids = BTreeSet::new();
    for spec in &interfaces {
        if !ids.insert(spec.id)
            || spec.version == 0
            || (spec.size as usize) < std::mem::size_of::<ApiHeader>()
            || !spec.alignment.is_power_of_two()
            || (spec.alignment as usize) < std::mem::align_of::<ApiHeader>()
        {
            bail!(
                "component {id} has an invalid or duplicate interface {}",
                spec.id
            );
        }
    }
    unsafe { Factory::from_validated_descriptor(&descriptor, dependencies, interfaces) }
}
fn load(registration: &Registration, policy: &crate::loader::NativeLoading) -> Result<Factory> {
    match registration {
        Registration::Linked { id, init, .. } => unsafe { read_descriptor(*id, *init) },
        Registration::Runtime { id, path, symbol, .. } => {
            #[cfg(feature = "component-loading")]
            {
                let library = unsafe { crate::loader::code::open(path, policy) }?;
                let init = unsafe { library.symbol::<ComponentInit>(symbol) }?;
                let factory = unsafe { read_descriptor(*id, init) }?;
                Ok(unsafe { factory.with_library(library) })
            }
            #[cfg(not(feature = "component-loading"))]
            {
                let _ = (path, symbol);
                bail!("component {id}: dynamic component loading requires the `component-loading` feature");
            }
        }
    }
}
fn cached_load(registration: &Registration, policy: &crate::loader::NativeLoading) -> Result<Arc<Factory>> {
    policy.check(match registration { Registration::Linked { origin, .. } => *origin,
        Registration::Runtime { .. } => crate::loader::NativeOrigin::RuntimeLoad })?;
    let cache = match registration { Registration::Linked { cache, .. } | Registration::Runtime { cache, .. } => cache };
    cache.get_or_init(|| load(registration, policy).map(Arc::new).map_err(|e| format!("{e:#}")))
        .as_ref().map(Arc::clone).map_err(|e| anyhow::anyhow!("{e}"))
}
impl Catalog {
    pub(crate) fn load(registrations: &[Registration], roots: &[ComponentId], policy: &crate::loader::NativeLoading) -> Result<Self> {
        let mut providers = BTreeMap::new();
        // Reject duplicates before native initialization has side effects.
        for registration in registrations {
            let id = match registration {
                Registration::Linked { id, .. } | Registration::Runtime { id, .. } => *id,
            };
            if providers.insert(id, registration).is_some() {
                bail!("duplicate component {id}");
            }
        }
        // Only the enabled roots and their transitive dependencies load code.
        // Mark factories loaded before following edges, so cycles terminate here
        // and are rejected by the topological sort before any VM instance exists.
        let mut requested: BTreeSet<_> = roots.iter().copied().collect();
        let mut pending = BTreeMap::new();
        while let Some(id) = requested.pop_first() {
            if pending.contains_key(&id) { continue; }
            let registration = providers.get(&id)
                .ok_or_else(|| anyhow::anyhow!("missing component {id}"))?;
            let factory = cached_load(registration, policy).context("loading runtime component")?;
            for dep in factory.dependencies() {
                if !providers.contains_key(dep) {
                    bail!("component {} requires missing component {dep}", factory.id());
                }
                if !pending.contains_key(dep) { requested.insert(*dep); }
            }
            pending.insert(id, factory);
        }
        let mut done = BTreeSet::new();
        let mut ordered = Vec::new();
        while !pending.is_empty() {
            // Stable IDs order equally-ready providers; never rely on file/hash order.
            let id = pending
                .iter()
                .find(|(_, f)| f.dependencies().iter().all(|x| done.contains(x)))
                .map(|(id, _)| *id)
                .ok_or_else(|| anyhow::anyhow!("component dependency cycle"))?;
            let factory = pending
                .remove(&id)
                .ok_or_else(|| anyhow::anyhow!("component {id} disappeared"))?;
            done.insert(id);
            ordered.push(factory);
        }
        Ok(Self { factories: ordered })
    }
}
