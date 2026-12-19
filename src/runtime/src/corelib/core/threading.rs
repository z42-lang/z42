//! `Std.Threading` builtins — OS-thread spawn + join.
//!
//! Architecture:
//!
//! - `__thread_spawn(action)` validates the callable, allocates a slot id from
//!   the `ResourceRegistry` in `threading::ThreadingState`, spawns an `std::thread`, and
//!   stores the `JoinHandle` in it keyed by the slot id. Returns the slot
//!   id as `Value::I64`.
//! - `__thread_wait(slot_id)` removes the handle from the registry, joins (parked),
//!   and throws `Std.Threading.ThreadException` when the worker threw / panicked or
//!   the slot is unknown.
//!
//! The spawned worker constructs `VmContext::new_with_core(Arc::clone(core))`
//! so it shares `static_fields` / `heap` / `lazy_loader` / `native_libs` with
//! the parent thread. The worker registers with the Core's thread state so
//! the GC root scanner can visit its per-thread exception and call stack.

pub(crate) struct ThreadSlot {
    handle: std::thread::JoinHandle<anyhow::Result<()>>,
    done: Arc<(parking_lot::Mutex<bool>, parking_lot::Condvar)>,
}

struct SignalDone(Arc<(parking_lot::Mutex<bool>, parking_lot::Condvar)>);

impl Drop for SignalDone {
    fn drop(&mut self) {
        *self.0 .0.lock() = true;
        self.0 .1.notify_all();
    }
}

#[derive(Default)]
pub(crate) struct ThreadingState {
    joins: Arc<JoinGraph>,
    slots: crate::corelib::resource_registry::ResourceRegistry<ThreadSlot>,
}

use std::thread::ThreadId;

#[derive(Default)]
struct JoinGraph(parking_lot::Mutex<std::collections::HashMap<ThreadId, ThreadId>>);

struct JoinEdge(Arc<JoinGraph>, ThreadId);

impl JoinGraph {
    // A blocked thread has exactly one outgoing edge. Serialize the cycle
    // check and insertion with other joiners, never with the blocking wait.
    fn begin(self: &Arc<Self>, from: ThreadId, to: ThreadId) -> Option<JoinEdge> {
        let mut edges = self.0.lock();
        let mut end = to;
        while let Some(next) = edges.get(&end) {
            end = *next;
        }
        if end == from || edges.contains_key(&from) {
            return None;
        }
        edges.insert(from, to);
        Some(JoinEdge(self.clone(), from))
    }
}

impl Drop for JoinEdge {
    fn drop(&mut self) {
        self.0.0.lock().remove(&self.1);
    }
}

pub(super) fn state(ctx: &crate::vm::VmContext) -> Result<&ThreadingState, crate::exec::builtin_abi::BuiltinError> {
    crate::corelib::resource_registry::state(ctx)
}

use crate::exec::builtin_abi::BuiltinError;
use crate::exec::outcome::ExecOutcome;
use crate::object::Value;
use crate::vm::VmContext;
use anyhow::{anyhow, bail, Result};
use std::sync::Arc;

/// `__thread_spawn(action)` — spawn an OS thread executing `action` (with optional OS thread `name`).
///
/// `action` must be a callable z42 value (`Value::FuncRef` for zero-capture
/// lambdas, `Value::Closure` for capturing lambdas).
pub(crate) fn thread_spawn(ctx: &VmContext, action: &Value) -> Result<i64, crate::exec::builtin_abi::BuiltinError> {
    thread_spawn_with_name(ctx, action, None)
}

