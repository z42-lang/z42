//! `Monitor` —— z42 同步原语唯一的原生底座（store-sync-values-in-heap）。
//!
//! **不变量：原生层不持有任何 GC 值。** `Std.Threading.Mutex<T>` / `RwLock<T>` / `Channel<T>`
//! 用 z42 写在 Monitor 之上，它们的值 / 队列缓冲区是 z42 对象的普通字段——GC 按对象图追踪、
//! 按常规写屏障记录、随拥有者回收。Monitor 本身只记「谁持有 + 有几个线程在等」。
//!
//! 取代的旧实现（`sync.rs`）把 `Value` 存进 Rust 侧的 mpsc 队列 / parking_lot 锁，GC 根扫描器看不见
//! ⇒ 值只被原语持有时一次回收就被收掉。`sync.rs` 在阶段 1 作为种子例外保留（见其模块头）。
//!
//! # 语义
//!
//! - `enter`：阻塞直到持有；**同线程重入抛 `Std.Threading.LockRecursionException`**（不是死锁）。
//! - `try_enter`：不阻塞；被任何线程（含本线程）持有时返回 false。
//! - `exit`：释放；非持有者调用抛 `Std.Threading.SynchronizationLockException`（.NET `Monitor.Exit` 同款）。
//! - `wait`：原子地释放 → 等一次 `exit` 的信号 → 重新持有。**允许伪唤醒**，调用方必须
//!   `while (!条件) Wait()`。非持有者抛 `SynchronizationLockException`。
//!
//! builtin 是 ABI v2 的类型化函数（`typed` 模块）：失败从 Rust 抛上述类，句柄不是 Monitor →
//! `ArgumentException` / `ArgumentNullException`。
//!
//! # 两个条件变量
//!
//! `entry_cv` 挂「等进入」的线程，`signal_cv` 挂「在 `wait` 里等信号」的线程。`exit` 唤醒一个进入者
//! 并广播所有等信号者；`wait` 释放持有时**只唤醒进入者**。若共用一个条件变量，两个同时在 `wait` 的
//! 线程（如两个消费者等同一个空队列）会在各自释放持有时互相唤醒 → 醒来条件不满足再 `wait` → 再唤醒
//! 对方……无限空转烧 CPU。
//!
//! # 阻塞、safepoint 与内部锁的顺序（design D4）
//!
//! 1. 阻塞必须在 park 之内，否则另一线程发起 GC 时等不到本线程 → 死锁。结构上保证：阻塞的部分是
//!    builtin 返回的 [`Blocking::new`] 闭包（`Send + 'static`，只握 `Arc<Monitor>` 与 `ThreadId`），
//!    ABI 在 park 状态下运行它，碰不到堆、也就不可能分配。
//! 2. **离开 park 之前必须先释放内部 `state` 锁。** park 的退出可能要等 STW 结束；若此时还攥着
//!    `state`，另一个正在 `exit` 里抢 `state` 的线程（它既不在 safepoint 也没 park）就会让
//!    GC 等它、它等我、我等 GC。闭包返回时 `state` 的 guard 已 drop，park 在闭包返回之后才结束。
//! 3. 阻塞前先把 `Arc<Monitor>` 从句柄对象里克隆出来交给 park 闭包——阻塞期间 park 的线程
//!    不得再碰堆（collector 可能正在处理这个对象），手里只留原生的 `Arc`。不阻塞的路径只借用
//!    （[`monitor_ref`]），不克隆。
//!
//! 快路径（无争用）不 park：park 的进出要拿全局 phase 锁并 `notify_all`，不能每次加锁都付。
//! `state` 只在 O(1) 临界区里被持有，短暂等它不需要 park。

use std::sync::Arc;
use std::time::Duration;

use crate::exec::builtin_abi::{Blocking, BuiltinError};
#[cfg(test)]
use crate::exec::builtin_abi::IntoRet;
use crate::object::{tokens::TypeId, ExecOwner, NativeData, TypeDesc};
use crate::object::Value;
use crate::vm::VmContext;

pub(crate) use crate::object::Monitor;

// ── 争用探针（add-concurrency-probes，script-profiling P1b）─────────────────────

