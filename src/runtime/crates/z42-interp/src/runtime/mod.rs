//! Per-VM baseline engine state, Core domain service bundle, and lock-free plan caches.

pub(crate) mod frame;

use core::ffi::c_void;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicUsize, Ordering};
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

use crate::fusion::SuperInstr;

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
    pub(crate) forward_token: u32,
    pub(crate) param_count: u32,
    pub(crate) method_flags: u32,
    pub(crate) has_direct_field_reader: u8,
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

const FAST_ID_SEG_SHIFT: u32 = 8;
const FAST_ID_SEG_LEN: usize = 1 << FAST_ID_SEG_SHIFT;
const FAST_ID_SEG_MASK: usize = FAST_ID_SEG_LEN - 1;
/// 256 segments × 256 slots = 65_536 ids covered lock-free with zero TLS.
const FAST_ID_EXTRA_SEGS: usize = 255;
const FAST_ID_LIMIT: usize = (FAST_ID_EXTRA_SEGS + 1) * FAST_ID_SEG_LEN;

type FastIdSeg = [AtomicPtr<PreparedPlan>; FAST_ID_SEG_LEN];

fn alloc_empty_seg() -> Box<FastIdSeg> {
    let mut v: Vec<AtomicPtr<PreparedPlan>> = Vec::with_capacity(FAST_ID_SEG_LEN);
    for _ in 0..FAST_ID_SEG_LEN {
        v.push(AtomicPtr::new(core::ptr::null_mut()));
    }
    match v.into_boxed_slice().try_into() {
        Ok(arr) => arr,
        Err(_) => unreachable!("Vec had exact length FAST_ID_SEG_LEN"),
    }
}

/// Lock-free `usize -> *const PreparedPlan` segmented table owned by [`BaselineEngine`].
///
/// Used for both `ir_id` (process-unique) and `FnId` (primary-module-scoped) so hot
/// `Call`, `VCall`, `CallIndirect`, and `invoke_entry` paths never hit `thread_local!`
/// (`__tls_get_addr@PLT` in `cdylib`) or `RwLock` / `HashMap`.
struct SegPlanTable {
    seg0: Box<FastIdSeg>,
    extra: Box<[AtomicPtr<FastIdSeg>; FAST_ID_EXTRA_SEGS]>,
}

impl SegPlanTable {
    fn new() -> Self {
        let mut extra_vec: Vec<AtomicPtr<FastIdSeg>> = Vec::with_capacity(FAST_ID_EXTRA_SEGS);
        for _ in 0..FAST_ID_EXTRA_SEGS {
            extra_vec.push(AtomicPtr::new(core::ptr::null_mut()));
        }
        let extra = match extra_vec.into_boxed_slice().try_into() {
            Ok(arr) => arr,
            Err(_) => unreachable!("Vec had exact length FAST_ID_EXTRA_SEGS"),
        };
        Self {
            seg0: alloc_empty_seg(),
            extra,
        }
    }

    #[inline(always)]
    fn get(&self, idx: usize) -> Option<*const PreparedPlan> {
        if idx < FAST_ID_SEG_LEN {
            // SAFETY: `idx < FAST_ID_SEG_LEN`.
            let p = unsafe { self.seg0.get_unchecked(idx) }.load(Ordering::Acquire);
            return (!p.is_null()).then_some(p as *const PreparedPlan);
        }
        if idx < FAST_ID_LIMIT {
            let seg_idx = (idx >> FAST_ID_SEG_SHIFT) - 1;
            // SAFETY: `idx < FAST_ID_LIMIT` guarantees `seg_idx < FAST_ID_EXTRA_SEGS`.
            let seg = unsafe { self.extra.get_unchecked(seg_idx) }.load(Ordering::Acquire);
            if !seg.is_null() {
                // SAFETY: `seg` is a live `Box<FastIdSeg>` owned by `self` until `Drop`.
                let p = unsafe { (*seg).get_unchecked(idx & FAST_ID_SEG_MASK) }
                    .load(Ordering::Acquire);
                return (!p.is_null()).then_some(p as *const PreparedPlan);
            }
        }
        None
    }

    fn insert(&self, idx: usize, plan: *const PreparedPlan) {
        if idx < FAST_ID_SEG_LEN {
            self.seg0[idx].store(plan as *mut PreparedPlan, Ordering::Release);
            return;
        }
        if idx >= FAST_ID_LIMIT {
            return;
        }
        let seg_idx = (idx >> FAST_ID_SEG_SHIFT) - 1;
        let slot = &self.extra[seg_idx];
        let mut seg = slot.load(Ordering::Acquire);
        if seg.is_null() {
            let fresh = Box::into_raw(alloc_empty_seg());
            match slot.compare_exchange(
                core::ptr::null_mut(),
                fresh,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => seg = fresh,
                Err(existing) => {
                    // SAFETY: `fresh` was never published; drop the losing allocation.
                    unsafe { drop(Box::from_raw(fresh)) };
                    seg = existing;
                }
            }
        }
        // SAFETY: `seg` is non-null and owned by `self` until `Drop`.
        unsafe { (*seg)[idx & FAST_ID_SEG_MASK].store(plan as *mut PreparedPlan, Ordering::Release) };
    }
}

impl Drop for SegPlanTable {
    fn drop(&mut self) {
        for slot in self.extra.iter_mut() {
            let p = *slot.get_mut();
            if !p.is_null() {
                // SAFETY: each non-null slot holds a `Box<FastIdSeg>` from `Box::into_raw`.
                unsafe { drop(Box::from_raw(p)) };
            }
        }
    }
}

/// Primary-module-guarded `FnId -> *const PreparedPlan` table.
struct FastIdTable {
    primary_module: AtomicUsize,
    slots: SegPlanTable,
}

