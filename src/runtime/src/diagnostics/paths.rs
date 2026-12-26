//! On-demand forward search from GC roots. Only owned diagnostic data escapes the pause.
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

pub(crate) struct RetentionAssembly {
    pub context: ContextId,
    pub assembly: AssemblyId,
    pub name: String,
    pub package: Option<String>,
    pub version: Option<String>,
}

impl RetentionAssembly {
    fn capture(ctx: &VmContext, assembly: AssemblyId) -> Self {
        let loader = ctx.loader();
        // The pause keeps every published edge's owner and target registered.
        let context = loader.assembly_context(assembly).expect("registered private assembly");
        let module = loader.assembly_module(assembly);
        let imports = module.as_ref().and_then(|m| m.private.as_ref()).map(|p| &p.imports);
        Self {
            context, assembly, name: loader.context_name(context).unwrap_or_default(),
            package: imports.and_then(|i| i.package.clone()),
            version: imports.and_then(|i| i.version.clone()),
        }
    }
}

impl std::fmt::Display for RetentionAssembly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[context={}, assembly={}] name={:?}", self.context.0, self.assembly.0, self.name)?;
        if let Some(package) = &self.package { write!(f, " package={package:?}")?; }
        if let Some(version) = &self.version { write!(f, " version={version:?}")?; }
        Ok(())
    }
}

pub(crate) struct RetentionStep {
    pub kind: &'static str,
    pub name: String,
    location: Location,
    pub source: Option<Box<RetentionAssembly>>,
    pub target: Option<Box<RetentionAssembly>>,
}

// Keep the field boundary in the owned qualified name. No second copy of
// the names or VM descriptor needs to survive the pause.
enum Location {
    Field(usize),
    Element(usize),
    Other,
}

impl RetentionStep {
    fn plain(kind: &'static str, name: String) -> Self {
        Self { kind, name, location: Location::Other, source: None, target: None }
    }

    fn static_field(name: String) -> Self {
        let location = crate::metadata::declaration_owner_name(&name)
            .map_or(Location::Other, |owner| Location::Field(owner.len()));
        Self { location, ..Self::plain("StaticField", name) }
    }

    pub(crate) fn type_and_field(&self) -> (&str, &str) {
        match self.location {
            Location::Field(dot) => (&self.name[..dot], &self.name[dot + 1..]),
            _ if self.kind == "Object" => (&self.name, ""),
            _ => ("", ""),
        }
    }

    pub(crate) fn array_index(&self) -> i64 {
        match self.location {
            Location::Element(index) => index as i64,
            _ => -1,
        }
    }

    fn text(&self) -> String {
        match (&self.source, &self.target) {
            (Some(source), Some(target)) => format!("dependency {} from {source} to {target}", self.name),
            (Some(source), _) => format!("StaticField {} {source}", self.name),
            _ if self.kind == "StaticField" && !self.name.is_empty() => format!("StaticField {}", self.name),
            _ if self.name.is_empty() => self.kind.into(),
            _ => self.name.clone(),
        }
    }
}

impl PrivateEdge {
    fn describe(&self, ctx: &VmContext) -> RetentionStep {
        let step = match self.target {
            Some(_) => RetentionStep::plain("Dependency", self.name.clone()),
            None => RetentionStep::static_field(self.name.clone()),
        };
        RetentionStep {
            source: Some(Box::new(RetentionAssembly::capture(ctx, self.source))),
            target: self.target.map(|id| Box::new(RetentionAssembly::capture(ctx, id))),
            ..step
        }
    }
}

// Static aliases and matching frames share the same tail during the pause.
pub(crate) struct PathGroup {
    pub roots: Vec<RetentionStep>,
    pub tail: Vec<RetentionStep>,
    pub reason: String,
}

#[derive(Default)]
pub(crate) struct RetentionReport {
    pub groups: Vec<PathGroup>,
    pub truncated: bool,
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
    ) -> PathGroup {
        let mut node = self.queue[index];
        let mut path = vec![label(node.value, None)];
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
                .map(RetentionStep::static_field).collect::<Vec<_>>()
        } else if self.per_root && node.root == RootKind::StackFrame {
            pause.retaining_frames(node.origin, limit).into_iter()
                .map(|name| RetentionStep::plain("StackFrame", name)).collect()
        } else { Vec::new() };
        if node.root == RootKind::StaticField {
            if let Some(labels) = node.value.gc_block().and_then(|b| self.static_roots.get(&b.addr())) {
                names.extend(labels.iter().take(limit - names.len()).map(|edge| edge.describe(ctx)));
            }
        }
        if names.is_empty() {
            let kind = match node.root {
                RootKind::StaticField => "StaticField",
                RootKind::StackFrame => "StackFrame",
                RootKind::Pinned => "Pinned",
            };
            names.push(RetentionStep::plain(kind, String::new()));
        }
        path.reverse();
        PathGroup { roots: names, tail: path, reason }
    }
}

