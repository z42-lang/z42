//! Per-VM baseline engine state, Core domain service bundle, and lock-free TLS plan caches.

pub(crate) mod frame;

use core::ffi::c_void;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::RwLock;

use z42_abi::component::{
    ComponentInterface, ComponentStatus, InterfaceRef, ServiceLocator,
};
use z42_abi::ir::IrFunction;
use z42_abi::layout::{VmLayout, VM_LAYOUT_VERSION};
use z42_abi::services::{
    ArrayService, CodegenService, DispatchService, FrameService, ObjectService, StructService,
};
use z42_abi::types::{FuncHandle, ModuleHandle, ThreadHandle, VmHandle};

use crate::fusion::{plan_ir_tails, SuperInstr};

/// Bundle of Core's 6 stateless `'static` domain service vtables plus [`VmLayout`].
#[derive(Clone, Copy)]
pub(crate) struct ServiceBundle {
    pub(crate) frame: FrameService,
    pub(crate) object: ObjectService,
    pub(crate) array: ArrayService,
    pub(crate) structs: StructService,
    pub(crate) dispatch: DispatchService,
    pub(crate) layout: &'static VmLayout,
}

unsafe impl Send for ServiceBundle {}
unsafe impl Sync for ServiceBundle {}

impl ServiceBundle {
    pub(crate) unsafe fn query(locator: *const ServiceLocator, vm: VmHandle) -> Option<Self> {
        let loc = unsafe { locator.as_ref()? };
        let frame = unsafe { query_table::<FrameService>(loc, vm)? };
        let object = unsafe { query_table::<ObjectService>(loc, vm)? };
        let array = unsafe { query_table::<ArrayService>(loc, vm)? };
        let structs = unsafe { query_table::<StructService>(loc, vm)? };
        let dispatch = unsafe { query_table::<DispatchService>(loc, vm)? };
        let codegen = unsafe { query_table::<CodegenService>(loc, vm)? };
        let layout_ptr = unsafe { (codegen.vm_layout)() };
        if layout_ptr.is_null() {
            return None;
        }
        let layout = unsafe { &*layout_ptr };
        if layout.abi_version != VM_LAYOUT_VERSION
            || layout.struct_size as usize != core::mem::size_of::<VmLayout>()
        {
            return None;
        }
        Some(Self {
            frame,
            object,
            array,
            structs,
            dispatch,
            layout,
        })
    }

    #[inline(always)]
    pub(crate) unsafe fn check_safepoint(&self, thread: ThreadHandle) {
        let slot = unsafe {
            &*(thread
                .cast::<u8>()
                .offset(self.layout.vm_safepoint_skip_offset as isize)
                .cast::<AtomicU32>())
        };
        let rem = slot.load(Ordering::Relaxed);
        if rem > 1 {
            slot.store(rem - 1, Ordering::Relaxed);
            return;
        }
        unsafe { (self.frame.check_safepoint_slow)(thread) };
    }

    #[inline(always)]
    pub(crate) unsafe fn has_async_cont(&self, thread: ThreadHandle) -> bool {
        let slot = unsafe {
            &*(thread
                .cast::<u8>()
                .offset(self.layout.vm_async_pending_offset as isize)
                .cast::<AtomicU8Like>())
        };
        slot.0.load(Ordering::Relaxed) != 0
    }

    #[inline(always)]
    pub(crate) unsafe fn has_optimizing_engine(&self, thread: ThreadHandle) -> bool {
        let slot = unsafe {
            &*(thread
                .cast::<u8>()
                .offset(self.layout.vm_optimizing_engine_offset as isize)
                .cast::<AtomicPtr<c_void>>())
        };
        !slot.load(Ordering::Relaxed).is_null()
    }
}

#[repr(transparent)]
struct AtomicU8Like(std::sync::atomic::AtomicU8);

