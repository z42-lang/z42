//! Per-VM package loading and pending type-owner resolution state.
use parking_lot::{Mutex, RwLock};
use std::sync::{Arc, atomic::AtomicUsize};
use crate::pal::fs::Vfs;
use super::{LazyLoader, contexts::ContextRegistry, fusion_inputs::FusionInputSource};

pub struct LoaderState {
    native_loading: std::sync::OnceLock<super::NativeLoading>,
    pub(super) file_resolver: std::sync::OnceLock<Arc<dyn super::FileResolver>>,
    pub(super) missing_sdk_hint: std::sync::OnceLock<Box<str>>,
    pub(crate) fusion_inputs: FusionInputSource,
    /// Shared reads are sufficient after symbol registration; loading takes the write lock.
    pub lazy_loader: RwLock<Option<LazyLoader>>,
    /// Owner type names queued by resolution, drained before use.
    pub pending_type_loads: Mutex<Vec<String>>,
    /// Mirror of the queue length, maintained under its lock. Only zero proves no work.
    pub pending_type_load_count: AtomicUsize,
    /// Nonzero while a drain detaches queued work for processing.
    /// Without it, empty queues can falsely imply type loading has quiesced.
    pub type_load_batch_inflight: AtomicUsize,
    pub(super) context_registry: Arc<Mutex<ContextRegistry>>,
    /// Drop after the loader and contexts that use this injected file-system provider.
    pub vfs: Arc<dyn Vfs>,
}

impl LoaderState {
    pub(super) fn configure_native(&self, settings: super::NativeLoading) -> anyhow::Result<()> {
        self.native_loading.set(settings).map_err(|_| anyhow::anyhow!("native loading settings are already frozen"))
    }
    pub(super) fn native_loading(&self) -> &super::NativeLoading {
        self.native_loading.get_or_init(Default::default)
    }

    pub(crate) fn new(vfs: Arc<dyn Vfs>, fusion_inputs: FusionInputSource) -> Self {
        Self {
            native_loading: Default::default(),
            file_resolver: Default::default(),
            missing_sdk_hint: Default::default(),
            fusion_inputs,
            lazy_loader: RwLock::new(None),
            pending_type_loads: Mutex::new(Vec::new()),
            pending_type_load_count: AtomicUsize::new(0),
            type_load_batch_inflight: AtomicUsize::new(0),
            context_registry: Arc::new(Mutex::new(ContextRegistry::new())),
            vfs,
        }
    }
}