fn label(value: Value, child: Option<Value>) -> RetentionStep {
    let target = child.and_then(|v| v.gc_block()).map(|b| b.addr());
    let matches = |v: &Value| v.gc_block().is_some_and(|b| Some(b.addr()) == target);
    match value {
        Value::Object(obj) | Value::BoxedStruct(obj) => {
            let object = obj.borrow();
            let td = &object.type_desc;
            if target.is_some() {
                for (slot, field) in td.fields.iter().enumerate() {
                    if matches(&object.field_value(slot)) {
                        return RetentionStep {
                            location: Location::Field(td.name.len()),
                            ..RetentionStep::plain("Field", format!("{}.{}", td.name, field.name))
                        };
                    }
                }
            }
            RetentionStep::plain("Object", td.name.clone())
        }
        Value::Array(array) => {
            let array = array.borrow();
            let mut index = None;
            array.visit_elem_refs(0, array.len(), |i, v| {
                if index.is_none() && matches(v) {
                    index = Some(i);
                }
            });
            match index {
                Some(i) => RetentionStep {
                    location: Location::Element(i),
                    ..RetentionStep::plain("Array", format!("Array[{i}]"))
                },
                None => RetentionStep::plain("Array", "Array".into()),
            }
        }
        Value::InterfaceRef(_) => RetentionStep::plain("Interface", String::new()),
        Value::Closure(_) => RetentionStep::plain("Closure", String::new()),
        _ => unreachable!("only traversable blocks enter the queue"),
    }
}

pub(crate) fn unload_path(ctx: &VmContext, id: ContextId, limit: usize) -> Vec<String> {
    let report = search_paths(ctx, Target::Context(id), limit, None);
    let Some(group) = report.groups.first() else {
        return if report.truncated { vec!["Truncated".into()] } else { Vec::new() };
    };
    let mut steps: Vec<_> = group.roots.iter().chain(&group.tail).map(RetentionStep::text).collect();
    steps.push(group.reason.clone());
    steps
}

/// One shortest path for each root, including distinct static aliases.
/// Keep the existing single-path API's flat, per-hop result unchanged.
pub(crate) fn unload_paths(ctx: &VmContext, id: ContextId, limit: usize, paths: usize) -> Vec<String> {
    let report = unload_report(ctx, id, limit, paths);
    let mut lines = Vec::new();
    for group in report.groups {
        let mut tail: Vec<_> = group.tail.iter().map(RetentionStep::text).collect();
        tail.push(group.reason);
        let suffix = tail.join(" -> ");
        lines.extend(group.roots.iter().map(|root| format!("{} -> {suffix}", root.text())));
    }
    if report.truncated { lines.push("Truncated".into()); }
    lines
}

pub(crate) fn unload_report(ctx: &VmContext, id: ContextId, limit: usize, paths: usize) -> RetentionReport {
    search_paths(ctx, Target::Context(id), limit, Some(paths))
}

pub(crate) fn retention_report(ctx: &VmContext, weak: &crate::gc::WeakRef, limit: usize, paths: usize) -> RetentionReport {
    search_paths(ctx, Target::Weak(weak), limit, Some(paths))
}

enum Target<'a> {
    Context(ContextId),
    Weak(&'a crate::gc::WeakRef),
}

fn search_paths(ctx: &VmContext, target: Target<'_>, limit: usize, paths: Option<usize>) -> RetentionReport {
    super::with_heap_pause(ctx, |pause| {
        // A weak handle may expire while waiting for another collector to finish.
        let (context, address) = match target {
            Target::Context(id) => (Some(id), None),
            Target::Weak(weak) => match ctx.heap().weak_target_address(weak) {
                Some(addr) => (None, Some(addr)),
                None => return RetentionReport::default(),
            },
        };
        let Some(snapshot) = ctx.loader().retention_snapshot(context) else { return RetentionReport::default() };
        let mut search = Search { per_root: paths.is_some(), ..Default::default() };
        let mut report = RetentionReport::default();
        let mut remaining = paths.unwrap_or(1);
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
            let mut reason = None;
            if address.is_some_and(|addr| node.value.gc_block().is_some_and(|b| b.addr() == addr)) {
                reason = Some("Target".to_owned());
            } else if let Value::Object(obj) | Value::BoxedStruct(obj) = node.value {
                snapshot.visit_retainers(&obj.borrow(), |owner, kind| {
                    if Some(owner) == context {
                        reason = Some(format!("{kind:?}"));
                        return;
                    }
                    let Some(fields) = conditional.get(&owner) else { return };
                    if !search.truncated && activated.insert((node.origin, node.root, owner)) {
                        search.follow_statics(cursor - 1, fields, limit);
                    }
                });
            }
            if let Some(reason) = reason {
                let room = if search.per_root { remaining.saturating_add(1) } else { 1 };
                let mut group = search.describe(ctx, pause, cursor - 1, reason, room);
                report.truncated = group.roots.len() > remaining;
                group.roots.truncate(remaining);
                if !group.roots.is_empty() {
                    remaining -= group.roots.len();
                    report.groups.push(group);
                }
                if report.truncated || !search.per_root { return report; }
                search.found.insert((node.origin, node.root));
                continue;
            }
            // After overflow the queued BFS prefix still contains shortest paths.
            // Finish matching it, but never expand past a skipped node.
            if !search.truncated {
                node.value.visit_gc_children(None, &mut |v| {
                    search.push(v, Some(cursor - 1), node.root, limit)
                });
            }
        }
        report.truncated = search.truncated;
        report
    })
}
