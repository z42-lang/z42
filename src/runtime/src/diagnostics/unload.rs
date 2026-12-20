//! On-demand, forward search from GC roots. Only owned text escapes the VM pause.
use crate::{
    gc::walk::RootKind,
    loader::contexts::ContextId,
    object::Value,
    vm::VmContext,
};
use std::collections::HashSet;

#[derive(Clone, Copy)]
struct Node {
    value: Value,
    parent: Option<usize>,
    root: RootKind,
}

#[derive(Default)]
struct Search {
    queue: Vec<Node>,
    seen: HashSet<usize>,
    truncated: bool,
}

impl Search {
    fn push(&mut self, value: &Value, parent: Option<usize>, root: RootKind, limit: usize) {
        if self.truncated || matches!(value, Value::Str(_)) {
            return;
        }
        let Some(block) = value.gc_block() else { return };
        if !self.seen.insert(block.addr()) {
            return;
        }
        if self.queue.len() == limit {
            self.truncated = true;
            return;
        }
        self.queue.push(Node { value: *value, parent, root });
    }

    // Resolve labels only on the winning path, never for the whole heap.
    fn describe(&self, ctx: &VmContext, mut node: Node, reason: String) -> Vec<String> {
        let mut path = vec![reason, label(node.value, None)];
        while let Some(parent) = node.parent {
            let child = node.value;
            node = self.queue[parent];
            path.push(label(node.value, Some(child)));
        }
        let root = match node.root {
            RootKind::StaticField => ctx.statics().root_name(node.value)
                .map_or_else(|| "StaticField".into(), |name| format!("StaticField {name}")),
            kind => format!("{kind:?}"),
        };
        path.push(root);
        path.reverse();
        path
    }
}

fn label(value: Value, child: Option<Value>) -> String {
    let target = child.and_then(|v| v.gc_block()).map(|b| b.addr());
    let matches = |v: &Value| v.gc_block().is_some_and(|b| Some(b.addr()) == target);
    match value {
        Value::Object(obj) | Value::BoxedStruct(obj) => {
            let object = obj.borrow();
            let td = &object.type_desc;
            if target.is_some() {
                for (slot, field) in td.fields.iter().enumerate() {
                    if matches(&object.field_value(slot)) {
                        return format!("{}.{}", td.name, field.name);
                    }
                }
            }
            td.name.clone()
        }
        Value::Array(array) => {
            let array = array.borrow();
            let mut index = None;
            array.visit_elem_refs(0, array.len(), |i, v| {
                if index.is_none() && matches(v) {
                    index = Some(i);
                }
            });
            index.map_or_else(|| "Array".into(), |i| format!("Array[{i}]"))
        }
        Value::InterfaceRef(_) => "Interface".into(),
        Value::Closure(_) => "Closure".into(),
        _ => unreachable!("only traversable blocks enter the queue"),
    }
}

pub(crate) fn unload_path(ctx: &VmContext, id: ContextId, limit: usize) -> Vec<String> {
    super::with_heap_pause(ctx, |pause| {
        let Some(snapshot) = ctx.loader().unloading_snapshot(id) else { return Vec::new() };
        let mut search = Search::default();
        pause.inspect_heap().roots(&mut |v, root| search.push(v, None, root, limit));
        let mut cursor = 0;
        while cursor < search.queue.len() {
            let node = search.queue[cursor];
            if let Value::Object(obj) | Value::BoxedStruct(obj) = node.value {
                let mut reason = None;
                snapshot.visit_retainers(&obj.borrow(), |owner, kind| {
                    if owner == id {
                        reason = Some(kind);
                    }
                });
                if let Some(kind) = reason {
                    return search.describe(ctx, node, format!("{kind:?}"));
                }
            }
            // After overflow the queued BFS prefix still contains shortest paths.
            // Finish matching it, but never expand past a skipped node.
            if !search.truncated {
                node.value.visit_gc_children(None, &mut |v| {
                    search.push(v, Some(cursor), node.root, limit)
                });
            }
            cursor += 1;
        }
        if search.truncated { vec!["Truncated".into()] } else { Vec::new() }
    })
}
