//! `Std.Threading.TaskNative` builtins backing `Task`, `TaskScope`, `TaskPromise`,
//! `TaskLocal`, `Cancellation`, and `Selector`.

use std::sync::Arc;

use crate::exec::builtin_abi::BuiltinError;
use crate::exec::outcome::ExecOutcome;
use crate::object::{ArrayObj, Value};
use crate::vm::VmContext;

struct BlockingEnvRoot {
    core: Arc<crate::vm::VmCore>,
    handle: crate::gc::RootHandle,
}

impl Drop for BlockingEnvRoot {
    fn drop(&mut self) {
        self.core.heap().unpin_root(self.handle);
    }
}

pub(crate) fn spawn_run_blocking(
    ctx: &VmContext,
    task_val: &Value,
    callable: &Value,
) -> Result<(), BuiltinError> {
    let (fn_id, env_vec) = match callable {
        Value::FuncRef(id) => (*id, None),
        Value::Closure(c) => {
            let data = crate::object::closure_data_of(c);
            (data.fn_id, Some(data.env.borrow().to_boxed_vec()))
        }
        other => {
            return Err(BuiltinError::Argument(format!(
                "__task_run_blocking: expected callable, got {other:?}"
            )))
        }
    };

    if ctx.core().runtime().module.is_none() {
        return Err(BuiltinError::Internal(
            "__task_run_blocking: VmCore has no shared Module".into(),
        ));
    }

    let rt = &ctx.core().exec().task_runtime;
    let task_id = rt.promise_new(ctx, task_val, true)? as u64;

    let env_root = env_vec.as_ref().map(|env| BlockingEnvRoot {
        core: Arc::clone(&ctx.core()),
        handle: ctx.heap().pin_persistent_root(ArrayObj::alloc_frozen(ctx.heap(), env)),
    });
    let core_for_thread = Arc::clone(&ctx.core());
    let stack = ctx.core().vm_thread_stack_size;

    std::thread::Builder::new()
        .name("z42-run-blocking".into())
        .stack_size(stack)
        .spawn(move || {
            let _env_root = env_root;
            let worker_ctx = VmContext::new_with_core(Arc::clone(&core_for_thread));
            // Settlement runs after the last managed frame is gone and can still box a result.
            let _heap = crate::gc::ambient::HeapGuard::enter(worker_ctx.heap());
            let Some(module_arc) = worker_ctx.core().runtime().module.clone() else {
                return;
            };
            let module = module_arc.as_ref();
            let rt = &worker_ctx.core().exec().task_runtime;

            let run_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let args_vec = match env_vec {
                    None => Vec::new(),
                    Some(env) => vec![ArrayObj::alloc_frozen(worker_ctx.heap(), &env)],
                };
                let _pins = worker_ctx.heap().pin_all(args_vec.iter().copied());
                let Some(target) = worker_ctx.core().runtime().callable_fn(fn_id) else {
                    return Err(anyhow::anyhow!(
                        "RunBlocking: FnId {} not registered",
                        fn_id.0
                    ));
                };
                let mark = worker_ctx.exec().struct_arena_mark();
                let fid = worker_ctx.exec().next_frame_id();
                let res = crate::exec::indirect_return::invoke(
                    &worker_ctx,
                    module,
                    target,
                    fn_id.0 as usize,
                    fid,
                    args_vec,
                );
                worker_ctx.exec().truncate_struct_arena(mark);
                res
            }));

            match run_res {
                Ok(Ok(ExecOutcome::Returned(val))) => {
                    let v = val.unwrap_or(Value::Null);
                    let _ = rt.promise_complete(&worker_ctx, module, task_id, None, 0, &v);
                }
                Ok(Ok(ExecOutcome::Thrown(exc))) => {
                    let is_canc = crate::exec::task_sched::is_operation_canceled_exception(
                        &exc,
                        &worker_ctx,
                        module,
                    );
                    if is_canc {
                        let _ = rt.promise_complete(&worker_ctx, module, task_id, None, 2, &exc);
                    } else {
                        let _ = rt.promise_complete(&worker_ctx, module, task_id, None, 1, &exc);
                    }
                }
                Ok(Ok(ExecOutcome::Suspended)) => {
                    let exc = crate::exec::exception::make_stdlib_exception(
                        &worker_ctx,
                        module,
                        "Std.InvalidOperationException",
                        "RunBlocking callback cannot suspend asynchronously.".into(),
                    )
                    .unwrap_or(Value::Null);
                    let _ = rt.promise_complete(&worker_ctx, module, task_id, None, 1, &exc);
                }
                Ok(Err(err)) => {
                    let exc = crate::exec::exception::make_stdlib_exception(
                        &worker_ctx,
                        module,
                        "Std.Threading.ThreadException",
                        format!("RunBlocking failed: {err}"),
                    )
                    .unwrap_or(Value::Null);
                    let _ = rt.promise_complete(&worker_ctx, module, task_id, None, 1, &exc);
                }
                Err(_) => {
                    let exc = crate::exec::exception::make_stdlib_exception(
                        &worker_ctx,
                        module,
                        "Std.Threading.ThreadException",
                        "RunBlocking worker panicked.".into(),
                    )
                    .unwrap_or(Value::Null);
                    let _ = rt.promise_complete(&worker_ctx, module, task_id, None, 1, &exc);
                }
            }
        })
        .map_err(|e| {
            rt.abandon_worker_promise(ctx, task_id);
            BuiltinError::Exception {
                class: "Std.Threading.ThreadException",
                message: format!("__task_run_blocking: cannot create worker thread: {e}"),
            }
        })?;
    Ok(())
}

