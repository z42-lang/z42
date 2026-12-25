//! Per-VM baseline engine state, Core domain service bundle, and lock-free plan caches.

pub(crate) mod frame;

use core::ffi::c_void;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicUsize, Ordering};
use std::sync::RwLock;

use z42_abi::component::{ComponentStatus, ServiceLocator};
use z42_rs::engine::ir::IrFunction;
use z42_rs::engine::layout::VmLayout;
use z42_rs::engine::services::{
    ArrayService, DispatchService, EngineServices, FrameService, ObjectService, StructService,
};
use z42_abi::types::{FuncHandle, ModuleHandle, ThreadHandle, VmHandle};

use crate::fusion::SuperInsn;

/// Bundle of Core's 6 stateless `'static` domain service vtables plus [`VmLayout`].
#[derive(Clone, Copy)]
pub(crate) struct ServiceBundle {
    pub(crate) frame: FrameService,
    pub(crate) object: ObjectService,
    pub(crate) array: ArrayService,
    pub(crate) structs: StructService,
    pub(crate) dispatch: DispatchService,
    pub(crate) layout: VmLayout,
}

unsafe impl Send for ServiceBundle {}
unsafe impl Sync for ServiceBundle {}

impl ServiceBundle {
    pub(crate) unsafe fn query(locator: *const ServiceLocator, vm: VmHandle) -> Option<Self> {
        let loc = unsafe { locator.as_ref()? };
        let svc = unsafe { EngineServices::query(loc, vm) }.ok()?;
        Some(Self {
            frame: svc.frame,
            object: svc.object,
            array: svc.array,
            structs: svc.structs,
            dispatch: svc.dispatch,
            layout: svc.layout,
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

    #[inline(always)]
    pub(crate) unsafe fn reg_slab(&self, thread: ThreadHandle) -> Option<frame::RegSlabAccess> {
        if thread.is_null() || self.layout.vm_reg_slab_offset < 0 {
            return None;
        }
        Some(frame::RegSlabAccess {
            slab_ptr: unsafe {
                thread
                    .cast::<u8>()
                    .offset(self.layout.vm_reg_slab_offset as isize)
                    .cast::<z42_rs::engine::services::AbiRegBuffer>()
                    .cast_mut()
            },
            thread,
            push_chunk: self.frame.push_reg_slab_chunk,
            pop_chunk: self.frame.pop_reg_slab_chunk,
        })
    }

    #[inline(always)]
    pub(crate) unsafe fn frame_stack_ptr(
        &self,
        thread: ThreadHandle,
    ) -> *mut z42_rs::engine::services::AbiFrameStack {
        if thread.is_null() || self.layout.vm_frame_stack_offset < 0 {
            return core::ptr::null_mut();
        }
        unsafe {
            thread
                .cast::<u8>()
                .offset(self.layout.vm_frame_stack_offset as isize)
                .cast::<z42_rs::engine::services::AbiFrameStack>()
                .cast_mut()
        }
    }
}

#[repr(transparent)]
struct AtomicU8Like(std::sync::atomic::AtomicU8);

/// Prepared interpreter execution plan for one Core `Function`.
///
/// Heap-pinned inside [`BaselineEngine::plans`] until the engine is destroyed;
/// raw pointers returned by [`BaselineEngine::plan_of`] remain valid for the
/// lifetime of the engine.
pub(crate) struct PreparedPlan {
    pub(crate) func: FuncHandle,
    pub(crate) ir: *const IrFunction,
    pub(crate) scalar_return: Option<Box<crate::scalar_return::ScalarReturn>>,
    pub(crate) forward_token: u32,
    pub(crate) param_count: u32,
    pub(crate) method_flags: u32,
    pub(crate) has_direct_field_reader: u8,
    pub(crate) has_special_fast: bool,
    pub(crate) max_reg: u32,
    pub(crate) stores_only: bool,
    pub(crate) append: Option<Box<crate::fusion::GuardedAppend>>,
    pub(crate) index_get: Option<Box<crate::fusion::GuardedIndexGet>>,
    /// Prepared flat bytecode program, reclaimable to null during a GC pause once
    /// the function has been JIT-compiled and has zero active interpreter frames.
    program: AtomicPtr<crate::exec::bytecode::Program>,
    pub(crate) fused_tails: Box<[Option<SuperInsn>]>,
}

// SAFETY: `ir` points into Core's immutable `Function::lowered_ir` (`OnceLock`);
// `program` is freed only during a stop-the-world GC pause when no active interpreter
// frame borrows it, or on `Drop` when the engine shuts down; `fused_tails` is immutable.
unsafe impl Send for PreparedPlan {}
unsafe impl Sync for PreparedPlan {}

impl Drop for PreparedPlan {
    fn drop(&mut self) {
        let ptr = *self.program.get_mut();
        if !ptr.is_null() {
            // SAFETY: owned by `self` from `Box::into_raw`; no borrows remain on engine drop.
            unsafe { drop(Box::from_raw(ptr)) };
        }
    }
}

impl PreparedPlan {
    #[inline(always)]
    pub(crate) unsafe fn ir(&self) -> &IrFunction {
        unsafe { &*self.ir }
    }

    #[inline(always)]
    pub(crate) fn program(&self) -> Option<&crate::exec::bytecode::Program> {
        let ptr = self.program.load(Ordering::Acquire);
        (!ptr.is_null()).then(|| unsafe { &*ptr })
    }

    /// Free the prepared bytecode [`Program`] if still present.
    ///
    /// # Safety
    /// Caller must ensure no thread currently holds a borrowed `&Program` reference
    /// into `self` (guaranteed when invoked during a GC pause with `self.func` absent
    /// from every thread's active frame stack).
    pub(crate) unsafe fn reclaim_program(&self) -> bool {
        let old = self.program.swap(core::ptr::null_mut(), Ordering::AcqRel);
        if old.is_null() {
            return false;
        }
        unsafe { drop(Box::from_raw(old)) };
        true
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
        let program_box = if self.fusion.typing_enabled && !self.fusion.no_fusion {
            crate::exec::bytecode::Program::prepare(ir_ref, &fused_tails)
        } else {
            None
        };
        let has_program = program_box.is_some();
        let program_ptr = match program_box {
            Some(p) => Box::into_raw(p),
            None => core::ptr::null_mut(),
        };
        let scalar_return = crate::scalar_return::ScalarReturn::prepare(
            ir_ref,
            self.fusion,
            &fused_tails,
        )
        .map(Box::new);
        let append = crate::fusion::guarded_append(ir_ref, self.fusion);
        let index_get = crate::fusion::guarded_index_get(ir_ref, self.fusion);
        let has_special_fast = scalar_return.is_some()
            || append.is_some()
            || index_get.is_some()
            || ir_ref.has_direct_field_reader != 0
            || ir_ref.forward_token != self.services.layout.unresolved_token;
        let built = Box::new(PreparedPlan {
            func,
            ir: ir_ptr,
            scalar_return,
            forward_token: ir_ref.forward_token,
            param_count: ir_ref.param_count,
            method_flags: ir_ref.method_flags,
            has_direct_field_reader: ir_ref.has_direct_field_reader,
            has_special_fast,
            max_reg: ir_ref.max_reg,
            stores_only: crate::fusion::receiver_stores(ir_ref, self.fusion),
            append,
            index_get,
            program: AtomicPtr::new(program_ptr),
            // When `Program` is built, fused block tails are already compiled into `BcOp`.
            // Only retain `fused_tails` for the untyped `execute_blocks` path when no `Program` exists.
            fused_tails: if !has_program && fused_tails.iter().any(Option::is_some) {
                fused_tails
            } else {
                Box::default()
            },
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

    /// Reclaim prepared bytecode [`Program`]s for the given `ir_ids`.
    ///
    /// # Safety
    /// Caller must ensure no thread currently borrows any `&Program` for the listed `ir_ids`
    /// (invoked by Core during a GC pause after confirming those functions have zero active frames).
    pub(crate) unsafe fn reclaim_plans(&self, ir_ids: &[u64]) -> usize {
        let mut reclaimed = 0usize;
        for &ir_id in ir_ids {
            let plan_ptr = usize::try_from(ir_id)
                .ok()
                .and_then(|idx| self.fast_ir_ids.get(idx))
                .or_else(|| {
                    self.plans
                        .read()
                        .ok()
                        .and_then(|g| g.get(&ir_id).map(|b| (&**b) as *const PreparedPlan))
                });
            if let Some(ptr) = plan_ptr {
                if unsafe { (*ptr).reclaim_program() } {
                    reclaimed += 1;
                }
            }
        }
        reclaimed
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
#[path = "runtime_tests.rs"]
mod tests;