pub(crate) fn thread_spawn_with_name(
    ctx: &VmContext,
    action: &Value,
    name: Option<&str>,
) -> Result<i64, crate::exec::builtin_abi::BuiltinError> {
    if let Some(n) = name {
        if n.contains('\0') {
            return Err(BuiltinError::Argument(
                "Thread name cannot contain null characters. (Parameter 'name')".into(),
            ));
        }
    }
    // P1-2 PR 8: the target is the value's bound `FnId` — a plain integer that crosses to
    // the worker as is (the worker shares this VM's `FuncTable`).
    let (fn_id, env) = match action {
        Value::FuncRef(id) => (*id, None),
        Value::Closure(c) => {
            let data = crate::object::closure_data_of(c);
            (data.fn_id, Some(data.env))
        }
        // The stdlib passes `object action`; anything but a delegate value is the
        // caller's argument (a user value), so a typed argument error, not an internal one.
        other => return Err(BuiltinError::Argument(format!(
            "__thread_spawn: expected callable (Action / FuncRef / Closure), got {:?}",
            other
        ))),
    };

    if ctx.core().runtime().module.is_none() {
        return Err(BuiltinError::Internal(
            "__thread_spawn: VmContext has no shared Module — \
             constructed via VmContext::new() instead of VmContext::with_module()".into()));
    }

    let core_for_thread: Arc<crate::vm::VmCore> = Arc::clone(&ctx.core());
    let id = state(ctx)?.slots.alloc_id();

    let env_root = env.map(|source| SpawnedEnvRoot::capture(ctx, source)).transpose()?;

    // runtime-audit P0-4: z42 calls recurse on the native stack and running out
    // is fatal, so worker threads get the configured size, not std's 2 MiB.
    // Captured at this VM's construction — a spawn never re-reads process config.
    let stack = ctx.core().vm_thread_stack_size;
    let done = Arc::new((parking_lot::Mutex::new(false), parking_lot::Condvar::new()));
    let done_worker = Arc::clone(&done);
    let mut builder = std::thread::Builder::new().stack_size(stack);
    if let Some(n) = name.filter(|s| !s.is_empty()) {
        builder = builder.name(n.to_string());
    }
    let handle = builder.spawn(move || -> Result<()> {
        let _signal_done = SignalDone(done_worker);
        // **测试钩子**：`Z42_SPAWN_ENV_DELAY_MS` 把上面那个窗口人为撑大，
        // 让 `gc_spawn_env_root` 这条竞态在门禁里变成确定性用例。
        //
        // 没有它抓不住：真实窗口是「几微秒的线程启动」。本机实测，撑到 5 ms 时
        // 19 200 次 spawn 才出 10 次误回收（命中率 0.05%），而一个门禁用例只 spawn 上百次
        // —— 也就是说不带钩子的回归测试**在未修复的运行时上照样全绿**（验证过），
        // 那种测试没有价值。撑到 60 ms 就每次必红。
        // 每次 spawn 读一次 `var`，而这条路径本来就要建一个 OS 线程，代价可忽略。
        if let Some(ms) = std::env::var("Z42_SPAWN_ENV_DELAY_MS")
            .ok().and_then(|v| v.parse::<u64>().ok())
        {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
            let thread_ctx = VmContext::new_with_core(core_for_thread);
            let env = env_root.as_ref().map(SpawnedEnvRoot::read).transpose()?;
            run_spawned_action(&thread_ctx, fn_id, env)
        }));
        match unwind {
            Ok(r)    => r,
            Err(_)   => Err(anyhow!("thread panicked (Rust panic; not user throw)")),
        }
    }).map_err(|e| BuiltinError::Exception {
        class: "Std.Threading.ThreadException",
        message: format!("__thread_spawn: cannot create thread: {e}"),
    })?;

    state(ctx)?.slots.insert(id, ThreadSlot { handle, done });
    Ok(id as i64)
}

pub(super) use crate::exec::task_sched::blocking_pool::SpawnedEnvRoot;

/// The blocking thread builtins (builtin ABI v2): their waits run with the context
/// parked, so a collection another thread starts meanwhile does not wait for them.
#[z42_macros::builtins]
pub(crate) mod typed {
    use crate::exec::builtin_abi::{Blocking, BuiltinError};
    use crate::vm::VmContext;

    /// `__thread_sleep(millis)` — block the current thread. Negative values saturate to
    /// 0 (BCL `Thread.Sleep`). The whole body runs parked (`blocking`): a sleeping thread
    /// cannot hold up a collection for the length of its sleep (`Thread.Sleep(60000)`
    /// would otherwise stall every other thread's GC for a minute).
    #[builtin(name = "__thread_sleep", blocking)]
    pub(crate) fn thread_sleep(millis: i64) {
        std::thread::sleep(std::time::Duration::from_millis(millis.max(0) as u64));
    }

