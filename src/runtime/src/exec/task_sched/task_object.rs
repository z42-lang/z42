//! Managed task representation and the only field-name lookup for task handles.
use super::{BuiltinError, ObjRef, TaskRuntime, Value};
use crate::object::store_field_slot;

pub(super) fn write_task_field(heap: &crate::gc::Heap, task_obj: &ObjRef, name: &str, val: &Value) {
    let slot = task_obj.type_desc().field_index.get(name).copied();
    if let Some(slot) = slot {
        let _ = store_field_slot(heap, task_obj, slot, val);
    }
}

pub(crate) fn read_task_field(task_obj: &ObjRef, name: &str) -> Value {
    let b = task_obj.borrow();
    b.type_desc
        .field_index
        .get(name)
        .map(|&s| b.field_value(s))
        .unwrap_or(Value::Null)
}

/// A wait list normally has one task layout. Cache the field slot only for
/// this non-safepoint traversal and check descriptor identity on every hit.
#[derive(Default)]
pub(super) struct TaskIds {
    layout: Option<(*const crate::object::TypeDesc, usize)>,
}

impl TaskIds {
    #[inline]
    pub(super) fn read(&mut self, value: Value) -> Result<(ObjRef, u64), BuiltinError> {
        if matches!(value, Value::Null) {
            return Err(BuiltinError::Exception {
                class: "Std.NullReferenceException",
                message: "Task reference cannot be null.".to_string(),
            });
        }
        if let Value::Object(obj) = value {
            let desc = obj.type_desc();
            let slot = match self.layout {
                Some((prior, slot)) if std::ptr::eq(prior, desc) => Some(slot),
                _ => desc.field_index.get("_id").copied(),
            };
            if let Some(slot) = slot {
                self.layout = Some((desc, slot));
                if let Value::I64(id) = obj.borrow().field_value(slot) {
                    return Ok((obj, id as u64));
                }
            }
        }
        Err(BuiltinError::Argument("expected Std.Threading.Task instance".to_string()))
    }
}

impl TaskRuntime {
    pub(crate) fn extract_task(task_val: &Value) -> Result<(ObjRef, u64), BuiltinError> {
        TaskIds::default().read(*task_val)
    }
}

pub(super) struct TaskRoot<'a> {
    heap: &'a crate::gc::Heap,
    handle: Option<crate::gc::RootHandle>,
}

impl<'a> TaskRoot<'a> {
    pub(super) fn new(heap: &'a crate::gc::Heap, handle: Option<crate::gc::RootHandle>) -> Self {
        Self { heap, handle }
    }

    pub(super) fn value(&self) -> Option<Value> {
        self.handle.and_then(|h| self.heap.read_root(h))
    }
}

impl Drop for TaskRoot<'_> {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.heap.unpin_root(handle);
        }
    }
}