impl FastIdTable {
    fn new() -> Self {
        Self {
            primary_module: AtomicUsize::new(0),
            slots: SegPlanTable::new(),
        }
    }

    #[inline(always)]
    fn get(&self, module: ModuleHandle, fn_id: u32) -> Option<*const PreparedPlan> {
        if self.primary_module.load(Ordering::Relaxed) != module as usize {
            return None;
        }
        self.slots.get(fn_id as usize)
    }

    fn insert(&self, module: ModuleHandle, fn_id: u32, plan: *const PreparedPlan) {
        let m = module as usize;
        if m == 0 {
            return;
        }
        if self.primary_module.load(Ordering::Relaxed) == 0 {
            let _ = self
                .primary_module
                .compare_exchange(0, m, Ordering::AcqRel, Ordering::Acquire);
        }
        if self.primary_module.load(Ordering::Acquire) != m {
            return;
        }
        self.slots.insert(fn_id as usize, plan);
    }
}

/// Per-VM baseline interpreter engine instance owned behind `EngineHandle`.
pub(crate) struct BaselineEngine {
    pub(crate) services: ServiceBundle,
    fusion: crate::fusion::FusionKnobs,
    plans: RwLock<HashMap<u64, Box<PreparedPlan>>>,
    fast_ir_ids: SegPlanTable,
    fast_ids: FastIdTable,
}

unsafe impl Send for BaselineEngine {}
unsafe impl Sync for BaselineEngine {}

impl BaselineEngine {
    pub(crate) fn new(services: ServiceBundle, fusion: crate::fusion::FusionKnobs) -> Self {
        Self {
            services,
            fusion,
            plans: RwLock::new(HashMap::new()),
            fast_ir_ids: SegPlanTable::new(),
            fast_ids: FastIdTable::new(),
        }
    }

    /// Resolve or lazily build the [`PreparedPlan`] for `func`.
    ///
    /// Queries Core's cached `IrFunction` (`OnceLock::get`) and keys by its process-unique
    /// monotonic `ir_id` through a lock-free segmented table (zero TLS, zero `RwLock` on hit).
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
        if let Some(ptr) = usize::try_from(ir_id).ok().and_then(|i| self.fast_ir_ids.get(i)) {
            return Some(unsafe { &*ptr });
        }
        unsafe { self.plan_of_slow(func, ir_ptr, ir_id) }
    }

    #[cold]
    #[inline(never)]
    unsafe fn plan_of_slow(
        &self,
        func: FuncHandle,
        ir_ptr: *const IrFunction,
        ir_id: u64,
    ) -> Option<&PreparedPlan> {
        if let Ok(guard) = self.plans.read() {
            if let Some(existing) = guard.get(&ir_id) {
                let ptr = (&**existing) as *const PreparedPlan;
                if let Ok(idx) = usize::try_from(ir_id) {
                    self.fast_ir_ids.insert(idx, ptr);
                }
                return Some(unsafe { &*ptr });
            }
        }
        let ir_ref = unsafe { &*ir_ptr };
        let fused_tails = crate::fusion::plan_ir_tails_with(ir_ref, self.fusion);
        let built = Box::new(PreparedPlan {
            func,
            ir: ir_ptr,
            forward_token: ir_ref.forward_token,
            param_count: ir_ref.param_count,
            method_flags: ir_ref.method_flags,
            has_direct_field_reader: ir_ref.has_direct_field_reader,
            fused_tails,
        });
        let ptr = match self.plans.write() {
            Ok(mut guard) => {
                let entry = guard.entry(ir_id).or_insert(built);
                (&**entry) as *const PreparedPlan
            }
            Err(_) => return None,
        };
        if let Ok(idx) = usize::try_from(ir_id) {
            self.fast_ir_ids.insert(idx, ptr);
        }
        Some(unsafe { &*ptr })
    }

    /// Resolve a `FnId` token directly to a [`PreparedPlan`] using the engine's lock-free
    /// atomic table (zero TLS, zero locks, zero Core FFI on hit).
    #[inline(always)]
    pub(crate) unsafe fn plan_by_fn_id(
        &self,
        thread: ThreadHandle,
        module: ModuleHandle,
        fn_id: u32,
    ) -> Option<&PreparedPlan> {
        if let Some(ptr) = self.fast_ids.get(module, fn_id) {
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
        self.fast_ids.insert(module, fn_id, plan as *const PreparedPlan);
        Some(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_id_table_handles_inline_and_overflow_segments_and_module_guard() {
        let table = FastIdTable::new();
        let m1 = 0x1000usize as ModuleHandle;
        let m2 = 0x2000usize as ModuleHandle;
        let p0 = 0x1110usize as *const PreparedPlan;
        let p300 = 0x2220usize as *const PreparedPlan;
        let p65535 = 0x3330usize as *const PreparedPlan;

        assert_eq!(table.get(m1, 0), None);
        table.insert(m1, 0, p0);
        table.insert(m1, 300, p300);
        table.insert(m1, (FAST_ID_LIMIT - 1) as u32, p65535);
        // Out-of-range id is safely ignored.
        table.insert(m1, FAST_ID_LIMIT as u32, p0);
        // Secondary module never overwrites the primary module's slots.
        table.insert(m2, 0, p300);

        assert_eq!(table.get(m1, 0), Some(p0));
        assert_eq!(table.get(m1, 1), None);
        assert_eq!(table.get(m1, 300), Some(p300));
        assert_eq!(table.get(m1, (FAST_ID_LIMIT - 1) as u32), Some(p65535));
        assert_eq!(table.get(m1, FAST_ID_LIMIT as u32), None);
        assert_eq!(table.get(m2, 0), None);
    }
}
