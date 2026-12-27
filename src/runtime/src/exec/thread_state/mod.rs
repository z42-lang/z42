//! Execution state owned by one running context, independent of concrete engines.

mod arenas;
mod frames_async;
mod reg_slab;
mod sched;

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;

use crate::object::Value;
use arenas::FrameArenas;
use frames_async::AsyncSuspendState;
use reg_slab::RegSlabState;
use sched::TaskSchedState;

#[repr(C)]
struct JitHead {
    /// Lowest stack address a JIT function may start at: `exec::stack_guard::limit()`
    /// of the thread driving this context, stored at its bottom frame push
    /// (`push_frame` → `EngineGuards::install`), i.e. before any compiled code
    /// runs on it. `0` until then (`sp < 0` never holds: no check). Written and
    /// read by the owner thread only; atomic only to keep the context `Sync`.
    stack_limit: std::sync::atomic::AtomicUsize,
    /// `Arc::as_ptr(cctors)` — stable for the core's life, set at construction.
    cctors: *const crate::metadata::statics::CctorRegistry,
    /// `1` while an async continuation chain is stored in `ThreadExecState::async_state`;
    /// read directly by JIT-compiled `__async_suspend` / `__sync_await` fast paths.
    async_pending: AtomicU8,
    /// Opaque `EngineHandle` cached from `ActiveTier::raw_engine()` so external
    /// optimizing engine helpers (`z42-jit`) load their shared per-VM state in one
    /// Acquire load at `VmLayout::vm_optimizing_engine_offset`.
    optimizing_engine: std::sync::atomic::AtomicPtr<core::ffi::c_void>,
    /// Owner-thread contiguous virtual register slab header shared by `z42-interp` and `z42-jit`.
    reg_slab: UnsafeCell<z42_rs::engine::services::AbiRegBuffer>,
    /// The registered neutral tier header (null until installed).
    #[cfg(feature = "jit")]
    jit: std::sync::atomic::AtomicPtr<crate::exec::engine::ActiveTier>,
}

// SAFETY: `cctors` points into the `Arc<CctorRegistry>` the context's own core
// keeps alive; the registry is `Sync` and only read through the pointer.
// `reg_slab` is mutated exclusively by the owner thread.
unsafe impl Send for JitHead {}
unsafe impl Sync for JitHead {}

impl JitHead {
    fn new(
        cctors: &Arc<crate::metadata::statics::CctorRegistry>,
        engines: &super::engine::EngineRegistry,
    ) -> Self {
        let tier = engines.tier();
        JitHead {
            stack_limit: std::sync::atomic::AtomicUsize::new(0),
            cctors: Arc::as_ptr(cctors),
            async_pending: AtomicU8::new(0),
            optimizing_engine: std::sync::atomic::AtomicPtr::new(
                tier.map_or(std::ptr::null_mut(), |rt| rt.raw_engine().cast_mut()),
            ),
            reg_slab: UnsafeCell::new(z42_rs::engine::services::AbiRegBuffer::EMPTY),
            #[cfg(feature = "jit")]
            jit: std::sync::atomic::AtomicPtr::new(
                tier.map_or(std::ptr::null_mut(), |rt| rt as *const _ as *mut _),
            ),
        }
    }
}

/// Owner-thread mutable cell read by other threads only while the owner is parked
/// (GC stop-the-world pause), mirroring [`super::call::frame_stack::FrameStack`].
///
/// Zero locks and zero atomic RMWs in release builds; debug builds catch accidental
/// reentrant `&mut` aliasing on the owner thread.
struct OwnerCell<T> {
    value: UnsafeCell<T>,
    #[cfg(debug_assertions)]
    mut_borrowed: AtomicBool,
}

// SAFETY: owner thread has exclusive mutability; other threads read only through
// `scan_parked` while the owner is parked inside a GC stop-the-world pause.
unsafe impl<T: Send> Sync for OwnerCell<T> {}

impl<T> OwnerCell<T> {
    #[inline]
    fn new(value: T) -> Self {
        Self {
            value: UnsafeCell::new(value),
            #[cfg(debug_assertions)]
            mut_borrowed: AtomicBool::new(false),
        }
    }