#[z42_macros::builtins]
pub(crate) mod typed {
    use crate::exec::builtin_abi::BuiltinError;
    use crate::object::Value;
    use crate::vm::VmContext;

    fn module_arc(ctx: &VmContext) -> Result<std::sync::Arc<crate::metadata::Module>, BuiltinError> {
        ctx.core()
            .runtime()
            .module
            .as_ref()
            .cloned()
            .ok_or_else(|| BuiltinError::Internal("TaskNative: VmCore.module is None".into()))
    }

    #[builtin(name = "__task_scope_new")]
    pub(crate) fn task_scope_new(ctx: &VmContext, supervise: bool) -> i64 {
        ctx.core().exec().task_runtime.scope_new(ctx, supervise)
    }

    #[builtin(name = "__task_scope_cancel")]
    pub(crate) fn task_scope_cancel(ctx: &VmContext, scope_id: i64) {
        if scope_id > 0 {
            ctx.core().exec().task_runtime.scope_cancel(scope_id as u64);
        }
    }

    #[builtin(name = "__task_scope_join")]
    pub(crate) fn task_scope_join(ctx: &VmContext, scope_id: i64) -> Result<(), BuiltinError> {
        if scope_id <= 0 {
            return Ok(());
        }
        ctx.core()
            .exec()
            .task_runtime
            .scope_join(ctx, scope_id as u64)
    }

    #[builtin(name = "__task_scope_harvest_faults")]
    pub(crate) fn task_scope_harvest_faults(ctx: &VmContext, scope_id: i64) -> Value {
        if scope_id <= 0 {
            return Value::Null;
        }
        ctx.core()
            .exec()
            .task_runtime
            .scope_harvest_faults(ctx, scope_id as u64)
    }

    #[builtin(name = "__task_scope_cleanup_error_count")]
    pub(crate) fn task_scope_cleanup_error_count(ctx: &VmContext, scope_id: i64) -> i64 {
        if scope_id <= 0 {
            return 0;
        }
        ctx.core()
            .exec()
            .task_runtime
            .scope_cleanup_error_count(scope_id as u64)
    }

    #[builtin(name = "__task_spawn")]
    pub(crate) fn task_spawn(
        ctx: &VmContext,
        task: &Value,
        scope_id: i64,
        callable: &Value,
    ) -> Result<i64, BuiltinError> {
        ctx.core()
            .exec()
            .task_runtime
            .spawn_task(ctx, task, scope_id.max(0) as u64, callable, false)
    }

    #[builtin(name = "__task_detach")]
    pub(crate) fn task_detach(
        ctx: &VmContext,
        task: &Value,
        callable: &Value,
    ) -> Result<i64, BuiltinError> {
        ctx.core()
            .exec()
            .task_runtime
            .spawn_task(ctx, task, 0, callable, true)
    }

    #[builtin(name = "__task_promise_new")]
    pub(crate) fn task_promise_new(ctx: &VmContext, task: &Value) -> Result<i64, BuiltinError> {
        ctx.core().exec().task_runtime.promise_new(ctx, task, false)
    }

    #[builtin(name = "__task_promise_complete")]
    pub(crate) fn task_promise_complete(
        ctx: &VmContext,
        task: &Value,
        mode: i64,
        payload: &Value,
    ) -> Result<bool, BuiltinError> {
        let _target_pin = ctx.heap().pin_all([*task]);
        let (target, task_id) = crate::exec::task_sched::TaskRuntime::extract_task(task)?;
        let m = module_arc(ctx)?;
        ctx.core()
            .exec()
            .task_runtime
            .promise_complete(ctx, m.as_ref(), task_id, Some(&target), mode as i32, payload)
    }

    #[builtin(name = "__task_status")]
    pub(crate) fn task_status(ctx: &VmContext, task_id: i64) -> i64 {
        if task_id <= 0 {
            return 1;
        }
        ctx.core().exec().task_runtime.task_status(task_id as u64) as i64
    }

