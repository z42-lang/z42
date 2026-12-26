//! `Std.Threading` builtins backing `Task`, `TaskScope`, `TaskPromise`,
//! `TaskLocal`, `Cancellation`, and `Selector`.

use crate::exec::builtin_abi::BuiltinError;
use crate::tasks::task_sched::blocking_pool::BlockingJob;
use crate::object::Value;
use super::threading::SpawnedEnvRoot;
use crate::vm::VmContext;

pub(crate) fn spawn_run_blocking(
    ctx: &VmContext,
    task_val: &Value,
    callable: &Value,
) -> Result<(), BuiltinError> {
    let (fn_id, env) = match callable {
        Value::FuncRef(id) => (*id, None),
        Value::Closure(c) => {
            let data = crate::object::closure_data_of(c);
            (data.fn_id, Some(data.env))
        }
        other => {
            return Err(BuiltinError::Argument(format!(
                "__task_run_blocking: expected callable, got {other:?}"
            )))
        }
    };

    let module_arc = ctx.core().runtime().module.clone().ok_or_else(|| {
        BuiltinError::Internal("__task_run_blocking: VmCore has no shared Module".into())
    })?;

    let rt = &ctx.core().exec().task_runtime;
    let env_root = env.map(|source| SpawnedEnvRoot::capture(ctx, source)).transpose()?;
    let task_id = rt.promise_new_blocking(ctx.heap(), ctx.exec(), task_val)?;

    let job = BlockingJob {
        task_id,
        fn_id,
        env_root,
        module: module_arc,
    };
    if let Err(err) = rt.blocking_pool().submit(ctx.core(), job) {
        rt.abandon_worker_promise(ctx.heap(), task_id);
        return Err(err);
    }
    Ok(())
}