    /// `__thread_spawn(action)` — OS 线程执行 `action`,返回句柄槽号。线程创建失败 →
    /// `Std.Threading.ThreadException`(与 `__thread_wait` 的失败同类);非 callable 实参 →
    /// `ArgumentException`。spawn 本身不等(worker 跑在别的线程上,不占调用线程)。
    #[builtin(name = "__thread_spawn")]
    pub(crate) fn thread_spawn(ctx: &VmContext, action: &crate::object::Value) -> Result<i64, BuiltinError> {
        super::thread_spawn(ctx, action)
    }

    /// `__thread_spawn_named(action, name)` — spawn an OS thread with an optional OS thread name.
    #[builtin(name = "__thread_spawn_named")]
    pub(crate) fn thread_spawn_named(
        ctx: &VmContext,
        action: &crate::object::Value,
        name: &crate::object::Value,
    ) -> Result<i64, BuiltinError> {
        let name_opt = match name {
            crate::object::Value::Null => None,
            crate::object::Value::Str(s) => Some(s.as_str()),
            _ => {
                return Err(BuiltinError::Argument(
                    "__thread_spawn_named: expected string or null for 'name'".into(),
                ));
            }
        };
        super::thread_spawn_with_name(ctx, action, name_opt)
    }

    /// `__thread_wait(slot)` — `Thread.Join()`: wait for a spawned thread (parked).
    /// The outcome throws instead of coming back as an array: the
    /// worker threw or panicked, or the thread was already joined →
    /// `Std.Threading.ThreadException` (its message as before). .NET's `Join()` has no
    /// failure of its own (an unhandled worker exception ends the process there), so the
    /// z42 class stays; there is no timed join, hence no `TimeoutException`.
    #[builtin(name = "__thread_wait")]
    pub(crate) fn thread_wait(ctx: &VmContext, slot: i64) -> Result<Blocking<()>, BuiltinError> {
        let fail = |message: String| BuiltinError::Exception {
            class: "Std.Threading.ThreadException", message,
        };
        let state = super::state(ctx)?;
        let (entry, edge) = state.slots.try_take_with(
            slot as u64,
            || fail("thread already joined".into()),
            |entry| {
                let target = entry.handle.thread().id();
                let caller = std::thread::current().id();
                if target == caller {
                    return Err(fail("cannot join the current thread".into()));
                }
                state
                    .joins
                    .begin(caller, target)
                    .ok_or_else(|| fail("thread join would create a cycle".into()))
            },
        )?;
        Ok(Blocking::new(move || {
            let _edge = edge;
            match entry.handle.join() {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(fail(format!("{e}"))),
                Err(_) => Err(fail("thread panicked".into())),
            }
        }))
    }

