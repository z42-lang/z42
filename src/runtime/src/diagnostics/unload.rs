//! On-demand, forward search from GC roots. Only owned text escapes the VM pause.
use crate::{
    gc::walk::RootKind,
    loader::contexts::{AssemblyId, ContextId},
    metadata::PrivateReference,
    object::Value,
    vm::VmContext,
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
struct Node {
    value: Value,
    parent: Option<usize>,
    root: RootKind,
    origin: usize,
}

#[derive(Clone)]
struct PrivateEdge {
    source: AssemblyId,
    name: String,
    target: Option<AssemblyId>,
}

impl PrivateEdge {
    // Resolve metadata only for reported paths, after the registry walk
    // releases its lock. No module or managed handle escapes the pause.
    fn describe(&self, ctx: &VmContext) -> String {
        let source = assembly_label(ctx, self.source);
        match self.target {
            Some(target) => format!("dependency {} from {source} to {}", self.name, assembly_label(ctx, target)),
            None => format!("StaticField {} {source}", self.name),
        }
    }
}

fn assembly_label(ctx: &VmContext, id: AssemblyId) -> String {
    let loader = ctx.loader();
    let Some(owner) = loader.assembly_context(id) else { return format!("[assembly={}]", id.0) };
    let name = loader.context_name(owner).unwrap_or_default();
    let mut label = format!("[context={}, assembly={}] name={name:?}", owner.0, id.0);
    let module = loader.assembly_module(id);
    if let Some(private) = module.as_ref().and_then(|m| m.private.as_ref()) {
        if let Some(package) = &private.imports.package { label.push_str(&format!(" package={package:?}")); }
        if let Some(version) = &private.imports.version { label.push_str(&format!(" version={version:?}")); }
    }
    label
}

#[derive(Default)]
struct Search {
    queue: Vec<Node>,
    seen: HashSet<(usize, usize, RootKind)>,
    per_root: bool,
    found: HashSet<(usize, RootKind)>,
    static_roots: HashMap<usize, Vec<PrivateEdge>>,
    static_steps: HashMap<usize, PrivateEdge>,
    truncated: bool,
}

impl Search {
    fn push(&mut self, value: &Value, parent: Option<usize>, root: RootKind, limit: usize) {
        if self.truncated || matches!(value, Value::Str(_)) {
            return;
        }
        let Some(block) = value.gc_block() else { return };
        // In multi-path mode a shared child can be reached through more
        // than one root. Charge each (origin, block) visit to the budget.
        let origin = if self.per_root {
            parent.map_or_else(|| block.addr(), |i| self.queue[i].origin)
        } else { 0 };
        let kind = if self.per_root { root } else { RootKind::StaticField };
        if self.found.contains(&(origin, kind)) || !self.seen.insert((block.addr(), origin, kind)) {
            return;
        }
        if self.queue.len() == limit {
            self.truncated = true;
            return;
        }
        self.queue.push(Node { value: *value, parent, root, origin });
    }

    fn follow_statics(&mut self, parent: usize, fields: &[(PrivateEdge, Value)], limit: usize) {
        for (label, value) in fields {
            let next = self.queue.len();
            self.push(value, Some(parent), self.queue[parent].root, limit);
            if self.queue.len() > next { self.static_steps.insert(next, label.clone()); }
            if self.truncated { break; }
        }
    }

    // Resolve object and array labels only on the winning path.
    fn describe(
        &self, ctx: &VmContext, pause: &crate::threads::safepoint::GcPauseGuard<'_>,
        mut index: usize, reason: String, limit: usize,
    ) -> (Vec<String>, Vec<String>) {
        let mut node = self.queue[index];
        let mut path = vec![reason, label(node.value, None)];
        while let Some(parent) = node.parent {
            if let Some(step) = self.static_steps.get(&index) {
                path.push(step.describe(ctx));
            }
            let child = node.value;
            index = parent;
            node = self.queue[parent];
            path.push(label(node.value, Some(child)));
        }
        let mut names = if node.root == RootKind::StaticField {
            ctx.statics().root_names(node.value, limit).into_iter()
                .map(|name| format!("StaticField {name}")).collect::<Vec<_>>()
        } else if self.per_root && node.root == RootKind::StackFrame {
            pause.retaining_frames(node.origin, limit)
        } else { Vec::new() };
        if node.root == RootKind::StaticField {
            if let Some(labels) = node.value.gc_block().and_then(|b| self.static_roots.get(&b.addr())) {
                names.extend(labels.iter().take(limit - names.len()).map(|edge| edge.describe(ctx)));
            }
        }
        if names.is_empty() { names.push(format!("{:?}", node.root)); }
        path.reverse();
        (names, path)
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
    search_paths(ctx, id, limit, None)
}

/// One shortest path for each root, including distinct static aliases.
/// Keep the existing single-path API's flat, per-hop result unchanged.
pub(crate) fn unload_paths(ctx: &VmContext, id: ContextId, limit: usize, paths: usize) -> Vec<String> {
    search_paths(ctx, id, limit, Some(paths))
}

fn search_paths(ctx: &VmContext, id: ContextId, limit: usize, paths: Option<usize>) -> Vec<String> {
    super::with_heap_pause(ctx, |pause| {
        let Some(snapshot) = ctx.loader().unloading_snapshot(id) else { return Vec::new() };
        let mut search = Search { per_root: paths.is_some(), ..Default::default() };
        let mut results = Vec::new();
        pause.inspect_heap().roots(&mut |v, root| search.push(v, None, root, limit));
        let mut conditional: HashMap<ContextId, Vec<(PrivateEdge, Value)>> = HashMap::new();
        let mut activated = HashSet::new();
        ctx.loader().visit_private_statics(|owner, assembly, active, field, v| {
            let Some(block) = v.gc_block() else { return };
            let (name, target) = match field {
                PrivateReference::Field(name) => (name, None),
                PrivateReference::Dependency(file, target) => (file, Some(target)),
            };
            let label = PrivateEdge { source: assembly, name: name.to_owned(), target };
            if active {
                search.static_roots.entry(block.addr()).or_default().push(label);
                search.push(v, None, RootKind::StaticField, limit);
            } else {
                conditional.entry(owner).or_default().push((label, *v));
            }
        });
        let mut cursor = 0;
        while cursor < search.queue.len() {
            let node = search.queue[cursor];
            cursor += 1;
            if search.found.contains(&(node.origin, node.root)) { continue; }
            if let Value::Object(obj) | Value::BoxedStruct(obj) = node.value {
                let mut reason = None;
                snapshot.visit_retainers(&obj.borrow(), |owner, kind| {
                    if owner == id {
                        reason = Some(kind);
                        return;
                    }
                    let Some(fields) = conditional.get(&owner) else { return };
                    if !search.truncated && activated.insert((node.origin, node.root, owner)) {
                        search.follow_statics(cursor - 1, fields, limit);
                    }
                });
                if let Some(kind) = reason {
                    let room = paths.map_or(1, |max| (max - results.len()).saturating_add(1));
                    let (names, path) = search.describe(ctx, pause, cursor - 1, format!("{kind:?}"), room);
                    let Some(max) = paths else { return names.into_iter().chain(path).collect() };
                    search.found.insert((node.origin, node.root));
                    let suffix = path.join(" -> ");
                    for name in names {
                        if results.len() == max {
                            results.push("Truncated".into());
                            return results;
                        }
                        results.push(format!("{name} -> {suffix}"));
                    }
                    continue;
                }
            }
            // After overflow the queued BFS prefix still contains shortest paths.
            // Finish matching it, but never expand past a skipped node.
            if !search.truncated {
                node.value.visit_gc_children(None, &mut |v| {
                    search.push(v, Some(cursor - 1), node.root, limit)
                });
            }
        }
        if search.truncated { results.push("Truncated".into()); }
        results
    })
}