    #[inline(always)]
    fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        #[cfg(debug_assertions)]
        debug_assert!(
            !self.mut_borrowed.load(Ordering::Relaxed),
            "reentrant shared access to OwnerCell while mutably borrowed"
        );
        // SAFETY: owner-thread access; shared borrow is scoped to `f`.
        f(unsafe { &*self.value.get() })
    }

    #[inline(always)]
    fn with_mut<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        #[cfg(debug_assertions)]
        {
            struct Reset<'a>(&'a AtomicBool);
            impl Drop for Reset<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Relaxed);
                }
            }
            let was_borrowed = self.mut_borrowed.swap(true, Ordering::Relaxed);
            debug_assert!(!was_borrowed, "reentrant mutable access to OwnerCell");
            let _reset = Reset(&self.mut_borrowed);
            // SAFETY: owner-thread access; exclusive borrow is scoped to `f`.
            return f(unsafe { &mut *self.value.get() });
        }
        #[cfg(not(debug_assertions))]
        // SAFETY: owner-thread access; exclusive borrow is scoped to `f`.
        f(unsafe { &mut *self.value.get() })
    }

    /// Read from another thread while the owner is parked inside a GC pause.
    ///
    /// # Safety
    /// Caller is the owner thread, or the owner stays parked for the duration of `f`.
    #[inline(always)]
    unsafe fn scan_parked<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        // SAFETY: caller's parked-owner contract.
        f(unsafe { &*self.value.get() })
    }
}

pub struct ThreadExecState {
    /// GC-rooted handoff across a JIT error boundary (owner-thread; scanned while parked).
    pending_exception: OwnerCell<Option<Value>>,
    /// GC-rooted LIFO values held by live [`ScopedRoot`] guards (owner-thread; scanned while parked).
    scoped_roots: OwnerCell<Vec<Value>>,
    async_state: AsyncSuspendState,
    /// Owner-thread only; other threads read only after the owner is parked.
    call_stack: super::call::frame_stack::FrameStack,
    /// Installed at the bottom push and restored after the last pop.
    engine_guards: super::call::engine_guards::EngineGuards,
    arenas: FrameArenas,
    /// Backing chunks for the per-thread contiguous virtual register slab (`jit_head.reg_slab`).
    reg_slab_state: OwnerCell<RegSlabState>,
    /// Owner-thread source; zero is reserved for a frame that has taken no id.
    next_frame_id: AtomicU32,
    sched: TaskSchedState,
    /// Active module override when invoking on a bare `VmContext::new()` with no entry module.
    active_module_override: std::sync::atomic::AtomicPtr<crate::metadata::Module>,
    jit_head: JitHead,
}

impl ThreadExecState {
    pub(crate) const STACK_LIMIT_OFFSET: usize = std::mem::offset_of!(Self, jit_head.stack_limit);
    pub(crate) const CCTORS_OFFSET: usize = std::mem::offset_of!(Self, jit_head.cctors);
    pub(crate) const ASYNC_PENDING_OFFSET: usize = std::mem::offset_of!(Self, jit_head.async_pending);
    pub(crate) const OPTIMIZING_ENGINE_OFFSET: usize = std::mem::offset_of!(Self, jit_head.optimizing_engine);
    pub(crate) const REG_SLAB_OFFSET: usize = std::mem::offset_of!(Self, jit_head.reg_slab);
    pub(crate) const FRAME_STACK_OFFSET: usize =
        std::mem::offset_of!(Self, call_stack) + super::call::frame_stack::FrameStack::HEAD_OFFSET;

    #[inline(always)]
    pub(crate) fn active_module_override(&self) -> Option<&crate::metadata::Module> {
        let ptr = self.active_module_override.load(Ordering::Relaxed);
        if ptr.is_null() {
            None
        } else {
            Some(unsafe { &*ptr })
        }
    }

    #[inline(always)]
    pub(crate) fn swap_active_module_override(
        &self,
        module: *const crate::metadata::Module,
    ) -> *mut crate::metadata::Module {
        self.active_module_override.swap(module.cast_mut(), Ordering::Relaxed)
    }

    pub(super) fn install_stack_limit(&self) {
        self.jit_head.stack_limit.store(super::stack_guard::limit(), Ordering::Relaxed);
    }

    #[cfg(all(test, feature = "jit"))]
    pub(super) fn stack_limit_for_test(&self) -> usize {
        self.jit_head.stack_limit.load(Ordering::Relaxed)
    }

    #[cfg(all(test, feature = "jit"))]
    pub(super) fn force_stack_overflow_for_test(&self) {
        self.jit_head.stack_limit.store(usize::MAX, Ordering::Relaxed);
    }

    pub(crate) fn new(cctors: &Arc<crate::metadata::statics::CctorRegistry>, engines: &super::engine::EngineRegistry) -> Self {
        Self {
            pending_exception: OwnerCell::new(None),
            scoped_roots: OwnerCell::new(Vec::new()),
            async_state: AsyncSuspendState::new(),
            call_stack: Default::default(),
            engine_guards: Default::default(),
            arenas: FrameArenas::new(),
            reg_slab_state: OwnerCell::new(RegSlabState::default()),
            next_frame_id: AtomicU32::new(1),
            sched: TaskSchedState::new(),
            active_module_override: std::sync::atomic::AtomicPtr::new(core::ptr::null_mut()),
            jit_head: JitHead::new(cctors, engines),
        }
    }
}