unsafe fn query_table<T: ComponentInterface>(
    locator: &ServiceLocator,
    vm: VmHandle,
) -> Option<T> {
    let mut iface = InterfaceRef::NONE;
    let status = unsafe { (locator.get_service)(vm, T::ID, T::VERSION, &mut iface) };
    if status != ComponentStatus::OK || iface.api.is_null() {
        return None;
    }
    let header = unsafe { *iface.api };
    if header.version != T::VERSION || header.size as usize != core::mem::size_of::<T>() {
        return None;
    }
    Some(unsafe { *iface.api.cast::<T>() })
}

/// Prepared interpreter execution plan for one Core `Function`.
///
/// Heap-pinned inside [`BaselineEngine::plans`] until the engine is destroyed;
/// raw pointers returned by [`BaselineEngine::plan_of`] remain valid for the
/// lifetime of the engine.
pub(crate) struct PreparedPlan {
    pub(crate) func: FuncHandle,
    pub(crate) ir: *const IrFunction,
    pub(crate) fused_tails: Box<[Option<SuperInstr>]>,
}

// SAFETY: `ir` points into Core's immutable `Function::lowered_ir` (`OnceLock`);
// `fused_tails` is immutable once constructed.
unsafe impl Send for PreparedPlan {}
unsafe impl Sync for PreparedPlan {}

impl PreparedPlan {
    #[inline(always)]
    pub(crate) unsafe fn ir(&self) -> &IrFunction {
        unsafe { &*self.ir }
    }

    /// True when module-init + owner-cctor barriers are already settled and no
    /// symbol ambiguity exists — allows hot direct calls to skip Core FFI entirely.
    #[inline(always)]
    pub(crate) unsafe fn call_barriers_clear(&self) -> bool {
        let ir = unsafe { &*self.ir };
        if ir.call_init_ready_ptr.is_null()
            || ir.barrier_epoch_ptr.is_null()
            || ir.symbol_ambiguity_ptr.is_null()
        {
            return false;
        }
        let ready = unsafe { &*ir.call_init_ready_ptr.cast::<AtomicU32>() }.load(Ordering::Relaxed);
        let epoch = unsafe { &*ir.barrier_epoch_ptr.cast::<AtomicU32>() }.load(Ordering::Relaxed);
        if ready == 0 || ready != epoch {
            return false;
        }
        !unsafe { &*ir.symbol_ambiguity_ptr.cast::<AtomicBool>() }.load(Ordering::Relaxed)
    }
}

static NEXT_ENGINE_ID: AtomicU64 = AtomicU64::new(1);

/// Per-VM baseline interpreter engine instance owned behind `EngineHandle`.
pub(crate) struct BaselineEngine {
    pub(crate) id: u64,
    pub(crate) services: ServiceBundle,
    plans: RwLock<HashMap<u64, Box<PreparedPlan>>>,
}

unsafe impl Send for BaselineEngine {}
unsafe impl Sync for BaselineEngine {}

/// Thread-local fast lookup cache avoiding `RwLock` and Core `fn_by_id` on hot calls.
struct TlsPlanCache {
    engine_id: u64,
    module_ptr: usize,
    by_ir_id: HashMap<u64, *const PreparedPlan>,
    by_id: Vec<Option<*const PreparedPlan>>,
}

impl TlsPlanCache {
    fn new() -> Self {
        Self {
            engine_id: 0,
            module_ptr: 0,
            by_ir_id: HashMap::new(),
            by_id: Vec::new(),
        }
    }

    #[inline(always)]
    fn sync(&mut self, engine_id: u64, module: ModuleHandle) {
        let m = module as usize;
        if self.engine_id != engine_id || self.module_ptr != m {
            self.by_ir_id.clear();
            self.by_id.clear();
            self.engine_id = engine_id;
            self.module_ptr = m;
        }
    }
}

thread_local! {
    static TLS_PLANS: RefCell<TlsPlanCache> = RefCell::new(TlsPlanCache::new());
}

impl BaselineEngine {
    pub(crate) fn new(services: ServiceBundle) -> Self {
        Self {
            id: NEXT_ENGINE_ID.fetch_add(1, Ordering::Relaxed),
            services,
            plans: RwLock::new(HashMap::new()),
        }
    }