#[z42_rs::builtins]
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
            .ok_or_else(|| BuiltinError::Internal("Task: VmCore.module is None".into()))
    }

    #[builtin(name = "__task_scope_new")]
    pub(crate) fn task_scope_new(ctx: &VmContext, supervise: bool) -> i64 {
        ctx.core().exec().task_runtime.scope_new(ctx.exec(), supervise)
    }

    #[builtin(name = "__task_scope_cancel")]
    pub(crate) fn task_scope_cancel(ctx: &VmContext, scope_id: i64) {
        if scope_id > 0 {
            ctx.core()
                .exec()
                .task_runtime
                .scope_cancel_sync(ctx.exec(), scope_id as u64);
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
            .scope_join(ctx.heap(), ctx.exec(), scope_id as u64)
    }

    #[builtin(name = "__task_scope_harvest_faults")]
    pub(crate) fn task_scope_harvest_faults(ctx: &VmContext, scope_id: i64) -> Value {
        if scope_id <= 0 {
            return Value::Null;
        }
        ctx.core()
            .exec()
            .task_runtime
            .scope_harvest_faults(ctx.heap(), scope_id as u64)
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
        let id = ctx.core()
            .exec()
            .task_runtime
            .spawn_task(ctx.heap(), ctx.exec(), task, scope_id.max(0) as u64, callable, false)?;
        ctx.counters().tasks_spawned.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(id)
    }

    #[builtin(name = "__task_detach")]
    pub(crate) fn task_detach(
        ctx: &VmContext,
        task: &Value,
        callable: &Value,
    ) -> Result<i64, BuiltinError> {
        let id = ctx.core()
            .exec()
            .task_runtime
            .spawn_task(ctx.heap(), ctx.exec(), task, 0, callable, true)?;
        ctx.counters().tasks_spawned.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(id)
    }

    #[builtin(name = "__task_delay_task")]
    pub(crate) fn task_delay_task(
        ctx: &VmContext,
        task: &Value,
        millis: i64,
    ) -> Result<bool, BuiltinError> {
        ctx.core()
            .exec()
            .task_runtime
            .delay_task(ctx.heap(), ctx.exec(), task, millis)
    }

    #[builtin(name = "__task_promise_new")]
    pub(crate) fn task_promise_new(ctx: &VmContext, task: &Value) -> Result<i64, BuiltinError> {
        ctx.core().exec().task_runtime.promise_new(ctx.heap(), task, false)
    }

    #[builtin(name = "__task_promise_complete")]
    pub(crate) fn task_promise_complete(
        ctx: &VmContext,
        task: &Value,
        mode: i64,
        payload: &Value,
    ) -> Result<bool, BuiltinError> {
        let _target_pin = ctx.heap().pin_all([*task]);
        let (target, task_id) = crate::tasks::task_sched::TaskRuntime::extract_task(task)?;
        let m = module_arc(ctx)?;
        ctx.core()
            .exec()
            .task_runtime
            .promise_complete(ctx, m.as_ref(), task_id, Some(&target), mode, payload)
    }

    #[builtin(name = "__task_status")]
    pub(crate) fn task_status(ctx: &VmContext, task_id: i64) -> i64 {
        ctx.core().exec().task_runtime.task_status(task_id as u64) as i64
    }

    #[builtin(name = "__task_wait_timeout")]
    pub(crate) fn task_wait_timeout(
        ctx: &VmContext,
        task: &Value,
        timeout_ms: i64,
    ) -> Result<Value, BuiltinError> {
        let m = module_arc(ctx)?;
        let rt = &ctx.core().exec().task_runtime;
        rt.await_task_timeout(ctx, m.as_ref(), task, timeout_ms)
    }

    #[builtin(name = "__task_mark_observed")]
    pub(crate) fn task_mark_observed(ctx: &VmContext, task_id: i64) {
        if task_id != 0 {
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
                .cancel_single_task_sync(ctx.exec(), task_id as u64);
        }
    }

    #[builtin(name = "__task_cancel_task")]
    pub(crate) fn task_cancel_task(ctx: &VmContext, task: &Value) {
        ctx.core()
            .exec()
            .task_runtime
            .cancel_task_obj(ctx.heap(), ctx.exec(), task);
    }

    #[builtin(name = "__task_wait_single_settled")]
    pub(crate) fn task_wait_single_settled(
        ctx: &VmContext,
        task: &Value,
    ) -> Result<i64, BuiltinError> {
        let rt = &ctx.core().exec().task_runtime;
        rt.wait_single_settled(ctx, task).map(|v| v as i64)
    }

    #[builtin(name = "__task_should_yield")]
    pub(crate) fn task_should_yield(ctx: &VmContext) -> bool {
        ctx.core().exec().task_runtime.should_yield(ctx.exec())
    }

    #[builtin(name = "__task_each_new")]
    pub(crate) fn task_each_new(ctx: &VmContext, tasks: &Value) -> Result<Value, BuiltinError> {
        let queue = ctx.core().exec().task_runtime.task_stream(tasks)?;
        Ok(ctx.heap().alloc_object(super::completion_type_desc(), Vec::new(), crate::object::NativeData::TaskCompletions(queue)))
    }

    #[builtin(name = "__task_wait_each")]
    pub(crate) fn task_wait_each(ctx: &VmContext, handle: &Value) -> Result<i64, BuiltinError> {
        ctx.core().exec().task_runtime.wait_each(ctx, handle)
    }

    #[builtin(name = "__task_wait_any_settled")]
    pub(crate) fn task_wait_any_settled(
        ctx: &VmContext,
        tasks: &Value,
    ) -> Result<i64, BuiltinError> {
        let rt = &ctx.core().exec().task_runtime;
        rt.wait_any_settled(ctx, tasks)
    }

    #[builtin(name = "__task_wait_all_settled")]
    pub(crate) fn task_wait_all_settled(ctx: &VmContext, tasks: &Value) -> Result<i64, BuiltinError> {
        ctx.core().exec().task_runtime.wait_group(ctx, tasks, crate::tasks::task_sched::types::WaitMode::AllSettled)
    }

    #[builtin(name = "__task_wait_all")]
    pub(crate) fn task_wait_all(
        ctx: &VmContext,
        tasks: &Value,
    ) -> Result<i64, BuiltinError> {
        let rt = &ctx.core().exec().task_runtime;
        rt.wait_all_or_fail(ctx, tasks)
    }

    #[builtin(name = "__task_wait_any_success")]
    pub(crate) fn task_wait_any_success(
        ctx: &VmContext,
        tasks: &Value,
    ) -> Result<i64, BuiltinError> {
        let rt = &ctx.core().exec().task_runtime;
        rt.wait_any_success(ctx, tasks)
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
        rt.delay(ctx, m.as_ref(), millis)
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
        ctx.core().exec().task_runtime.push_deadline(ctx.exec(), millis)
    }

    #[builtin(name = "__task_pop_deadline")]
    pub(crate) fn task_pop_deadline(ctx: &VmContext, prev_deadline_ns: i64) {
        ctx.core()
            .exec()
            .task_runtime
            .restore_deadline(ctx.exec(), prev_deadline_ns);
    }

    #[builtin(name = "__task_monotonic_ns")]
    pub(crate) fn task_monotonic_ns() -> i64 {
        crate::tasks::task_sched::monotonic_ns()
    }

    // Capture the ID separately: the managed handle lives in a movable heap.
    fn cancel_handle(ctx: &VmContext, id: u64, release: fn(&crate::tasks::task_sched::CancellationRegistry, u64)) -> Value {
        use crate::object::{ArrayObject, ElemType};
        use std::sync::Arc;

        let rt = &ctx.core().exec().task_runtime;
        let elem = ElemType::intern("long");
        let handle = ArrayObject::alloc_filled(ctx.heap(), elem, elem.kind(), 1, Value::I64(id as i64));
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
        let id = ctx.core().exec().task_runtime.new_cancel_node_for(ctx.exec(), 0);
        cancel_handle(ctx, id, crate::tasks::task_sched::CancellationRegistry::release_owner)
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
                .cancel_node_cascade_sync(ctx.exec(), node_id as u64);
        }
    }

    #[builtin(name = "__cancel_node_cancel_after")]
    pub(crate) fn cancel_node_cancel_after(ctx: &VmContext, node_id: i64, millis: i64) {
        if node_id > 0 {
            let rt = &ctx.core().exec().task_runtime;
            rt.schedule_cancel_after(node_id as u64, millis);
        }
    }

    #[builtin(name = "__cancel_link_parent")]
    pub(crate) fn cancel_link_parent(ctx: &VmContext, parent_id: i64, child_id: i64) {
        if parent_id > 0 && child_id > 0 {
            ctx.core()
                .exec()
                .task_runtime
                .link_cancel_parent(ctx.exec(), parent_id as u64, child_id as u64);
        }
    }

    #[builtin(name = "__cancel_source_dispose")]
    pub(crate) fn cancel_source_dispose(ctx: &VmContext, node_id: i64) {
        if node_id > 0 {
            ctx.core()
                .exec()
                .task_runtime
                .dispose_cancel_source(node_id as u64);
        }
    }

    #[builtin(name = "__cancel_current_handle")]
    pub(crate) fn cancel_current_handle(ctx: &VmContext) -> Value {
        let rt = &ctx.core().exec().task_runtime;
        let id = rt.ensure_current_cancel_node(ctx.exec());
        if !rt.cancellation().export_token(id) {
            return Value::Null;
        }
        cancel_handle(ctx, id, crate::tasks::task_sched::CancellationRegistry::release_export)
    }

    #[builtin(name = "__cancel_local_node")]
    pub(crate) fn cancel_local_node(ctx: &VmContext) -> i64 {
        ctx.core().exec().task_runtime.ensure_current_cancel_node(ctx.exec()) as i64
    }

    #[builtin(name = "__cancel_is_requested")]
    pub(crate) fn cancel_is_requested(ctx: &VmContext) -> bool {
        let rt = &ctx.core().exec().task_runtime;
        rt.is_current_canceled(ctx.exec()) || rt.is_current_timed_out(ctx.exec())
    }

    #[builtin(name = "__cancel_throw_if_requested")]
    pub(crate) fn cancel_throw_if_requested(ctx: &VmContext) -> Result<(), BuiltinError> {
        let rt = &ctx.core().exec().task_runtime;
        if rt.is_current_canceled(ctx.exec()) {
            let m = module_arc(ctx)?;
            return Err(BuiltinError::Thrown(
                crate::tasks::task_sched::make_canceled_exception(ctx, m.as_ref()),
            ));
        }
        if rt.is_current_timed_out(ctx.exec()) {
            let m = module_arc(ctx)?;
            return Err(BuiltinError::Thrown(
                crate::tasks::task_sched::make_timeout_exception(ctx, m.as_ref()),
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
            .bind_cancel_enter(ctx.exec(), source_node_id.max(0) as u64);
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
            ctx.exec(),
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
        ctx.core()
            .exec()
            .task_runtime
            .pop_fired_callback_for(ctx.exec())
    }

    #[builtin(name = "__task_next_local_key")]
    pub(crate) fn task_next_local_key(ctx: &VmContext) -> i64 {
        ctx.core().exec().task_runtime.alloc_local_key()
    }

    #[builtin(name = "__task_get_locals")]
    pub(crate) fn task_get_locals(ctx: &VmContext) -> Value {
        ctx.core().exec().task_runtime.get_current_locals(ctx.exec(), ctx.heap())
    }

    #[builtin(name = "__task_set_locals")]
    pub(crate) fn task_set_locals(ctx: &VmContext, snap: &Value) {
        ctx.core()
            .exec()
            .task_runtime
            .set_current_locals(ctx.exec(), ctx.heap(), *snap);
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
        rt.wait_signals(ctx, m.as_ref(), monitors, epochs, selector_deadline_ns)
            .map(|v| v as i64)
    }
}

#[cfg(test)]
#[path = "task_tests.rs"]
mod tests;

use crate::object::{TypeDesc, tokens::TypeId};
use std::sync::Arc;

fn completion_type_desc() -> Arc<TypeDesc> {
    use std::sync::OnceLock;
    static CACHE: OnceLock<Arc<TypeDesc>> = OnceLock::new();
    CACHE.get_or_init(|| Arc::new(TypeDesc {
        name: "Std.Threading.TaskCompletionQueue".to_string(),
        base_name: None,
        class_flags: 0,
        visibility: 0,
        fields: Vec::new(),
        field_index: crate::zpkg::NameIndex::new(),
        vtable: Vec::new(),
        vtable_index: crate::zpkg::NameIndex::new(),
        cold: None,
        id: TypeId::UNRESOLVED,
    })).clone()
}