    /// `__thread_wait_timeout(slot, timeout_ms)` — `Thread.Join(long timeoutMs)`:
    /// wait parked up to `timeout_ms` milliseconds. Returns `true` (consuming the handle
    /// and rethrowing any worker failure) if finished, or `false` (leaving the handle
    /// joinable) on timeout.
    #[builtin(name = "__thread_wait_timeout")]
    pub(crate) fn thread_wait_timeout(
        ctx: &VmContext,
        slot: i64,
        timeout_ms: i64,
    ) -> Result<crate::exec::builtin_abi::Then<bool>, BuiltinError> {
        if timeout_ms < 0 {
            return Err(BuiltinError::ArgumentOutOfRange(
                "timeoutMs must be non-negative".into(),
            ));
        }
        let fail = |message: String| BuiltinError::Exception {
            class: "Std.Threading.ThreadException",
            message,
        };
        let state = super::state(ctx)?;
        let key = slot as u64;
        let (done, edge) = state
            .slots
            .with(key, |entry| {
                let target = entry.handle.thread().id();
                let caller = std::thread::current().id();
                if target == caller {
                    return Err(fail("cannot join the current thread".into()));
                }
                let edge = state
                    .joins
                    .begin(caller, target)
                    .ok_or_else(|| fail("thread join would create a cycle".into()))?;
                Ok((std::sync::Arc::clone(&entry.done), edge))
            })
            .ok_or_else(|| fail("thread already joined".into()))??;
        let wait_dur = std::time::Duration::from_millis(timeout_ms as u64);
        Ok(Blocking::new(move || {
            let _edge = edge;
            let deadline = std::time::Instant::now() + wait_dur;
            let mut finished = done.0.lock();
            while !*finished {
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Ok(false);
                }
                if done.1.wait_for(&mut finished, deadline - now).timed_out() && !*finished {
                    return Ok(false);
                }
            }
            Ok(true)
        })
        .then(move |ctx, finished| {
            if !finished {
                return Ok(false);
            }
            let state = super::state(ctx)?;
            let entry = state
                .slots
                .take(key)
                .ok_or_else(|| fail("thread already joined".into()))?;
            match entry.handle.join() {
                Ok(Ok(())) => Ok(true),
                Ok(Err(e)) => Err(fail(format!("{e}"))),
                Err(_) => Err(fail("thread panicked".into())),
            }
        }))
    }

    /// `__thread_processor_count()` — number of logical CPU cores available (at least 1).
    #[builtin(name = "__thread_processor_count")]
    pub(crate) fn thread_processor_count() -> i64 {
        #[cfg(target_arch = "wasm32")]
        {
            1
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::thread::available_parallelism()
                .map(|n| n.get() as i64)
                .unwrap_or(1)
                .max(1)
        }
    }

    /// `__thread_current_id()` — process-local monotonically increasing OS thread ID (1-based).
    #[builtin(name = "__thread_current_id")]
    pub(crate) fn thread_current_id() -> i64 {
        use std::sync::atomic::{AtomicI64, Ordering};
        static NEXT_ID: AtomicI64 = AtomicI64::new(1);
        thread_local! {
            static CURRENT_ID: i64 = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        }
        CURRENT_ID.with(|id| *id)
    }

    /// `__thread_current_name()` — current OS thread name, or `null` if unnamed.
    #[builtin(name = "__thread_current_name")]
    pub(crate) fn thread_current_name(ctx: &VmContext) -> crate::object::Value {
        match std::thread::current().name() {
            Some(name) => crate::object::Value::Str(ctx.heap().alloc_str(name)),
            None => crate::object::Value::Null,
        }
    }

    /// `__thread_tls_key()` — recyclable `(epoch << 31) | slot` key (`> 0`) for `ThreadLocal<T>`.
    #[builtin(name = "__thread_tls_key")]
    pub(crate) fn thread_tls_key() -> i64 {
        super::current_tls_slot_key()
    }

    /// `__thread_tls_is_alive(key)` — true iff the OS thread owning `key` is still alive.
    #[builtin(name = "__thread_tls_is_alive")]
    pub(crate) fn thread_tls_is_alive(key: i64) -> bool {
        super::is_tls_slot_key_alive(key)
    }

    /// `__thread_track(handle, slot)` — register a GC finalizer so dropping a `Thread`
    /// object without calling `Join()` detaches the OS thread and removes its registry slot.
    #[builtin(name = "__thread_track")]
    pub(crate) fn thread_track(ctx: &VmContext, handle: &crate::object::Value, slot: i64) {
        if slot <= 0 {
            return;
        }
        let key = slot as u64;
        let core = std::sync::Arc::downgrade(ctx.core());
        ctx.heap().register_finalizer(handle, std::sync::Arc::new(move || {
            if let Some(core) = core.upgrade() {
                if let Some(st) = core.ext_state().get::<super::ThreadingState>() {
                    let _ = st.slots.take(key);
                }
            }
        }));
    }

    /// Fast-path synchronous pass-through for `await <async_call>` when the callee
    /// completes without suspending.
    #[builtin(name = "__async_suspend")]
    pub(crate) fn async_suspend(value: &crate::object::Value) -> crate::object::Value {
        value.clone()
    }

    /// Await a `Std.Threading.Task` handle: returns its result immediately on the fast path
    /// when already settled, or parks the current continuation on a `WaitSlot`.
    #[builtin(name = "__await_task")]
    pub(crate) fn await_task(
        ctx: &VmContext,
        task: &crate::object::Value,
    ) -> std::result::Result<crate::object::Value, BuiltinError> {
        #[cfg(feature = "interp")]
        {
            let module_arc = ctx
                .core()
                .runtime()
                .module
                .as_ref()
                .ok_or_else(|| BuiltinError::Internal("__await_task: VmCore.module is None".into()))?
                .clone();
            let rt = &ctx.core().exec().task_runtime;
            rt.await_task(ctx, module_arc.as_ref(), task)
        }
        #[cfg(not(feature = "interp"))]
        {
            let _ = (ctx, task);
            Err(BuiltinError::Internal(
                "__await_task: async suspension requires baseline engine support".into(),
            ))
        }
    }

    /// Synchronous bridge (`sync <async_call>`): returns `%raw` directly on the
    /// synchronous fast path, or drives the pending `Continuation` chain via
    /// `block_on_continuation` when the callee suspended.
    #[builtin(name = "__sync_await", reenters)]
    pub(crate) fn sync_await(
        ctx: &VmContext,
        value: &crate::object::Value,
    ) -> std::result::Result<crate::object::Value, BuiltinError> {
        if ctx.exec().has_async_cont() {
            #[cfg(feature = "interp")]
            {
                let module_arc = ctx
                    .core()
                    .runtime()
                    .module
                    .as_ref()
                    .ok_or_else(|| BuiltinError::Internal("__sync_await: VmCore.module is None".into()))?
                    .clone();
                let outcome = crate::exec::async_cont::block_on_continuation(ctx, module_arc.as_ref())
                    .map_err(|e| BuiltinError::Internal(e.to_string()))?;
                return crate::exec::async_cont::deliver_sync_await_result(ctx, value, outcome);
            }
            #[cfg(not(feature = "interp"))]
            {
                return Err(BuiltinError::Internal(
                    "__sync_await: async continuation resumption requires baseline engine support".into(),
                ));
            }
        }
        Ok(value.clone())
    }

    /// Internal runtime suspend primitive that pushes a leaf yield sentinel continuation,
    /// forcing enclosing `await` frames to capture onto the heap and `sync` / entry
    /// bridges to resume them via `O(1)` continuation resumption.
    #[builtin(name = "__async_yield")]
    pub(crate) fn async_yield(ctx: &VmContext) -> std::result::Result<(), BuiltinError> {
        #[cfg(feature = "interp")]
        {
            crate::exec::async_cont::push_yield_sentinel(ctx)
                .map_err(|e| BuiltinError::Internal(e.to_string()))
        }
        #[cfg(not(feature = "interp"))]
        {
            let _ = ctx;
            Err(BuiltinError::Internal(
                "__async_yield: async suspension requires baseline engine support".into(),
            ))
        }
    }

    /// Synchronous bridge (`sync <task_handle>` / `Task.BlockOn(task)`): drives the task
    /// scheduler until `task` reaches a terminal state and unwraps its result or rethrows.
    #[builtin(name = "__sync_task", reenters)]
    pub(crate) fn sync_task(
        ctx: &VmContext,
        task: &crate::object::Value,
    ) -> std::result::Result<crate::object::Value, BuiltinError> {
        #[cfg(feature = "interp")]
        {
            let module_arc = ctx
                .core()
                .runtime()
                .module
                .as_ref()
                .ok_or_else(|| BuiltinError::Internal("__sync_task: VmCore.module is None".into()))?
                .clone();
            ctx.core()
                .exec()
                .task_runtime
                .sync_task(ctx, module_arc.as_ref(), task)
        }
        #[cfg(not(feature = "interp"))]
        {
            let _ = (ctx, task);
            Err(BuiltinError::Internal(
                "__sync_task: async task driving requires baseline engine support".into(),
            ))
        }
    }

    /// Enter cancellation shield for `using` async disposal; returns previous shield state.
    #[builtin(name = "__cancel_shield_enter")]
    pub(crate) fn cancel_shield_enter(ctx: &VmContext) -> bool {
        ctx.exec().enter_cancel_shield()
    }

    /// Restore cancellation shield state upon leaving `using` async disposal.
    #[builtin(name = "__cancel_shield_exit")]
    pub(crate) fn cancel_shield_exit(ctx: &VmContext, prev: bool) {
        ctx.exec().exit_cancel_shield(prev);
    }

}