/// Register a frame in the running context and install its guards at the bottom frame.
pub fn push_frame(ctx: &crate::vm::VmContext, frame: crate::exec::frames::VmFrame) {
    let state = ctx.exec();
    if state.call_stack.push(frame) {
        // Bottom frame: a new activation chain on this thread. Scope this
        // context's VM / heap into the thread-locals until the stack is empty
        // again; nested frames run under them (see `engine_guards`).
        state.engine_guards.install(ctx);
    }
}

/// Borrow the active tier from the running context.
#[inline]
pub fn current_tier(ctx: &crate::vm::VmContext) -> Option<&super::engine::ActiveTier> {
    #[cfg(feature = "jit")]
    {
        let pointer = ctx.exec().jit_head.jit.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: root tiers live in `EngineRegistry` for the VM's lifetime; private
        // assembly tiers are pinned by `Arc<AssemblyPlans>` on the active call stack.
        unsafe { pointer.as_ref() }
    }
    #[cfg(not(feature = "jit"))]
    {
        ctx.core().exec().engines.tier()
    }
}

/// Cache the tier from this context's own Core after attachment or at frame entry.
#[inline]
pub fn refresh_tier(ctx: &crate::vm::VmContext) {
    use std::sync::atomic::Ordering::{Relaxed, Release};

    if ctx.exec().sched.private_assembly.load(Relaxed) != 0 {
        return;
    }
    let head = &ctx.exec().jit_head;
    if head.optimizing_engine.load(Relaxed).is_null() {
        if let Some(tier) = ctx.core().exec().engines.tier() {
            let raw = tier.raw_engine().cast_mut();
            if !raw.is_null() {
                head.optimizing_engine.store(raw, Release);
            }
            #[cfg(feature = "jit")]
            if head.jit.load(Relaxed).is_null() {
                head.jit.store(std::ptr::from_ref(tier).cast_mut(), Release);
            }
        }
    }
    #[cfg(feature = "jit")]
    {
        let slot = &head.jit;
        if slot.load(Relaxed).is_null() {
            if let Some(tier) = ctx.core().exec().engines.tier() {
                slot.store(std::ptr::from_ref(tier).cast_mut(), Release);
            }
        }
    }
}

pub(crate) struct NoSuspendGuard<'a>(&'a ThreadExecState);

impl Drop for NoSuspendGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        let cur = self.0.sched.no_suspend_depth.load(Ordering::Relaxed);
        self.0
            .sched
            .no_suspend_depth
            .store(cur.saturating_sub(1), Ordering::Relaxed);
    }
}

/// Keeps values rooted on their owner thread without acquiring the global heap lock;
/// see [`ThreadExecState::scoped_root`] and [`ThreadExecState::scoped_roots`].
#[must_use = "the values stay rooted only while the guard lives"]
pub(crate) struct ScopedRoot<'a> {
    exec: &'a ThreadExecState,
    depth: usize,
}

impl ScopedRoot<'_> {
    /// Root one value for the remaining lifetime of this guard (ignores non-heap primitives).
    #[inline]
    pub(crate) fn pin(&mut self, value: Value) {
        if value.is_heap_ref() {
            self.exec.scoped_roots.with_mut(|roots| roots.push(value));
        }
    }

    /// Root every heap reference in `values` for the remaining lifetime of this guard.
    #[inline]
    pub(crate) fn extend(&mut self, values: impl IntoIterator<Item = Value>) {
        self.exec.scoped_roots.with_mut(|roots| {
            for value in values {
                if value.is_heap_ref() {
                    roots.push(value);
                }
            }
        });
    }
}

impl Drop for ScopedRoot<'_> {
    #[inline]
    fn drop(&mut self) {
        let depth = self.depth;
        self.exec.scoped_roots.with_mut(|roots| roots.truncate(depth));
    }
}

fn is_constructor_fn_name(name: &str) -> bool {
    let Some(dot) = crate::zpkg::index::type_names::last_top_dot(name) else {
        return false;
    };
    let owner = &name[..dot];
    let member = &name[dot + 1..];
    let member_base = member.split_once('$').map_or(member, |(base, _)| base);
    let member_base = member_base
        .split_once('<')
        .map_or(member_base, |(base, _)| base);
    !member_base.is_empty() && member_base == crate::zpkg::index::type_names::simple(owner)
}


#[cfg(test)]
mod thread_state_tests;