    /// Resolve or lazily build the [`PreparedPlan`] for `func`.
    ///
    /// Queries Core's cached `IrFunction` (`OnceLock::get`) and keys by its process-unique
    /// monotonic `ir_id`, preventing stale pointers even if a test mutates or reallocates
    /// a `Function` at the same address.
    #[inline]
    pub(crate) unsafe fn plan_of(
        &self,
        thread: ThreadHandle,
        module: ModuleHandle,
        func: FuncHandle,
    ) -> Option<&PreparedPlan> {
        let mut ir_ptr: *const IrFunction = core::ptr::null();
        let st = unsafe { (self.services.dispatch.prepare_function)(thread, module, func, &mut ir_ptr) };
        if st != ComponentStatus::OK || ir_ptr.is_null() {
            return None;
        }
        let ir_id = unsafe { (*ir_ptr).ir_id };
        let hit = TLS_PLANS.with(|cell| {
            let mut cache = cell.borrow_mut();
            cache.sync(self.id, module);
            cache.by_ir_id.get(&ir_id).copied()
        });
        if let Some(ptr) = hit {
            return Some(unsafe { &*ptr });
        }
        unsafe { self.plan_of_slow(module, func, ir_ptr, ir_id) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn plan_of_slow(
        &self,
        module: ModuleHandle,
        func: FuncHandle,
        ir_ptr: *const IrFunction,
        ir_id: u64,
    ) -> Option<&PreparedPlan> {
        if let Ok(guard) = self.plans.read() {
            if let Some(existing) = guard.get(&ir_id) {
                let ptr = (&**existing) as *const PreparedPlan;
                TLS_PLANS.with(|cell| {
                    let mut cache = cell.borrow_mut();
                    cache.sync(self.id, module);
                    cache.by_ir_id.insert(ir_id, ptr);
                });
                return Some(unsafe { &*ptr });
            }
        }
        let fused_tails = plan_ir_tails(unsafe { &*ir_ptr });
        let built = Box::new(PreparedPlan {
            func,
            ir: ir_ptr,
            fused_tails,
        });
        let ptr = match self.plans.write() {
            Ok(mut guard) => {
                let entry = guard.entry(ir_id).or_insert(built);
                (&**entry) as *const PreparedPlan
            }
            Err(_) => return None,
        };
        TLS_PLANS.with(|cell| {
            let mut cache = cell.borrow_mut();
            cache.sync(self.id, module);
            cache.by_ir_id.insert(ir_id, ptr);
        });
        Some(unsafe { &*ptr })
    }

    /// Resolve a `FnId` token directly to a [`PreparedPlan`] using the thread-local flat table
    /// (1 array load on hit, zero locks, zero Core FFI).
    #[inline(always)]
    pub(crate) unsafe fn plan_by_fn_id(
        &self,
        thread: ThreadHandle,
        module: ModuleHandle,
        fn_id: u32,
    ) -> Option<&PreparedPlan> {
        let idx = fn_id as usize;
        let hit = TLS_PLANS.with(|cell| {
            let mut cache = cell.borrow_mut();
            cache.sync(self.id, module);
            cache.by_id.get(idx).copied().flatten()
        });
        if let Some(ptr) = hit {
            return Some(unsafe { &*ptr });
        }
        unsafe { self.plan_by_fn_id_slow(thread, module, fn_id) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn plan_by_fn_id_slow(
        &self,
        thread: ThreadHandle,
        module: ModuleHandle,
        fn_id: u32,
    ) -> Option<&PreparedPlan> {
        let mut func: FuncHandle = core::ptr::null();
        let st = unsafe { (self.services.dispatch.fn_by_id)(thread, module, fn_id, &mut func) };
        if st != ComponentStatus::OK || func.is_null() {
            return None;
        }
        let plan = unsafe { self.plan_of(thread, module, func)? };
        let ptr = plan as *const PreparedPlan;
        let idx = fn_id as usize;
        TLS_PLANS.with(|cell| {
            let mut cache = cell.borrow_mut();
            cache.sync(self.id, module);
            if idx < 65_536 {
                if cache.by_id.len() <= idx {
                    cache.by_id.resize(idx + 1, None);
                }
                cache.by_id[idx] = Some(ptr);
            }
        });
        Some(plan)
    }
}