// ── internal helpers ─────────────────────────────────────────────────────────

fn run_spawned_action(
    thread_ctx: &VmContext,
    fn_id:      crate::object::tokens::FnId,
    environment: Option<Value>,
) -> Result<()> {
    let module_arc = thread_ctx.core().runtime().module.as_ref()
        .ok_or_else(|| anyhow!("__thread_spawn worker: VmCore.module is None"))?
        .clone();
    let module = module_arc.as_ref();

    let target = thread_ctx.core().runtime().callable_fn(fn_id).ok_or_else(|| anyhow!(
        "spawned action: function id {} is not registered in this VM", fn_id.0
    ))?;
    let outcome = crate::exec::outcome::invoke_blocking(thread_ctx, module, || {
        crate::exec::invoke(thread_ctx, module, target, environment.as_slice())
    })?;

    match outcome {
        ExecOutcome::Returned(_) => Ok(()),
        ExecOutcome::Suspended => bail!("spawned action remained suspended"),
        ExecOutcome::Thrown(val) => {
            // Prefer the Exception.Message field so the user-visible error
            // text matches what `throw new ...Exception("msg")` set. Fall
            // back to value_to_str for non-Exception thrown values (rare —
            // z42 type-checker normally requires Exception subclasses).
            let msg = crate::exec::exception::read_message(&val, thread_ctx, module)
                .unwrap_or_else(|| crate::corelib::core::convert::value_to_str(&val));
            bail!("{msg}")
        }
    }
}