    #[builtin(name = "__task_mark_observed")]
    pub(crate) fn task_mark_observed(ctx: &VmContext, task_id: i64) {
        if task_id > 0 {
            ctx.core()
                .exec()
                .task_runtime
                .mark_task_observed(task_id as u64);
        }
    }

    #[builtin(name = "__task_cancel")]
    pub(crate) fn task_cancel(ctx: &VmContext, task_id: i64) {
        if task_id > 0 {
            ctx.core()
                .exec()
                .task_runtime
                .cancel_single_task(task_id as u64);
        }
    }

    #[builtin(name = "__task_wait_single_settled")]
    pub(crate) fn task_wait_single_settled(
        ctx: &VmContext,
        task: &Value,
    ) -> Result<i64, BuiltinError> {
        let rt = &ctx.core().exec().task_runtime;
        rt.wait_single_settled(rt, ctx, task).map(|v| v as i64)
    }

    #[builtin(name = "__task_wait_any_settled")]
    pub(crate) fn task_wait_any_settled(
        ctx: &VmContext,
        tasks: &Value,
    ) -> Result<i64, BuiltinError> {
        let rt = &ctx.core().exec().task_runtime;
        rt.wait_any_settled(rt, ctx, tasks)
    }

    #[builtin(name = "__task_find_first_completed")]
    pub(crate) fn task_find_first_completed(
        ctx: &VmContext,
        tasks: &Value,
        successful: bool,
    ) -> Result<i64, BuiltinError> {
        ctx.core().exec().task_runtime.find_first_completed(tasks, successful)
    }

    #[builtin(name = "__task_delay")]
    pub(crate) fn task_delay(ctx: &VmContext, millis: i64) -> Result<(), BuiltinError> {
        let m = module_arc(ctx)?;
        let rt = &ctx.core().exec().task_runtime;
        rt.delay(rt, ctx, m.as_ref(), millis)
    }

    #[builtin(name = "__task_run_blocking")]
    pub(crate) fn task_run_blocking(
        ctx: &VmContext,
        task: &Value,
        callable: &Value,
    ) -> Result<(), BuiltinError> {
        super::spawn_run_blocking(ctx, task, callable)
    }

    #[builtin(name = "__task_push_deadline")]
    pub(crate) fn task_push_deadline(ctx: &VmContext, millis: i64) -> i64 {
        ctx.core().exec().task_runtime.push_deadline(ctx, millis)
    }

    #[builtin(name = "__task_pop_deadline")]
    pub(crate) fn task_pop_deadline(ctx: &VmContext, prev_deadline_ns: i64) {
        ctx.core()
            .exec()
            .task_runtime
            .restore_deadline(ctx, prev_deadline_ns);
    }

    #[builtin(name = "__task_monotonic_ns")]
    pub(crate) fn task_monotonic_ns() -> i64 {
        crate::exec::task_sched::monotonic_ns()
    }

    // Capture the ID separately: the managed handle lives in a movable heap.
    fn cancel_handle(ctx: &VmContext, id: u64, release: fn(&crate::exec::task_sched::CancellationRegistry, u64)) -> Value {
        use crate::object::{ArrayObj, ElemType};
        use std::sync::Arc;

        let rt = &ctx.core().exec().task_runtime;
        let elem = ElemType::intern("long");
        let handle = ArrayObj::alloc_filled(ctx.heap(), elem, elem.kind(), 1, Value::I64(id as i64));
        let weak = Arc::downgrade(rt);
        ctx.heap().register_finalizer(&handle, Arc::new(move || {
            if let Some(rt) = weak.upgrade() {
                release(rt.cancellation(), id);
            }
        }));
        handle
    }

    #[builtin(name = "__cancel_source_owned")]
    pub(crate) fn cancel_source_owned(ctx: &VmContext) -> Value {
        let id = ctx.core().exec().task_runtime.new_cancel_node(0);
        cancel_handle(ctx, id, crate::exec::task_sched::CancellationRegistry::release_owner)
    }

    #[builtin(name = "__cancel_node_is_canceled")]
    pub(crate) fn cancel_node_is_canceled(ctx: &VmContext, node_id: i64) -> bool {
        node_id > 0
            && ctx
                .core()
                .exec()
                .task_runtime
                .cancellation()
                .is_canceled(node_id as u64)
    }

    #[builtin(name = "__cancel_node_cancel")]
    pub(crate) fn cancel_node_cancel(ctx: &VmContext, node_id: i64) {
        if node_id > 0 {
            ctx.core()
                .exec()
                .task_runtime
                .cancel_node_cascade(node_id as u64);
        }
    }

    #[builtin(name = "__cancel_node_cancel_after")]
    pub(crate) fn cancel_node_cancel_after(ctx: &VmContext, node_id: i64, millis: i64) {
        if node_id > 0 {
            let rt = &ctx.core().exec().task_runtime;
            rt.schedule_cancel_after(rt, node_id as u64, millis);
        }
    }