/// 每个 z42 用户锁都建在 `Monitor` 上；这里给已确认争用的 `enter` 慢路径计时。
/// `profile-contention` 下计一次争用并计时「自旋 + park 等待」整段（`begin` 在自旋前、`end` 在
/// 拿到锁后——可能在 park 闭包里，所以只握 `Arc<VmCore>`、`Send + 'static`）；默认构建是零大小
/// 类型，两个调用都内联成空。
struct ContentionProbe {
    #[cfg(feature = "profile-contention")]
    core: Arc<crate::vm::VmCore>,
    #[cfg(feature = "profile-contention")]
    t0: std::time::Instant,
}

impl ContentionProbe {
    #[cfg(feature = "profile-contention")]
    fn begin(ctx: &VmContext) -> Self {
        ctx.core().diagnostics().lock_contentions.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ContentionProbe { core: Arc::clone(ctx.core()), t0: std::time::Instant::now() }
    }

    #[cfg(not(feature = "profile-contention"))]
    #[inline(always)]
    fn begin(_ctx: &VmContext) -> Self {
        ContentionProbe {}
    }

    #[cfg(feature = "profile-contention")]
    fn end(&self) {
        self.core.diagnostics().lock_wait_us.fetch_add(
            self.t0.elapsed().as_micros() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    #[cfg(not(feature = "profile-contention"))]
    #[inline(always)]
    fn end(&self) {}
}

// ── builtins（ABI v2）────────────────────────────────────────────────────────

/// 从句柄对象里克隆出 `Arc<Monitor>`（D4 第 3 条：阻塞时只持有原生句柄）。内部 `Monitor` 以 object
/// 传递句柄，仍需检查类型：null → `ArgumentNullException`，别的对象 → `ArgumentException`。
#[cfg(test)]
pub(crate) fn monitor_arg(h: &Value) -> Result<Arc<Monitor>, BuiltinError> {
    monitor_ref(h).map(Arc::clone)
}

/// 句柄里的 `Arc<Monitor>`，借用而不克隆：不阻塞的路径（`exit` / `try_enter` / `enter` 的快路径）
/// 用它，省掉一对跨线程争用同一缓存行的引用计数原子操作；要阻塞时 [`Monitor::begin_enter`] /
/// [`Monitor::begin_wait`] 自己克隆一份交给 park 闭包（D4 第 3 条）。
#[inline]
pub(crate) fn monitor_ref(h: &Value) -> Result<&Arc<Monitor>, BuiltinError> {
    if let Value::Object(rc) = h {
        if let NativeData::Monitor(m) = rc.borrow().native() {
            return Ok(m);
        }
    }
    Err(not_a_monitor(h))
}

#[cold]
#[inline(never)]
fn not_a_monitor(h: &Value) -> BuiltinError {
    match h {
        Value::Null => BuiltinError::ArgumentNull("Value cannot be null. (Parameter 'monitor')".into()),
        _ => BuiltinError::Argument("The object is not a monitor handle (Monitor.New). (Parameter 'monitor')".into()),
    }
}

// ── 阻塞适配：争用上报、GC park 与所有权转换的托管异常 ──────────────────────────

/// `enter` 慢路径 park 之前的自旋轮数：前 `SPIN_BUSY_ROUNDS` 轮忙等，其余轮 `yield_now`。
const SPIN_ROUNDS: u32 = 40;
const SPIN_BUSY_ROUNDS: u32 = 32;

fn me() -> ExecOwner {
    ExecOwner::OsThread(std::thread::current().id())
}

#[inline]
fn owner_of(ctx: &VmContext) -> ExecOwner {
    let tid = ctx.exec().current_task_id();
    if tid != 0 {
        ExecOwner::Task(tid)
    } else {
        let rid = ctx.exec().current_root_owner_id();
        if rid != 0 {
            ExecOwner::Task(rid)
        } else {
            me()
        }
    }
}

/// 非持有者 `Exit` / `Wait`：.NET `Monitor.Exit` / `Wait` 的异常与原文。
#[cold]
#[inline(never)]
fn not_held() -> BuiltinError {
    BuiltinError::Exception {
        class: "Std.Threading.SynchronizationLockException",
        message: "Object synchronization method was called from an unsynchronized block of code.".into(),
    }
}

/// 同线程再次 `Enter`：.NET 不可重入锁（`ReaderWriterLockSlim` 的 NoRecursion 策略）的异常。
#[cold]
#[inline(never)]
fn recursion() -> BuiltinError {
    BuiltinError::Exception {
        class: "Std.Threading.LockRecursionException",
        message: "Recursive lock acquisition is not allowed: the calling thread already holds this lock.".into(),
    }
}

impl Monitor {
    /// `enter` 的不阻塞部分：重入检查、无争用快路径、短暂自旋，都在 unpark 状态下做；
    /// 仍拿不到时返回 park 运行的等待（[`Blocking::new`]，闭包只握 `Arc<Monitor>`）。
    pub(crate) fn begin_enter(self: &Arc<Self>, ctx: &VmContext) -> Result<Blocking<()>, BuiltinError> {
        use crate::object::Acquired;
        let me = owner_of(ctx);
        match self.acquire(me) {
            Acquired::Taken => return Ok(Blocking::ready(())),
            Acquired::HeldByCaller => return Err(recursion()),
            Acquired::HeldByAnother => {}
        }
        let probe = ContentionProbe::begin(ctx);
        // 先短暂自旋再 park：Monitor 保护的都是 O(1) 的 z42 片段，持有者通常转眼就释放；
        // 而 park 一次要拿全局 phase 锁 + notify_all、被唤醒还要走条件变量。实测跨线程
        // 有界 Channel（生产者 / 消费者高频争用）不自旋时比旧 mpsc 实现慢 2.15 倍。
        // 自旋上限很小（几十次 spin_loop + 几次 yield），持有者真在长 body 里时很快就转去 park。
        for i in 0..SPIN_ROUNDS {
            if i < SPIN_BUSY_ROUNDS {
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
            if self.acquire(me) == Acquired::Taken {
                probe.end();
                return Ok(Blocking::ready(()));
            }
        }
        let m = Arc::clone(self);
        Ok(Blocking::new(move || {
            m.park_until_held(me);
            probe.end();
            Ok(())
        }))
    }

    /// Single-call adaptive acquire: uncontended fast-path returns `true` immediately;
    /// contended on an OS thread or inside a non-suspendable boundary spins and parks (`true`);
    /// contended inside a suspendable async task returns `false` so z42 suspends via `EnterAsync`.
    pub(crate) fn begin_enter_or_park_if_nonsuspend(
        self: &Arc<Self>,
        ctx: &VmContext,
    ) -> Result<Blocking<bool>, BuiltinError> {
        use crate::object::Acquired;
        let me = owner_of(ctx);
        match self.acquire(me) {
            Acquired::Taken => return Ok(Blocking::ready(true)),
            Acquired::HeldByCaller => return Err(recursion()),
            Acquired::HeldByAnother => {}
        }
        if ctx.exec().can_suspend_as_task() {
            return Ok(Blocking::ready(false));
        }
        let probe = ContentionProbe::begin(ctx);
        for i in 0..SPIN_ROUNDS {
            if i < SPIN_BUSY_ROUNDS {
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
            if self.acquire(me) == Acquired::Taken {
                probe.end();
                return Ok(Blocking::ready(true));
            }
        }
        let m = Arc::clone(self);
        Ok(Blocking::new(move || {
            m.park_until_held(me);
            probe.end();
            Ok(true)
        }))
    }

    /// 阻塞直到持有（同线程重入 → `LockRecursionException`）。Rust 侧直接用（测试）；
    /// builtin 走 [`Monitor::begin_enter`]。
    #[cfg(test)]
    pub(crate) fn enter(self: &Arc<Self>, ctx: &VmContext) -> Result<(), BuiltinError> {
        self.begin_enter(ctx)?.into_ret(ctx).map(|_| ()).map_err(|e| *e)
    }

    #[cfg(test)]
    pub(crate) fn exit(&self) -> Result<(), BuiltinError> {
        self.release(me()).then_some(()).ok_or_else(not_held)
    }

    pub(crate) fn exit_ctx(&self, ctx: &VmContext) -> Result<(), BuiltinError> {
        self.release(owner_of(ctx)).then_some(()).ok_or_else(not_held)
    }

    /// `wait` 整段 park 运行：持有检查、释放 → 等信号 → 重新持有，一次拿内部锁（与先在
    /// unpark 状态下单独查一次持有相比，争用的 Channel 少一次内部锁往返）。非持有者的错误
    /// 是纯 Rust 数据，在 park 中构造无妨。
    #[cfg(test)]
    pub(crate) fn begin_wait(self: &Arc<Self>) -> Result<Blocking<()>, BuiltinError> {
        let m = Arc::clone(self);
        let owner = me();
        Ok(Blocking::new(move || m.release_wait_reacquire(owner, None).map(|_| ()).map_err(|()| not_held())))
    }

    pub(crate) fn begin_wait_ctx(self: &Arc<Self>, ctx: &VmContext) -> Result<Blocking<()>, BuiltinError> {
        let m = Arc::clone(self);
        let owner = owner_of(ctx);
        Ok(Blocking::new(move || m.release_wait_reacquire(owner, None).map(|_| ()).map_err(|()| not_held())))
    }

    /// Timed signal wait; reacquiring ownership remains unbounded.
    #[cfg(test)]
    pub(crate) fn begin_wait_for(self: &Arc<Self>, timeout_ms: i64) -> Result<Blocking<bool>, BuiltinError> {
        self.begin_wait_for_owner(me(), timeout_ms)
    }

    pub(crate) fn begin_wait_for_ctx(self: &Arc<Self>, ctx: &VmContext, timeout_ms: i64) -> Result<Blocking<bool>, BuiltinError> {
        self.begin_wait_for_owner(owner_of(ctx), timeout_ms)
    }

    fn begin_wait_for_owner(self: &Arc<Self>, owner: ExecOwner, timeout_ms: i64) -> Result<Blocking<bool>, BuiltinError> {
        if timeout_ms < 0 {
            return Err(BuiltinError::ArgumentOutOfRange("timeoutMs must be non-negative".into()));
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = owner;
            Err(BuiltinError::NotSupported("timed monitor waits require thread support".into()))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let m = Arc::clone(self);
            let timeout = Duration::from_millis(timeout_ms as u64);
            Ok(Blocking::new(move || m.release_wait_reacquire(owner, Some(timeout)).map_err(|()| not_held())))
        }
    }

    #[cfg(test)]
    pub(crate) fn wait(self: &Arc<Self>, ctx: &VmContext) -> Result<(), BuiltinError> {
        self.begin_wait()?.into_ret(ctx).map(|_| ()).map_err(|e| *e)
    }
}

fn wait_condition(ctx: &VmContext, monitor: &Value, sender: bool, timeout_ms: i64) -> Result<bool, BuiltinError> {
    #[cfg(feature = "interp")]
    {
        let m = monitor_ref(monitor)?;
        let module = ctx
            .core()
            .runtime()
            .module
            .as_ref()
            .cloned()
            .ok_or_else(|| BuiltinError::Internal("Monitor: VmCore.module is None".into()))?;
        ctx.core()
            .exec()
            .task_runtime
            .monitor_release_and_wait(ctx, &module, m, owner_of(ctx), sender, timeout_ms)
    }
    #[cfg(not(feature = "interp"))]
    {
        let _ = (ctx, monitor, sender, timeout_ms);
        Err(BuiltinError::NotSupported("async monitor wait requires interp/task runtime".into()))
    }
}

#[z42_rs::builtins]
pub(crate) mod typed {
    use super::{monitor_handle_type_desc, monitor_ref, Monitor};
    use crate::exec::builtin_abi::{Blocking, BuiltinError};
    use crate::object::NativeData;
    use crate::object::Value;
    use crate::vm::VmContext;
    use std::sync::Arc;

    /// `Monitor.New() -> object` —— 不透明句柄，原生状态在 `NativeData::Monitor`。
    #[builtin(name = "__monitor_new")]
    pub(crate) fn monitor_new(ctx: &VmContext) -> Value {
        ctx.heap().alloc_object(monitor_handle_type_desc(), Vec::new(), NativeData::Monitor(Arc::new(Monitor::new())))
    }

    /// 争用时 park 等（`Monitor::begin_enter`）；同线程重入 → `LockRecursionException`。
    #[builtin(name = "__monitor_enter")]
    pub(crate) fn monitor_enter(ctx: &VmContext, monitor: &Value) -> Result<Blocking<()>, BuiltinError> {
        monitor_ref(monitor)?.begin_enter(ctx)
    }

    #[builtin(name = "__monitor_try_enter")]
    pub(crate) fn monitor_try_enter(ctx: &VmContext, monitor: &Value) -> Result<bool, BuiltinError> {
        Ok(monitor_ref(monitor)?.try_enter_owner(super::owner_of(ctx)))
    }

    /// 非持有者 → `SynchronizationLockException`。
    #[builtin(name = "__monitor_exit")]
    pub(crate) fn monitor_exit(ctx: &VmContext, monitor: &Value) -> Result<(), BuiltinError> {
        monitor_ref(monitor)?.exit_ctx(ctx)
    }

    /// 释放锁并最多唤醒一个条件等待者（同时通知 Selector 纪元观察者）。
    #[builtin(name = "__monitor_exit_one")]
    pub(crate) fn monitor_exit_one(ctx: &VmContext, monitor: &Value) -> Result<(), BuiltinError> {
        monitor_ref(monitor)?
            .release_one(super::owner_of(ctx))
            .then_some(())
            .ok_or_else(super::not_held)
    }

    #[builtin(name = "__monitor_exit_sender")]
    pub(crate) fn monitor_exit_sender(ctx: &VmContext, monitor: &Value) -> Result<(), BuiltinError> {
        monitor_ref(monitor)?
            .release_sender(super::owner_of(ctx))
            .then_some(())
            .ok_or_else(super::not_held)
    }

    #[builtin(name = "__monitor_exit_unchanged")]
    pub(crate) fn monitor_exit_unchanged(ctx: &VmContext, monitor: &Value) -> Result<(), BuiltinError> {
        monitor_ref(monitor)?
            .release_unchanged(super::owner_of(ctx))
            .then_some(())
            .ok_or_else(super::not_held)
    }

    /// 持锁期间唤醒一个条件等待者并递增信号纪元；非持有者抛 `SynchronizationLockException`。
    #[builtin(name = "__monitor_pulse")]
    pub(crate) fn monitor_pulse(ctx: &VmContext, monitor: &Value) -> Result<(), BuiltinError> {
        monitor_ref(monitor)?
            .pulse(super::owner_of(ctx))
            .then_some(())
            .ok_or_else(super::not_held)
    }

    /// 持锁期间唤醒所有条件等待者并递增信号纪元；非持有者抛 `SynchronizationLockException`。
    #[builtin(name = "__monitor_pulse_all")]
    pub(crate) fn monitor_pulse_all(ctx: &VmContext, monitor: &Value) -> Result<(), BuiltinError> {
        monitor_ref(monitor)?
            .pulse_all(super::owner_of(ctx))
            .then_some(())
            .ok_or_else(super::not_held)
    }

    /// 异步非阻塞加锁步进：无争用立即获锁并返回 `true`；有争用时将当前任务挂起在
    /// `async_entry_waiters` 上，被唤醒后返回 `false` 供调用方循环重试。
    #[builtin(name = "__monitor_try_enter_or_wait")]
    pub(crate) fn monitor_try_enter_or_wait(ctx: &VmContext, monitor: &Value) -> Result<bool, BuiltinError> {
        #[cfg(feature = "interp")]
        {
            let m = monitor_ref(monitor)?;
            let module = ctx
                .core()
                .runtime()
                .module
                .as_ref()
                .cloned()
                .ok_or_else(|| BuiltinError::Internal("Monitor: VmCore.module is None".into()))?;
            ctx.core()
                .exec()
                .task_runtime
                .monitor_try_enter_or_wait(ctx, &module, m, super::owner_of(ctx))
        }
        #[cfg(not(feature = "interp"))]
        {
            let _ = (ctx, monitor);
            Err(BuiltinError::NotSupported("async monitor wait requires interp/task runtime".into()))
        }
    }

    /// 原子释放 monitor 并将当前异步任务挂起到条件等待队列（`timeoutMs < 0` 无限等待，
    /// `0` 立即释放返回 `false`，`> 0` 超时返回 `false`）；返回后调用方须重新加锁。
    #[builtin(name = "__monitor_release_and_wait")]
    pub(crate) fn monitor_release_and_wait(
        ctx: &VmContext,
        monitor: &Value,
        timeout_ms: i64,
    ) -> Result<bool, BuiltinError> {
        super::wait_condition(ctx, monitor, false, timeout_ms)
    }

    #[builtin(name = "__monitor_wait_sender")]
    pub(crate) fn monitor_wait_sender(ctx: &VmContext, monitor: &Value) -> Result<bool, BuiltinError> {
        super::wait_condition(ctx, monitor, true, -1)
    }

    /// 非持有者 → `SynchronizationLockException`；其余整段 park。
    #[builtin(name = "__monitor_wait")]
    pub(crate) fn monitor_wait(ctx: &VmContext, monitor: &Value) -> Result<Blocking<()>, BuiltinError> {
        monitor_ref(monitor)?.begin_wait_ctx(ctx)
    }

    /// Timed wait, sharing ownership and GC parking with the infinite form.
    #[builtin(name = "__monitor_wait_for")]
    pub(crate) fn monitor_wait_for(ctx: &VmContext, monitor: &Value, timeout_ms: i64) -> Result<Blocking<bool>, BuiltinError> {
        monitor_ref(monitor)?.begin_wait_for_ctx(ctx, timeout_ms)
    }

    /// Read current monotonic signal epoch of `monitor` for lost-wakeup-free `Selector.Wait()`.
    #[builtin(name = "__monitor_signal_epoch")]
    pub(crate) fn monitor_signal_epoch(monitor: &Value) -> Result<i64, BuiltinError> {
        Ok(monitor_ref(monitor)?.signal_epoch() as i64)
    }

    /// True iff the calling frame is executing inside an async task on the scheduler with no
    /// enclosing non-suspendable boundary, allowing contended locks to suspend rather than park.
    #[builtin(name = "__monitor_can_suspend")]
    pub(crate) fn monitor_can_suspend(ctx: &VmContext) -> bool {
        ctx.exec().can_suspend_as_task()
    }

    /// Parking a non-suspendable task also parks its scheduler worker.
    #[builtin(name = "__monitor_is_pinned_task")]
    pub(crate) fn monitor_is_pinned_task(ctx: &VmContext) -> bool {
        (ctx.exec().current_task_id() != 0 || ctx.exec().is_driving_scheduler())
            && !ctx.exec().can_suspend_as_task()
    }

    /// Acquire immediately if uncontended (`true`), or spin/park if non-suspendable (`true`),
    /// returning `false` only when contended inside a suspendable async task.
    #[builtin(name = "__monitor_try_enter_or_park")]
    pub(crate) fn monitor_try_enter_or_park(
        ctx: &VmContext,
        monitor: &Value,
    ) -> Result<Blocking<bool>, BuiltinError> {
        monitor_ref(monitor)?.begin_enter_or_park_if_nonsuspend(ctx)
    }
}

/// 句柄的合成 TypeDesc（无字段；前例 `object.rs::weak_handle_type_desc`）。
fn monitor_handle_type_desc() -> Arc<TypeDesc> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Arc<TypeDesc>> = OnceLock::new();
    CACHE.get_or_init(|| Arc::new(TypeDesc {
        name: "Std.Threading.MonitorHandle".to_string(),
        base_name: None,
        class_flags: 0,
        visibility: 0,
        fields: Vec::new(),
        field_index: crate::zpkg::NameIndex::new(),
        vtable: Vec::new(),
        owner_assembly: Default::default(), vtable_index: crate::zpkg::NameIndex::new(),
        cold: None,
        id: TypeId::UNRESOLVED,
    })).clone()
}

#[cfg(test)]
#[path = "monitor_tests.rs"]
mod monitor_tests;