struct TlsSlotTable {
    free_slots: Vec<u32>,
    live_keys: Vec<i64>,
    next_epoch: u32,
}

impl TlsSlotTable {
    const fn new() -> Self {
        Self {
            free_slots: Vec::new(),
            live_keys: Vec::new(),
            next_epoch: 1,
        }
    }

    fn acquire(&mut self) -> (u32, i64) {
        let slot = match self.free_slots.pop() {
            Some(s) => s,
            None => {
                let s = self.live_keys.len() as u32;
                self.live_keys.push(0);
                s
            }
        };
        let epoch = self.next_epoch;
        self.next_epoch = if epoch >= 0x7FFF_FFFE { 1 } else { epoch + 1 };
        let key = ((epoch as i64) << 31) | ((slot & 0x7FFF_FFFF) as i64);
        if let Some(cell) = self.live_keys.get_mut(slot as usize) {
            *cell = key;
        }
        (slot, key)
    }

    fn release(&mut self, slot: u32, key: i64) {
        if let Some(cell) = self.live_keys.get_mut(slot as usize) {
            if *cell == key {
                *cell = 0;
                self.free_slots.push(slot);
            }
        }
    }

    fn is_alive(&self, key: i64) -> bool {
        if key <= 0 {
            return false;
        }
        let slot = (key & 0x7FFF_FFFF) as usize;
        self.live_keys.get(slot).copied() == Some(key)
    }
}

static TLS_SLOT_TABLE: parking_lot::Mutex<TlsSlotTable> =
    parking_lot::Mutex::new(TlsSlotTable::new());

struct TlsSlotGuard {
    slot: u32,
    key: i64,
}

impl Drop for TlsSlotGuard {
    fn drop(&mut self) {
        TLS_SLOT_TABLE.lock().release(self.slot, self.key);
    }
}

#[inline]
fn current_tls_slot_key() -> i64 {
    thread_local! {
        static GUARD: TlsSlotGuard = {
            let (slot, key) = TLS_SLOT_TABLE.lock().acquire();
            TlsSlotGuard { slot, key }
        };
    }
    GUARD.with(|g| g.key)
}

#[inline]
fn is_tls_slot_key_alive(key: i64) -> bool {
    TLS_SLOT_TABLE.lock().is_alive(key)
}

#[cfg(test)]
#[path = "threading_tests.rs"]
mod threading_tests;