    #[builtin(name = "__cancel_current_handle")]
    pub(crate) fn cancel_current_handle(ctx: &VmContext) -> Value {
        let rt = &ctx.core().exec().task_runtime;
        let id = rt.current_cancel_node(ctx);
        if !rt.cancellation().export_token(id) {
            return Value::Null;
        }
        cancel_handle(ctx, id, crate::exec::task_sched::CancellationRegistry::release_export)
    }

    #[builtin(name = "__cancel_local_node")]
    pub(crate) fn cancel_local_node(ctx: &VmContext) -> i64 {
        ctx.core().exec().task_runtime.current_cancel_node(ctx) as i64
    }

    #[builtin(name = "__cancel_is_requested")]
    pub(crate) fn cancel_is_requested(ctx: &VmContext) -> bool {
        let rt = &ctx.core().exec().task_runtime;
        rt.is_current_canceled(ctx) || rt.is_current_timed_out(ctx)
    }

    #[builtin(name = "__cancel_throw_if_requested")]
    pub(crate) fn cancel_throw_if_requested(ctx: &VmContext) -> Result<(), BuiltinError> {
        let rt = &ctx.core().exec().task_runtime;
        if rt.is_current_canceled(ctx) {
            let m = module_arc(ctx)?;
            return Err(BuiltinError::Thrown(
                crate::exec::task_sched::make_canceled_exception(ctx, m.as_ref()),
            ));
        }
        if rt.is_current_timed_out(ctx) {
            let m = module_arc(ctx)?;
            return Err(BuiltinError::Thrown(
                crate::exec::task_sched::make_timeout_exception(ctx, m.as_ref()),
            ));
        }
        Ok(())
    }

    #[builtin(name = "__cancel_bind_enter")]
    pub(crate) fn cancel_bind_enter(ctx: &VmContext, source_node_id: i64) -> i64 {
        let (_, bound) = ctx
            .core()
            .exec()
            .task_runtime
            .bind_cancel_enter(ctx, source_node_id.max(0) as u64);
        bound as i64
    }

    #[builtin(name = "__cancel_bind_exit")]
    pub(crate) fn cancel_bind_exit(
        ctx: &VmContext,
        prev_node_id: i64,
        source_node_id: i64,
        bound_node_id: i64,
    ) {
        ctx.core().exec().task_runtime.bind_cancel_exit(
            ctx,
            prev_node_id.max(0) as u64,
            source_node_id.max(0) as u64,
            bound_node_id.max(0) as u64,
        );
    }

    #[builtin(name = "__cancel_register_cb")]
    pub(crate) fn cancel_register_cb(ctx: &VmContext, node_id: i64, cb_id: i64) -> bool {
        if node_id <= 0 {
            return true;
        }
        ctx.core()
            .exec()
            .task_runtime
            .cancellation()
            .register_callback(node_id as u64, cb_id)
    }

    #[builtin(name = "__cancel_unregister_cb")]
    pub(crate) fn cancel_unregister_cb(ctx: &VmContext, node_id: i64, cb_id: i64) {
        if node_id > 0 {
            ctx.core()
                .exec()
                .task_runtime
                .cancellation()
                .unregister_callback(node_id as u64, cb_id);
        }
    }

    #[builtin(name = "__cancel_pop_fired")]
    pub(crate) fn cancel_pop_fired(ctx: &VmContext) -> i64 {
        ctx.core().exec().task_runtime.pop_fired_callback()
    }

    #[builtin(name = "__task_next_local_key")]
    pub(crate) fn task_next_local_key(ctx: &VmContext) -> i64 {
        ctx.core().exec().task_runtime.alloc_local_key()
    }

    #[builtin(name = "__task_get_locals")]
    pub(crate) fn task_get_locals(ctx: &VmContext) -> Value {
        ctx.core().exec().task_runtime.get_current_locals(ctx)
    }

    #[builtin(name = "__task_set_locals")]
    pub(crate) fn task_set_locals(ctx: &VmContext, snap: &Value) {
        ctx.core()
            .exec()
            .task_runtime
            .set_current_locals(ctx, *snap);
    }

    #[builtin(name = "__task_wait_signals")]
    pub(crate) fn task_wait_signals(
        ctx: &VmContext,
        monitors: &Value,
        epochs: &Value,
        selector_deadline_ns: i64,
    ) -> Result<i64, BuiltinError> {
        let m = module_arc(ctx)?;
        let rt = &ctx.core().exec().task_runtime;
        rt.wait_signals(rt, ctx, m.as_ref(), monitors, epochs, selector_deadline_ns)
            .map(|v| v as i64)
    }
}

#[cfg(all(test, z42_test_facade))]
#[path = "task_tests.rs"]
mod tests;
