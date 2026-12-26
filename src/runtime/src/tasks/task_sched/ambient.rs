//! A running task uses its own bindings. Root code uses the carrier's ambient state.
use super::{monotonic_ns, read_task_field, write_task_field, TaskRuntime, Value};
use crate::exec::ThreadExecState;
use crate::gc::Heap;
use super::types::min_nonzero_deadline;

impl TaskRuntime {
    pub(crate) fn current_cancel_node(&self, exec: &ThreadExecState) -> u64 {
        let tid = exec.current_task_id();
        if tid != 0 {
            return self.tasks.with(tid, |r| r.active_cancel_node_id).unwrap_or(0);
        }
        exec.ambient_cancel_node()
    }

    /// Return the current cancellation node ID, lazily materializing a `CancelNode` on the
    /// active task if it started with `cancel_node_id == 0`.
    pub(crate) fn ensure_current_cancel_node(&self, exec: &ThreadExecState) -> u64 {
        let tid = exec.current_task_id();
        if tid == 0 {
            return exec.ambient_cancel_node();
        }
        if let Some(existing) = self.tasks.with(tid, |r| r.active_cancel_node_id) {
            if existing != 0 {
                return existing;
            }
        }
        let Some((nid, was_canceled)) = self.tasks.ensure_cancel_node(tid, || {
            let id = self.alloc_id_for(exec);
            self.cancellation.insert(id, 0);
            id
        }) else {
            return 0;
        };
        if was_canceled {
            self.cancel_node_cascade_sync(exec, nid);
        }
        nid
    }

    pub(super) fn current_deadline_ns(&self, exec: &ThreadExecState) -> i64 {
        let tid = exec.current_task_id();
        if tid != 0 {
            return self.tasks.with(tid, |r| r.deadline_ns).unwrap_or(0);
        }
        exec.ambient_deadline_ns()
    }

    pub(crate) fn is_current_canceled(&self, exec: &ThreadExecState) -> bool {
        if exec.is_cancel_shielded() {
            return false;
        }
        let nid = self.current_cancel_node(exec);
        if self.cancellation.is_canceled(nid) {
            return true;
        }
        let tid = exec.current_task_id();
        tid != 0
            && self
                .tasks
                .with(tid, |r| r.cancel_requested)
                .unwrap_or(false)
    }

    pub(crate) fn is_current_timed_out(&self, exec: &ThreadExecState) -> bool {
        if exec.is_cancel_shielded() {
            return false;
        }
        let dl = self.current_deadline_ns(exec);
        dl > 0 && monotonic_ns() >= dl
    }

    pub(crate) fn get_current_locals(&self, exec: &ThreadExecState, heap: &Heap) -> Value {
        let tid = exec.current_task_id();
        if tid != 0 {
            let root_opt = self.tasks.with(tid, |r| r.task_obj_root).flatten();
            if let Some(Value::Object(obj)) = root_opt.and_then(|h| heap.read_root(h)) {
                return read_task_field(&obj, "_locals");
            }
        }
        exec.get_ambient_task_locals()
    }

    pub(crate) fn set_current_locals(&self, exec: &ThreadExecState, heap: &Heap, val: Value) {
        let tid = exec.current_task_id();
        if tid != 0 {
            let root_opt = self.tasks.with(tid, |r| r.task_obj_root).flatten();
            if let Some(Value::Object(obj)) = root_opt.and_then(|h| heap.read_root(h)) {
                write_task_field(heap, &obj, "_locals", &val);
                return;
            }
        }
        exec.set_ambient_task_locals(val);
    }

    pub(crate) fn push_deadline(&self, exec: &ThreadExecState, millis: i64) -> i64 {
        let new_dl = if millis <= 0 {
            monotonic_ns()
        } else {
            monotonic_ns().saturating_add(millis.saturating_mul(1_000_000))
        };
        let tid = exec.current_task_id();
        if tid != 0 {
            if let Some(prev) = self.tasks.push_deadline(tid, new_dl) {
                return prev;
            }
        }
        let prev = exec.ambient_deadline_ns();
        exec
            .set_ambient_deadline_ns(min_nonzero_deadline(prev, new_dl));
        prev
    }

    pub(crate) fn restore_deadline(&self, exec: &ThreadExecState, prev_deadline_ns: i64) {
        let tid = exec.current_task_id();
        if tid != 0 {
            if self.tasks.restore_deadline(tid, prev_deadline_ns) {
                return;
            }
        }
        exec.set_ambient_deadline_ns(prev_deadline_ns);
    }

    pub(crate) fn bind_cancel_enter(&self, exec: &ThreadExecState, source_node_id: u64) -> (u64, u64) {
        let prev_node = self.current_cancel_node(exec);
        let bound_node = self.new_cancel_node_for(exec, prev_node);
        if source_node_id != prev_node {
            self.link_cancel_child(source_node_id, bound_node);
        }
        let tid = exec.current_task_id();
        if tid != 0 {
            if self.tasks.bind_cancel(tid, bound_node) {
                return (prev_node, bound_node);
            }
        }
        exec.set_ambient_cancel_node(bound_node);
        (prev_node, bound_node)
    }

    pub(crate) fn bind_cancel_exit(
        &self,
        exec: &ThreadExecState,
        prev_node: u64,
        source_node_id: u64,
        bound_node: u64,
    ) {
        self.cancellation.detach_parent(bound_node);
        if source_node_id != prev_node {
            self.cancellation.unlink(source_node_id, bound_node);
        }
        let tid = exec.current_task_id();
        let restored = tid != 0 && self.tasks.bind_cancel(tid, prev_node);
        if !restored {
            exec.set_ambient_cancel_node(prev_node);
        }
        self.cancellation.release_owner(bound_node);
    }
}
