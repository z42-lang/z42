//! Runtime architectural invariants (no numeric baseline file).
//!
//! Enforces structural boundaries across `src/` and component crates (`crates/z42-*`):
//! 1. `src/` root contains only crate entry files (`cli.rs`, `lib.rs`, `main.rs`).
//! 2. Layered module boundaries: forbidden reverse/cyclic edges (`FORBIDDEN_RULES`) must stay absent.
//! 3. Interop domain API: no legacy `interop::exports` paths.
//! 4. C ABI layout & header parity: every production `no_mangle` across Core, backends, and
//!    independent native modules uses `#[unsafe(no_mangle)]` and starts with `z42_`; Core public
//!    `z42_*` symbols live in `src/<domain>/ffi.rs` and backend entries in `component.rs`, matching
//!    `include/{z42_abi,z42_host,z42_native,z42_components}.h` 1:1; independent native modules stay
//!    decoupled from Core and export only `<crate_prefix>_*` symbols.
//!
//! 5. Central VM state is borrowed through accessors, with named exceptions for existing fields.
//!
//! See `docs/internals/src/runtime/module-boundaries.md`.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{Attribute, Expr, Meta, UseTree, Visibility};

/// The core crate's top-level modules; the first segment after the crate root names one.
const CORE_MODULES: &[&str] = &[
    "cli", "components", "config", "corelib", "diagnostics", "exec", "gc", "host", "interop", "loader",
    "metadata", "object", "pal", "tasks", "threads", "vm",
];
/// Tier 2 pure C-ABI component crates (export `z42_<name>_init` in `component.rs`, decoupled from Core & z42-zpkg).
const BACKENDS: &[&str] = &["z42-interp", "z42-jit", "z42-aot", "z42-profiler", "z42-debugger"];
/// Tier 3 independent C-ABI native module crates (must stay completely decoupled from `z42` Core).
const NATIVE_MODULES: &[&str] = &["z42-compression", "z42-repl", "z42-crypto"];

struct ForbiddenRule {
    owners: &'static [&'static str],
    targets: &'static [&'static str],
    reason: &'static str,
}

/// Static directional layer boundaries. Enforced on every production file without any baseline file.
const FORBIDDEN_RULES: &[ForbiddenRule] = &[
    ForbiddenRule {
        owners: &["pal"],
        targets: &[
            "cli", "components", "config", "corelib", "diagnostics", "exec", "gc", "host",
            "interop", "loader", "metadata", "object", "tasks", "threads", "vm", "z42-zpkg",
        ],
        reason: "pal is a leaf platform abstraction layer",
    },
    ForbiddenRule {
        owners: &["gc", "object", "metadata"],
        targets: &[
            "exec", "tasks", "vm", "loader", "corelib", "components", "host", "interop",
            "diagnostics", "threads", "config", "cli",
        ],
        reason: "representation, GC, and metadata sit below execution, VM, and hosting layers",
    },
    ForbiddenRule {
        owners: &["gc", "object"],
        targets: &["metadata"],
        reason: "object representation and GC sit below metadata (use narrow traits/tokens instead)",
    },
    ForbiddenRule {
        owners: &["loader"],
        targets: &[
            "interop", "components", "diagnostics", "exec", "tasks", "vm", "corelib", "host", "threads", "cli",
        ],
        reason: "loader provides pure code/package loading and notifies observers via narrow traits",
    },
    ForbiddenRule {
        owners: &["exec", "tasks", "threads"],
        targets: &["diagnostics", "corelib", "components", "host", "interop", "loader", "cli"],
        reason: "exec, tasks, and threads stay decoupled from diagnostics, builtins, loader, and hosting",
    },
    ForbiddenRule {
        owners: &["threads"],
        targets: &["exec", "tasks"],
        reason: "threads coordinates safepoints/mutators without reaching into exec or tasks",
    },
    ForbiddenRule {
        owners: &["host"],
        targets: &["components"],
        reason: "ordinary host surfaces delegate to vm rather than exposing component management",
    },
    ForbiddenRule {
        owners: &["components"],
        targets: &["host", "corelib", "interop"],
        reason: "components bridge talks to vm directly and stays independent of host/corelib/interop",
    },
    ForbiddenRule {
        owners: &["interop"],
        targets: &["corelib", "components", "host"],
        reason: "interop is a generic native registry/marshaling layer independent of corelib/components/host",
    },
    ForbiddenRule {
        owners: &["corelib"],
        targets: &["components", "host", "interop"],
        reason: "corelib builtins use injected VM services instead of reaching into components/host/interop",
    },
    ForbiddenRule {
        owners: BACKENDS,
        targets: &[
            "cli", "components", "config", "corelib", "diagnostics", "exec", "gc", "host",
            "interop", "loader", "metadata", "object", "pal", "tasks", "threads", "vm", "z42-zpkg",
        ],
        reason: "pure C-ABI component backends communicate with Core strictly over z42-abi",
    },
    ForbiddenRule {
        owners: NATIVE_MODULES,
        targets: &[
            "cli", "components", "config", "corelib", "diagnostics", "exec", "gc", "host",
            "interop", "loader", "metadata", "object", "pal", "tasks", "threads", "vm", "z42-zpkg",
        ],
        reason: "Tier 3 independent native modules communicate with Core strictly over C ABI",
    },
    ForbiddenRule {
        owners: &[
            "components", "config", "corelib", "diagnostics", "exec", "gc", "host", "interop",
            "loader", "metadata", "object", "pal", "tasks", "threads", "vm",
            "z42-interp", "z42-jit", "z42-aot", "z42-profiler", "z42-debugger",
        ],
        targets: &["cli"],
        reason: "cli is a top-level process entry point only",
    },
];

/// A `#[no_mangle]` / `#[unsafe(no_mangle)]` production function.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CExport {
    name: String,
    public: bool,
    unsafe_attr: bool,
}

/// What the production code of one file names and declares.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FileRefs {
    exposed_state: BTreeSet<String>,
    /// Concrete backends are not dependencies of shared execution semantics.
    backends: BTreeSet<String>,
    /// Core modules (and `z42-zpkg`) named through crate paths.
    modules: BTreeSet<String>,
    /// Production `no_mangle` functions exported from this file.
    c_exports: Vec<CExport>,
    /// Public glob re-exports (`pub use ...::*`) found in production code.
    wildcard_pub_use: Vec<String>,
}

/// The module, `root`, backend, or independent native module crate that owns a source file.
fn owner_of(rel: &str) -> &'static str {
    if let Some(b) = backend_of(rel) {
        return b;
    }
    if let Some(m) = native_module_of(rel) {
        return m;
    }
    let first = rel.strip_prefix("src/").and_then(|rest| rest.split('/').next()).unwrap_or("");
    let module = first.strip_suffix(".rs").unwrap_or(first);
    CORE_MODULES.iter().find(|m| **m == module).copied().unwrap_or("root")
}

/// Test sources are not production code: `<mod>_tests.rs`, `tests.rs`, and anything under a
/// `tests/` or `<mod>_tests/` directory.
fn is_test_file(rel: &str) -> bool {
    let stem = rel.rsplit('/').next().unwrap_or("").trim_end_matches(".rs");
    stem.ends_with("_tests") || stem == "tests" || rel.split('/').any(|c| c == "tests" || c.ends_with("_tests"))
}

fn backend_of(rel: &str) -> Option<&'static str> {
    let name = rel.strip_prefix("crates/")?.split('/').next()?;
    BACKENDS.iter().find(|b| **b == name).copied()
}

fn native_module_of(rel: &str) -> Option<&'static str> {
    let name = rel.strip_prefix("crates/")?.split('/').next()?;
    NATIVE_MODULES.iter().find(|m| **m == name).copied()
}

/// How a file names the core.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The core crate: `crate` and the `extern crate self as z42` alias name Core.
    Core,
    /// A pure C-ABI backend crate: `crate::*` is local, only `z42::*` names Core.
    Backend,
    /// An independent Tier 3 native module crate: any `z42::<module>` reference is forbidden.
    NativeModule,
    /// `src/main.rs` is a bin of its own: its `crate::` names nothing of the core.
    Bin,
}

impl Kind {
    fn of(rel: &str) -> Option<Kind> {
        if backend_of(rel).is_some() {
            return Some(Kind::Backend);
        }
        if native_module_of(rel).is_some() {
            return Some(Kind::NativeModule);
        }
        match rel {
            "src/main.rs" => Some(Kind::Bin),
            _ if rel.starts_with("src/") => Some(Kind::Core),
            _ => None,
        }
    }

    /// The owner a path's two leading segments name, when they name a module of the core.
    fn target(&self, [root, second]: [&str; 2]) -> Option<&'static str> {
        let names_core = match self {
            Kind::Core => matches!(root, "crate" | "z42"),
            Kind::Backend | Kind::NativeModule => root == "z42",
            Kind::Bin => false,
        };
        if !names_core {
            return None;
        }
        if let Some(m) = CORE_MODULES.iter().find(|m| **m == second) {
            return Some(m);
        }
        match second {
            "zpkg" => Some("z42-zpkg"),
            _ => None,
        }
    }
}

/// Scan one source file. `rel` is relative to the runtime directory.
fn scan_source(rel: &str, src: &str) -> FileRefs {
    scan_with_imports(rel, src, &[])
}

fn scan_with_imports(rel: &str, src: &str, imports: &[Import]) -> FileRefs {
    let file = syn::parse_file(src).unwrap_or_else(|e| panic!("architecture: cannot parse `{rel}`: {e}"));
    let mut c = Collector {
        imports,
        kind: Kind::of(rel).unwrap_or(Kind::Core),
        // Conventional Rust module paths: foo.rs and foo/mod.rs have equal depth.
        depth: rel.strip_prefix("src/").map_or(0, |file| {
            if file == "lib.rs" { 0 } else { file.strip_suffix("/mod.rs").unwrap_or(file).split('/').count() }
        }),
        in_scheduler: rel.starts_with("src/tasks/task_sched/"),
        refs: FileRefs::default(),
    };
    c.visit_file(&file);
    c.refs
}

/// Every production source under `root` (the runtime directory), ordered by path.
fn scan_tree(root: &Path) -> Vec<(String, FileRefs)> {
    let lib = std::fs::read_to_string(root.join("src/lib.rs")).expect("read Core root");
    let imports = root_imports(&lib);
    let mut files = Vec::new();
    for dir in std::iter::once(root.join("src"))
        .chain(BACKENDS.iter().map(|b| root.join("crates").join(b).join("src")))
        .chain(NATIVE_MODULES.iter().map(|m| root.join("crates").join(m).join("src")))
    {
        walk_rs(&dir, &mut files);
    }
    files.sort();
    files.into_iter().filter_map(|path| {
        let rel = path.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
        if is_test_file(&rel) {
            return None;
        }
        let src = std::fs::read_to_string(&path).ok()?;
        let refs = scan_with_imports(&rel, &src, &imports);
        Some((rel, refs))
    }).collect()
}

fn walk_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_rs(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Attributes of an item node of any kind; `Verbatim` nodes carry none.
macro_rules! item_attrs {
    ($enum:ident, $node:expr, [$($variant:ident),* $(,)?]) => {
        match $node { $(syn::$enum::$variant(it) => &it.attrs,)* _ => &[] }
    };
}

fn item_attrs(i: &syn::Item) -> &[Attribute] {
    item_attrs!(Item, i, [
        Const, Enum, ExternCrate, Fn, ForeignMod, Impl, Macro, Mod, Static, Struct, Trait, TraitAlias, Type, Union, Use,
    ])
}

struct Collector<'a> {
    imports: &'a [Import],
    kind: Kind,
    depth: usize,
    in_scheduler: bool,
    refs: FileRefs,
}

impl Collector<'_> {
    fn note(&mut self, path: &[String]) {
        // Only paths that climb all the way to the crate root name core
        // domains. A sibling called "vm" can be an unrelated local module.
        let parents = path.iter().take_while(|segment| segment.as_str() == "super").count();
        if self.kind == Kind::Core && parents > 0 && parents == self.depth {
            let mut absolute = vec!["crate".to_owned()];
            absolute.extend_from_slice(&path[parents..]);
            self.note(&absolute);
            return;
        }
        if self.kind == Kind::Core && !self.imports.is_empty() {
            self.note_root(path, &mut Vec::new());
        } else {
            self.note_direct(path);
        }
    }

    // Follow only explicit root bindings. Preserve the suffix for paths such as
    // crate::engine::jit_rt, and consider every non-test cfg alternative.
    fn note_root(&mut self, path: &[String], seen: &mut Vec<String>) {
        self.note_direct(path);
        let [root, name, suffix @ ..] = path else { return };
        if root != "crate" && root != "z42" { return; }
        if seen.contains(name) { return; }
        for import in self.imports {
            if import.binding.as_ref() != Some(name) { continue; }
            seen.push(name.clone());
            let mut expanded = import.path.clone();
            expanded.extend_from_slice(suffix);
            self.note_root(&expanded, seen);
            seen.pop();
        }
    }

    fn note_direct(&mut self, path: &[String]) {
        match path.first().map(String::as_str) {
            Some("z42_interp") => { self.refs.backends.insert("interp".into()); }
            Some("z42_jit") => { self.refs.backends.insert("jit_rt".into()); }
            Some("z42_aot") => { self.refs.backends.insert("aot_rt".into()); }
            _ => {}
        }
        let [root, domain, ..] = path else { return };
        // Scheduler children may import the VM types through their parent.
        if self.in_scheduler && root == "super" && matches!(domain.as_str(), "VmContext" | "VmCore") {
            self.refs.modules.insert("vm".into());
        }
        if matches!(root.as_str(), "crate" | "z42" | "super" | "self") {
            // A nested implementation can reach exec through repeated super segments.
            let mut relative = path[1..].iter().skip_while(|s| s.as_str() == "super");
            let leaf = match relative.next() {
                Some(name) if name == "exec" => relative.next(),
                name => name,
            };
            if let Some(name) = leaf.filter(|s| matches!(s.as_str(), "interp" | "jit_rt" | "aot_rt")) {
                self.refs.backends.insert(name.clone());
            }
        }
        if let Some(t) = self.kind.target([root, domain]) {
            self.refs.modules.insert(t.to_owned());
        }
    }

    /// Macro bodies expose literal path heads as token sequences.
    fn scan_tokens(&mut self, tokens: &TokenStream) {
        let trees: Vec<TokenTree> = tokens.clone().into_iter().collect();
        let mut consumed = 0;
        for (i, tree) in trees.iter().enumerate() {
            if i < consumed { continue; }
            match tree {
                TokenTree::Group(g) => self.scan_tokens(&g.stream()),
                TokenTree::Ident(id) if id == "crate" || id == "z42" || id == "super"
                    || id == "self" || id == "z42_interp" || id == "z42_jit" || id == "z42_aot" => {
                    let colon = |t: Option<&TokenTree>| matches!(t, Some(TokenTree::Punct(p)) if p.as_char() == ':');
                    let mut path = vec![id.to_string()];
                    let mut j = i + 1;
                    while colon(trees.get(j)) && colon(trees.get(j + 1)) {
                        match trees.get(j + 2) {
                            Some(TokenTree::Ident(next)) => path.push(next.to_string()),
                            _ => break,
                        }
                        j += 3;
                    }
                    consumed = j;
                    self.note(&path);
                }
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Collector<'_> {
    fn visit_item(&mut self, i: &'ast syn::Item) {
        if !test_only(item_attrs(i)) {
            if let syn::Item::Fn(f) = i {
                if let Some(unsafe_attr) = no_mangle_attr(&f.attrs) {
                    self.refs.c_exports.push(CExport {
                        name: f.sig.ident.to_string(),
                        public: matches!(f.vis, Visibility::Public(_)),
                        unsafe_attr,
                    });
                }
            }
            visit::visit_item(self, i);
        }
    }

    fn visit_impl_item(&mut self, i: &'ast syn::ImplItem) {
        if !test_only(item_attrs!(ImplItem, i, [Const, Fn, Type, Macro])) {
            visit::visit_impl_item(self, i);
        }
    }

    fn visit_trait_item(&mut self, i: &'ast syn::TraitItem) {
        if !test_only(item_attrs!(TraitItem, i, [Const, Fn, Type, Macro])) {
            visit::visit_trait_item(self, i);
        }
    }

    fn visit_foreign_item(&mut self, i: &'ast syn::ForeignItem) {
        if !test_only(item_attrs!(ForeignItem, i, [Fn, Static, Type, Macro])) {
            visit::visit_foreign_item(self, i);
        }
    }

    fn visit_stmt(&mut self, s: &'ast syn::Stmt) {
        let attrs = match s {
            syn::Stmt::Local(l) => &l.attrs,
            syn::Stmt::Macro(m) => &m.attrs,
            syn::Stmt::Expr(Expr::Block(b), _) => &b.attrs,
            _ => return visit::visit_stmt(self, s),
        };
        if !test_only(attrs) {
            visit::visit_stmt(self, s);
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.depth += 1;
        visit::visit_item_mod(self, item);
        self.depth -= 1;
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        let name = item.ident.to_string();
        // Registry records must stay private even to the coordinating parent.
        let registry = self.in_scheduler && (name.ends_with("Registry") || name == "TimerDriver");
        let private_storage = registry || matches!(name.as_str(),
            "JitHead" | "ThreadExecState" | "ThreadDiagnosticsState");
        if matches!(self.kind, Kind::Core)
            && (private_storage || matches!(name.as_str(),
                "ThreadState" | "VmCore" | "VmContext" | "ThreadMetadataState" | "TypeQueries"
                | "TaskRuntime" | "ThreadLocalState"))
        {
            for (index, field) in item.fields.iter().enumerate() {
                if test_only(&field.attrs) {
                    continue;
                }
                let visibility = match &field.vis {
                    Visibility::Public(_) => "pub",
                    Visibility::Restricted(v) if v.path.is_ident("crate") => "pub(crate)",
                    Visibility::Restricted(v) if private_storage && !v.path.is_ident("self") => "restricted",
                    _ => continue,
                };
                let field = field.ident.as_ref().map_or_else(|| index.to_string(), ToString::to_string);
                self.refs.exposed_state.insert(format!("{visibility} {name}.{field}"));
            }
        }
        visit::visit_item_struct(self, item);
    }

    /// `use` trees are idents to the visitor, not paths: flatten them here.
    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        if matches!(u.vis, Visibility::Public(_)) {
            let mut globs = Vec::new();
            collect_globs(&u.tree, &mut Vec::new(), &mut globs);
            self.refs.wildcard_pub_use.extend(globs);
        }
        let mut paths = Vec::new();
        flatten_use(&u.tree, &mut Vec::new(), &mut paths);
        for import in &paths {
            self.note(&import.path);
        }
    }

    fn visit_path(&mut self, p: &'ast syn::Path) {
        let path: Vec<String> = p.segments.iter().map(|s| s.ident.to_string()).collect();
        self.note(&path);
        visit::visit_path(self, p);
    }

    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        self.visit_path(&m.path);
        self.scan_tokens(&m.tokens);
    }
}

/// Whether an item exists in test builds only. An attribute qualifies when it holds in test
/// builds and nowhere else: `test`, `all` with such an operand, or `any` whose operands are all
/// such or false. `not(test)` and feature gates do not qualify, so production code keeps counting.
fn test_only(attrs: &[Attribute]) -> bool {
    attrs.iter().filter_map(|a| match &a.meta {
        Meta::List(l) if l.path.is_ident("cfg") => Some(implies_test(&l.tokens)),
        _ => None,
    }).any(|holds| holds)
}

fn implies_test(tokens: &TokenStream) -> bool {
    let trees: Vec<TokenTree> = tokens.clone().into_iter().collect();
    let Some(TokenTree::Ident(head)) = trees.first() else { return false };
    if head == "test" {
        return true;
    }
    let Some(TokenTree::Group(group)) = trees.get(1) else { return false };
    let operands: Vec<bool> = split_commas(&group.stream()).iter().map(|t| implies_test(t)).collect();
    match head.to_string().as_str() {
        "all" => operands.iter().any(|o| *o),
        "any" => !operands.is_empty() && operands.iter().all(|o| *o),
        _ => false,
    }
}

/// Top-level comma-separated operands of a cfg list.
fn split_commas(tokens: &TokenStream) -> Vec<TokenStream> {
    let mut out = vec![TokenStream::new()];
    for tree in tokens.clone() {
        if matches!(&tree, TokenTree::Punct(p) if p.as_char() == ',') {
            out.push(TokenStream::new());
        } else {
            out.last_mut().unwrap().extend(std::iter::once(tree));
        }
    }
    out.into_iter().filter(|t| !t.is_empty()).collect()
}

struct Import {
    path: Vec<String>,
    binding: Option<String>,
}

fn root_imports(src: &str) -> Vec<Import> {
    let mut imports = Vec::new();
    for item in syn::parse_file(src).expect("parse Core root").items {
        if let syn::Item::Use(u) = item {
            if !test_only(&u.attrs) {
                flatten_use(&u.tree, &mut Vec::new(), &mut imports);
            }
        }
    }
    // Root-level "use vm::..." and "use self::vm::..." both name Core.
    // Ignore unrelated external crates and anonymous/glob imports.
    imports.retain_mut(|import| {
        if import.binding.is_none() { return false; }
        match import.path.first().map(String::as_str) {
            Some("crate" | "z42" | "z42_interp" | "z42_jit" | "z42_aot") => {}
            Some("self") => import.path[0] = "crate".into(),
            Some(name) if CORE_MODULES.contains(&name) || name == "zpkg" => {
                import.path.insert(0, "crate".into());
            }
            _ => return false,
        }
        true
    });
    imports
}

fn flatten_use(tree: &UseTree, prefix: &mut Vec<String>, out: &mut Vec<Import>) {
    match tree {
        UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            flatten_use(&p.tree, prefix, out);
            prefix.pop();
        }
        UseTree::Name(n) => leaf(prefix, &n.ident.to_string(), None, out),
        UseTree::Rename(r) => leaf(prefix, &r.ident.to_string(), Some(r.rename.to_string()), out),
        UseTree::Glob(_) => out.push(Import { path: prefix.clone(), binding: None }),
        UseTree::Group(g) => g.items.iter().for_each(|item| flatten_use(item, prefix, out)),
    }
}

fn leaf(prefix: &[String], name: &str, rename: Option<String>, out: &mut Vec<Import>) {
    let mut path = prefix.to_vec();
    if name != "self" {
        path.push(name.to_owned());
    }
    let binding = rename.or_else(|| path.last().cloned()).filter(|name| name != "_");
    out.push(Import { path, binding });
}

fn production() -> Vec<(String, FileRefs)> {
    scan_tree(Path::new(env!("CARGO_MANIFEST_DIR")))
}

fn check_forbidden_deps(files: &[(String, FileRefs)]) -> Vec<String> {
    let mut violations = Vec::new();
    for (rel, refs) in files {
        let owner = owner_of(rel);
        for backend in &refs.backends {
            // Shared execution and task modules must not depend on concrete backends.
            if (rel.starts_with("src/exec/") && !rel.starts_with(&format!("src/exec/{backend}/")))
                || rel.starts_with("src/tasks/")
            {
                violations.push(format!("{rel}: concrete backend dependency on {backend}"));
            }
        }
        for target in &refs.modules {
            if rel == "src/tasks/task_sched/scope.rs" && target == "vm" {
                violations.push(format!("{rel}: scope joins must only borrow heap and execution state"));
                continue;
            }
            if rel.starts_with("src/exec/interp/frame/") && target == "vm" {
                violations.push(format!("{rel}: interpreter frames must not depend on VM assembly"));
                continue;
            }
            if target == owner {
                continue;
            }
            for rule in FORBIDDEN_RULES {
                if rule.owners.contains(&owner) && rule.targets.contains(&target.as_str()) {
                    violations.push(format!("{rel}: `{owner}` -> `{target}` ({})", rule.reason));
                    break;
                }
            }
        }
    }
    violations
}

fn names(rel: &str, src: &str) -> Vec<String> {
    scan_source(rel, src).modules.into_iter().collect()
}

#[test]
fn paths_are_counted_wherever_the_syntax_tree_holds_them() {
    let src = r#"
        use crate::{exec::{Engine, ops}, gc::Heap};
        use crate::metadata::ids::func_table as func_table;
        use crate::zpkg::index::type_names;
        fn f(x: crate::object::Value, h: &crate::gc::Heap) -> crate::loader::Module { todo!() }
        pub(crate) fn g() { let _ = crate::exec::invoke(); let _ = crate::vm::VmContext::core(); }
        pub(crate) use z42::cli::run_from;
        macro_rules! m { () => { crate::corelib::x() }; }
        const K: usize = crate::config::N;
        fn h() { let _ = std::sync::Arc::new(crate::host::Z42_HOST_ABI_VERSION); }
        fn d() { /* crate::pal::fs::Vfs */ let _ = "crate::pal::fs::Vfs"; let _ = self::S; let _ = super::T; }
        #[doc = "crate::threads::x"] struct S;
    "#;
    assert_eq!(names("src/exec/ops/x.rs", src), [
        "cli", "config", "corelib", "exec", "gc", "host", "loader", "metadata", "object", "vm", "z42-zpkg",
    ]);
}

#[test]
fn relative_imports_reaching_the_core_root_obey_dependency_rules() {
    for file in ["src/gc/heap.rs", "src/gc/heap/mod.rs"] {
        let refs = scan_source(file, r#"
            use super::super::{vm::VmContext as Context, exec::Engine};
            fn f() { emit!(super::super::loader::Module); }
            mod nested {
                use super::super::super::host;
                use super::super::diagnostics;
            }
            use super::object;
            fn local() { emit!(super::vm::Local); }
            #[cfg(test)] use super::super::threads;
        "#);
        assert_eq!(refs.modules.into_iter().collect::<Vec<_>>(), ["exec", "host", "loader", "vm"]);
    }
    let file = "src/loader/mod.rs";
    let refs = scan_source(file, "use super::vm as state;");
    assert_eq!(check_forbidden_deps(&[(file.to_owned(), refs)]).len(), 1);
    assert!(names("src/gc/heap.rs", "use super::vm::Local;").is_empty());
    assert!(names("src/main.rs", "mod inner { use super::vm; }").is_empty());
}

#[test]
fn core_root_imports_do_not_hide_cross_file_dependencies() {
    let root = r#"
        pub(crate) use crate::{vm::{self as machine, VmContext}, exec as engine};
        use self::machine as runtime;
        use vm::VmCore as State;
        use z42_interp as planner;
        use crate::second as first;
        use crate::first as second;
        #[cfg(feature = "interp")] use crate::vm as selected;
        #[cfg(not(feature = "interp"))] use crate::gc as selected;
        #[cfg(test)] use crate::vm as tests_only;
        mod nested { pub use crate::vm as local; }
    "#;
    let imports = root_imports(root);
    let inspect = |rel: &str, src: &str| {
        let refs = scan_with_imports(rel, src, &imports);
        check_forbidden_deps(&[(rel.into(), refs)])
    };
    for (rel, src) in [
        ("src/gc/barrier.rs", "use crate::machine::VmContext;"),
        ("src/object/mod.rs", "fn f(_: &super::VmContext) {}"),
        ("src/metadata/mod.rs", "invoke!(z42::runtime::start());"),
        ("src/exec/ops/mod.rs", "use crate::engine::jit_rt::Frame;"),
        ("src/exec/ops/mod.rs", "use crate::planner::SuperInsn;"),
        ("src/gc/heap.rs", "use crate::State;"),
        ("src/gc/heap.rs", "use crate::selected::State;"),
    ] {
        assert!(!inspect(rel, src).is_empty(), "{src}");
    }
    for src in [
        "use crate::first::Thing;",
        "use crate::tests_only::Thing;",
        "use crate::local::Thing;",
        "use super::machine::Thing;",
        "use other::machine::Thing;",
    ] {
        assert!(inspect("src/gc/barrier.rs", src).is_empty(), "{src}");
    }
}

#[test]
fn vm_state_fields_stay_private_outside_named_exceptions() {
    let actual: BTreeSet<_> = production().into_iter()
        .flat_map(|(_, refs)| refs.exposed_state).collect();
    assert!(
        actual.is_empty(),
        "borrow VM state via domain accessors instead of exposing fields: {actual:?}"
    );
}

#[test]
fn state_field_check_tracks_visibility_and_ignores_test_only_fields() {
    let refs = scan_source("src/vm/mod.rs", r#"
        struct VmContext {
            pub core: Core,
            pub(in crate) extra: State,
            #[cfg(test)] pub(crate) fixture: Fixture,
            private: Hidden,
        }
        struct TypeQueries(pub(crate) Table);
        struct ThreadState { pub fatal: AtomicBool, private: Table }
        struct JitHead { pub(crate) exposed: AtomicU8, pub(super) tier: AtomicPtr<T> }
        struct ThreadExecState { pub(in crate::exec) pool: Pool, pub(self) local: State }
        #[cfg(test)] struct VmCore { pub debug: bool }
        struct Other { pub unrelated: u32 }
    "#);
    assert_eq!(refs.exposed_state, BTreeSet::from([
        "pub VmContext.core".to_owned(),
        "pub(crate) VmContext.extra".to_owned(),
        "pub(crate) TypeQueries.0".to_owned(),
        "pub ThreadState.fatal".to_owned(),
        "pub(crate) JitHead.exposed".to_owned(),
        "restricted JitHead.tier".to_owned(),
        "restricted ThreadExecState.pool".to_owned(),
    ]));
}

#[test]
fn scheduler_storage_is_private_even_to_the_parent_module() {
    let source = r#"
        struct FutureRegistry {
            pub(super) records: Table,
            pub(in crate::exec) next: AtomicU64,
            pub(self) local: Value,
            #[cfg(all(test, unix))] pub(crate) fixture: Fixture,
        }
        struct TimerDriver(pub(super) Queue);
        struct Wake { pub(super) task: Task }
    "#;
    let refs = scan_source("src/tasks/task_sched/future.rs", source);
    assert_eq!(refs.exposed_state, BTreeSet::from([
        "restricted FutureRegistry.records".to_owned(),
        "restricted FutureRegistry.next".to_owned(),
        "restricted TimerDriver.0".to_owned(),
    ]));
    assert!(scan_source("src/metadata/future.rs", source).exposed_state.is_empty());
}

#[test]
fn forbidden_module_dependencies_are_absent() {
    let violations = check_forbidden_deps(&production());
    assert!(
        violations.is_empty(),
        "forbidden runtime layer dependencies (docs/internals/src/runtime/module-boundaries.md):\n  {}",
        violations.join("\n  ")
    );
}

#[test]
fn forbidden_dependency_rule_catches_reverse_edges() {
    let files = [
        ("src/object/bad.rs", "use crate::metadata::TypeTable;"),
        ("src/pal/bad.rs", "use crate::object::Value;"),
        ("src/components/bad.rs", "use crate::host::HostSession;"),
        ("src/loader/bad.rs", "use crate::diagnostics::RuntimeEvent;"),
        ("crates/z42-jit/src/bad.rs", "use z42::vm::VmContext;"),
        ("crates/z42-compression/src/bad.rs", "use z42::vm::VmContext;"),
        ("src/object/ok.rs", "use crate::gc::Heap;"),
        ("src/exec/ok.rs", "use crate::metadata::Function;"),
    ]
    .map(|(rel, src)| (rel.to_owned(), scan_source(rel, src)));
    let violations = check_forbidden_deps(&files);
    assert_eq!(violations.len(), 6, "unexpected violations: {violations:?}");
    assert!(violations.iter().any(|v| v.starts_with("src/object/bad.rs: `object` -> `metadata`")));
    assert!(violations.iter().any(|v| v.starts_with("src/pal/bad.rs: `pal` -> `object`")));
    assert!(violations.iter().any(|v| v.starts_with("src/components/bad.rs: `components` -> `host`")));
    assert!(violations.iter().any(|v| v.starts_with("src/loader/bad.rs: `loader` -> `diagnostics`")));
    assert!(violations.iter().any(|v| v.starts_with("crates/z42-jit/src/bad.rs: `z42-jit` -> `vm`")));
    assert!(violations.iter().any(|v| v.starts_with("crates/z42-compression/src/bad.rs: `z42-compression` -> `vm`")));
}

#[test]
fn execution_dependencies_include_macro_paths_and_arguments() {
    let rel = "src/exec/probe.rs";
    for (src, target) in [
        ("use crate::host::LoadedProgram;", "host"),
        ("use crate::{loader::LoaderState as L};", "loader"),
        ("fn f() { emit!(crate::diagnostics::RuntimeEvent); }", "diagnostics"),
        ("fn f() { crate::host::trace!(); }", "host"),
        ("fn f() { z42::diagnostics::event!(); }", "diagnostics"),
    ] {
        let violations = check_forbidden_deps(&[(rel.to_owned(), scan_source(rel, src))]);
        assert_eq!(violations.len(), 1, "expected one forbidden dependency in {src}: {violations:?}");
        assert!(violations[0].starts_with(&format!("{rel}: `exec` -> `{target}`")), "{violations:?}");
    }
    let allowed = r#"
        use crate::vm::VmContext;
        fn f() { crate::exec::probe!(crate::metadata::Function); }
        #[cfg(test)] fn test_only() { crate::host::trace!(); }
    "#;
    assert_eq!(names(rel, allowed), ["exec", "metadata", "vm"]);
    assert!(check_forbidden_deps(&[(rel.to_owned(), scan_source(rel, allowed))]).is_empty());
}

#[test]
fn test_only_items_are_not_production_code() {
    let src = r#"
        #[cfg(test)] use crate::gc::Heap;
        #[cfg(all(test, feature = "jit"))] mod t { use crate::exec::Engine; }
        #[cfg(any(test, feature = "jit-test-support"))] fn a() { crate::vm::x(); }
        #[cfg(not(test))] fn b() { crate::loader::y(); }
        #[cfg(feature = "net")] fn c() { crate::pal::z(); }
        #[cfg(z42_jit_supported)] fn d() { crate::config::w(); }
        impl S {
            #[cfg(test)] fn t(&self) { crate::gc::Heap::new(); }
            #[cfg(all(test, feature = "interp"))] const P: crate::gc::Heap = crate::gc::Heap::NONE;
            #[cfg(not(test))] fn p(&self) { crate::diagnostics::q(); }
        }
    "#;
    assert_eq!(names("src/exec/x.rs", src), ["config", "diagnostics", "loader", "pal", "vm"]);
}

#[test]
fn backends_and_the_launcher_name_the_core_by_their_own_rules() {
    // Pure C ABI engine crates (`z42-jit`, `z42-interp`) have no Core `crate::` rebinding;
    // their own `crate::exec` / `crate::metadata` modules are local, only `z42::*` names Core.
    let src = "use crate::jit::compile::state::JitRuntime; use crate::exec::ops::scalar;
               fn f() { crate::metadata::Function::new(); z42::object::Value::Null; crate::jit::helpers::call::jit_call(); }";
    assert_eq!(names("crates/z42-jit/src/jit/x.rs", src), ["object"]);
    assert_eq!(names("crates/z42-interp/src/exec/x.rs", src), ["object"]);
    let debugger = "use z42::components::bridge; use crate::debugger::x; use crate::metadata::Function;";
    assert_eq!(owner_of("crates/z42-debugger/src/component.rs"), "z42-debugger");
    assert_eq!(names("crates/z42-debugger/src/component.rs", debugger), ["components"]);
    let launcher = "fn f() { crate::vm::x(); z42::gc::Heap::new(); }";
    assert!(names("src/main.rs", launcher).is_empty());
}

#[test]
fn runtime_source_root_contains_only_entry_files() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files: Vec<_> = src.read_dir().unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "rs"))
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    files.sort();
    assert_eq!(files, ["cli.rs", "lib.rs", "main.rs"]);
    assert_eq!(owner_of("src/cli.rs"), "cli");
}

/// Returns `Some(true)` for `#[unsafe(no_mangle)]`, `Some(false)` for legacy `#[no_mangle]`.
fn no_mangle_attr(attrs: &[Attribute]) -> Option<bool> {
    for attr in attrs {
        match &attr.meta {
            Meta::Path(p) if p.is_ident("no_mangle") => return Some(false),
            Meta::List(l) if l.path.is_ident("unsafe") && l.tokens.to_string().trim() == "no_mangle" => {
                return Some(true);
            }
            _ => {}
        }
    }
    None
}

/// Core/component C headers whose `z42_*` function declarations must match production exports 1:1.
const CORE_C_HEADERS: &[&str] = &["z42_abi.h", "z42_host.h", "z42_native.h", "z42_components.h"];
/// Private `z42_*` adapter entry points that are intentionally omitted from public C headers.
const INTERNAL_C_EXPORTS: &[(&str, &str)] = &[
    ("src/cli.rs", "z42_main_v1"),
    ("src/host/ffi.rs", "z42_web_breakpoint"),
    ("src/host/ffi.rs", "z42_web_set_clock"),
    ("src/host/ffi.rs", "z42_web_open"),
    ("src/host/ffi.rs", "z42_web_alloc"),
    ("src/host/ffi.rs", "z42_web_free"),
    ("src/host/ffi.rs", "z42_web_asset"),
    ("src/host/ffi.rs", "z42_web_set_random"),
];

fn strip_c_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn parse_header_z42_fns(src: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let clean = strip_c_comments(src);
    for line in clean.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("typedef ") {
            continue;
        }
        let mut rest = trimmed;
        while let Some(pos) = rest.find("z42_") {
            let tail = &rest[pos..];
            let end = tail
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(tail.len());
            let name = &tail[..end];
            if tail[end..].starts_with('(') {
                out.insert(name.to_owned());
            }
            rest = &tail[end..];
        }
    }
    out
}

fn collect_globs(tree: &UseTree, prefix: &mut Vec<String>, out: &mut Vec<String>) {
    match tree {
        UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            collect_globs(&p.tree, prefix, out);
            prefix.pop();
        }
        UseTree::Glob(_) => out.push(format!("{}::*", prefix.join("::"))),
        UseTree::Group(g) => g.items.iter().for_each(|item| collect_globs(item, prefix, out)),
        UseTree::Name(_) | UseTree::Rename(_) => {}
    }
}

#[test]
fn wildcard_public_reexports_are_absent() {
    let offenders: Vec<String> = production()
        .into_iter()
        .flat_map(|(rel, refs)| {
            refs.wildcard_pub_use
                .into_iter()
                .map(move |glob| format!("{rel}: pub use {glob}"))
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "Runtime workspace production modules must name public re-exports explicitly (no `pub use ...::*`): {offenders:?}"
    );
}

#[test]
fn wildcard_pub_use_scanner_catches_globs() {
    let src = r#"
        pub use inner::*;
        pub use a::{b, c::*};
        pub(crate) use crate_private::*;
        use local::*;
        #[cfg(test)]
        pub use test_only::*;
    "#;
    assert_eq!(
        scan_source("src/exec/mod.rs", src).wildcard_pub_use,
        vec!["inner::*", "a::c::*"]
    );
}

#[test]
fn c_exports_follow_layout_and_match_headers() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = production();
    let mut legacy_attr = Vec::new();
    let mut unprefixed = Vec::new();
    let mut misplaced = Vec::new();
    let mut bad_native_prefix = Vec::new();
    let mut rust_public = BTreeSet::new();
    let mut rust_private = BTreeSet::new();
    let mut native_exports: std::collections::BTreeMap<&str, BTreeSet<String>> =
        std::collections::BTreeMap::new();

    for (rel, refs) in &files {
        for export in &refs.c_exports {
            if !export.unsafe_attr {
                legacy_attr.push(format!("{rel}: {}", export.name));
            }
            if !export.name.starts_with("z42_") {
                unprefixed.push(format!("{rel}: {}", export.name));
                continue;
            }
            if let Some(native_crate) = native_module_of(rel) {
                let expected_prefix = format!("{}_", native_crate.replace('-', "_"));
                if !export.name.starts_with(&expected_prefix) {
                    bad_native_prefix.push(format!(
                        "{rel}: {} (expected `{expected_prefix}*`)",
                        export.name
                    ));
                }
                if export.public {
                    native_exports
                        .entry(native_crate)
                        .or_default()
                        .insert(export.name.clone());
                }
                continue;
            }
            if export.public {
                let valid_location = if rel.starts_with("src/") {
                    rel.ends_with("/ffi.rs") && rel.matches('/').count() == 2
                } else {
                    rel.ends_with("/component.rs")
                };
                if !valid_location {
                    misplaced.push(format!("{rel}: {}", export.name));
                }
                rust_public.insert(export.name.clone());
            } else {
                rust_private.insert((rel.as_str(), export.name.as_str()));
            }
        }
    }

    assert!(legacy_attr.is_empty(),
        "use `#[unsafe(no_mangle)]` on all production C exports: {legacy_attr:?}");
    assert!(unprefixed.is_empty(),
        "all production `no_mangle` exports across Core, backends, and native modules must start with `z42_`: {unprefixed:?}");
    assert!(bad_native_prefix.is_empty(),
        "Tier 3 native module exports must carry their crate prefix (`z42_<module>_*`): {bad_native_prefix:?}");
    assert!(misplaced.is_empty(),
        "public `z42_*` C exports must live in `src/<domain>/ffi.rs` or `<component>/component.rs`: {misplaced:?}");

    let expected_private: BTreeSet<_> = INTERNAL_C_EXPORTS.iter().copied().collect();
    assert_eq!(rust_private, expected_private,
        "private `z42_*` C exports must match INTERNAL_C_EXPORTS");

    let mut header_fns = BTreeSet::new();
    for header in CORE_C_HEADERS {
        let path = root.join("include").join(header);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        header_fns.extend(parse_header_z42_fns(&text));
    }
    assert_eq!(rust_public, header_fns,
        "public `z42_*` C exports must match declarations in {CORE_C_HEADERS:?}");

    for &native_crate in NATIVE_MODULES {
        let header_name = format!("{}.h", native_crate.replace('-', "_"));
        let path = root.join("include").join(&header_name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        let declared = parse_header_z42_fns(&text);
        let exported = native_exports.remove(native_crate).unwrap_or_default();
        assert_eq!(
            exported, declared,
            "Tier 3 native module `{native_crate}` C exports must match declarations in include/{header_name}"
        );
    }
}

#[test]
fn c_export_scanner_distinguishes_attr_style_and_parses_headers() {
    let src = r#"
        #[unsafe(no_mangle)]
        pub extern "C" fn z42_ok() {}
        #[no_mangle]
        extern "C" fn z42_old() {}
        #[cfg(test)]
        #[no_mangle]
        pub extern "C" fn z42_ignored_in_tests() {}
    "#;
    assert_eq!(scan_source("src/host/ffi.rs", src).c_exports, vec![
        CExport { name: "z42_ok".to_owned(), public: true, unsafe_attr: true },
        CExport { name: "z42_old".to_owned(), public: false, unsafe_attr: false },
    ]);
    let header = r#"
        /* comment mentioning z42_not_real(void) */
        // line comment z42_also_not_real(void)
        #define Z42_MACRO(x) z42_macro_call(x)
        typedef void (*z42_cb_t)(void);
        Z42Error z42_type_last_error(void);
        Z42HostStatus z42_host_initialize(const Z42HostConfig* cfg);
    "#;
    let parsed: Vec<_> = parse_header_z42_fns(header).into_iter().collect();
    assert_eq!(parsed, vec!["z42_host_initialize", "z42_type_last_error"]);
}

#[test]
fn pure_cabi_crates_have_no_production_dependency_on_core() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for &krate in BACKENDS.iter().chain(NATIVE_MODULES.iter()) {
        let manifest = root.join("crates").join(krate).join("Cargo.toml");
        let text = std::fs::read_to_string(&manifest)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", manifest.display()));
        let mut in_prod_deps = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                in_prod_deps = trimmed == "[dependencies]"
                    || (trimmed.starts_with("[target.") && trimmed.ends_with(".dependencies]"));
                continue;
            }
            if !in_prod_deps || trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((key, _)) = trimmed.split_once('=') {
                if matches!(key.trim(), "z42" | "z42-zpkg") {
                    offenders.push(format!("crates/{krate}/Cargo.toml: {trimmed}"));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "pure C-ABI crates must not depend on `z42` Core in production [dependencies]: {offenders:?}"
    );
}

#[test]
fn shared_operations_and_backends_use_the_engine_boundary() {
    for (path, source) in [
        ("src/exec/interp/frame/mod.rs", "use crate::vm::VmContext;"),
        ("src/exec/interp/frame/state.rs", "use super::super::super::super::vm::VmCore;"),
        ("src/tasks/async_cont.rs", "use crate::exec::jit_rt::runtime::frame::JitFrame;"),
        ("src/tasks/task_sched/wait.rs", "use crate::exec::jit_rt::runtime;"),
        ("src/tasks/task_sched/scope.rs", "use crate::vm::VmContext;"),
        ("src/tasks/task_sched/scope.rs", "use super::VmContext as Context;"),
        ("src/exec/ops/cast.rs", "use crate::interp::frame;"),
        ("src/exec/ops/object/array.rs", "use super::super::super::jit_rt::runtime;"),
        ("src/exec/call/args.rs", "use super::interp;"),
        ("src/tasks/async_cont.rs", "use crate::exec::interp::frame::Frame;"),
        ("src/exec/interp/run/mod.rs", "use crate::exec::{jit_rt, engine};"),
        ("src/exec/jit_rt/helpers/call.rs", "use crate::exec::interp;"),
        ("src/exec/engine.rs", "use super::jit_rt::engine::ENGINE;"),
        ("src/exec/exception.rs", "use z42_interp as plans;"),
        ("src/exec/future/dispatch.rs", "fn f() { run!(z42_jit::entry()); }"),
        ("src/exec/jit_rt/engine.rs", "use z42_interp::SuperInsn;"),
    ] {
        assert_eq!(check_forbidden_deps(&[(path.into(), scan_source(path, source))]).len(), 1, "{path}");
    }
    for (path, source) in [
        ("src/components/api.rs", "use crate::exec::{interp, jit_rt};"),
        ("src/tasks/task_sched/scope.rs", "use crate::{gc::Heap, exec::ThreadExecState};"),
        ("src/exec/interp/run/mod.rs", "use z42_interp::SuperInsn;"),
        ("src/exec/jit_rt/engine.rs", "use crate::exec::jit_rt::runtime;"),
        ("src/exec/engine.rs", "#[cfg(test)] use crate::exec::interp;"),
    ] {
        assert!(check_forbidden_deps(&[(path.into(), scan_source(path, source))]).is_empty(), "{path}");
    }
}

#[test]
fn interpreter_component_only_depends_on_z42_abi_and_z42_rs() {
    let manifest = include_str!("../crates/z42-interp/Cargo.toml");
    let manifest: toml::Table = toml::from_str(manifest).expect("interpreter manifest");
    let check = |table: &toml::Table| {
        for group in ["dependencies", "build-dependencies"] {
            if let Some(deps) = table.get(group) {
                for (name, spec) in deps.as_table().expect("dependency table") {
                    let package = spec.get("package").and_then(toml::Value::as_str).unwrap_or(name);
                    assert!(
                        package == "z42-abi" || package == "z42-rs",
                        "unexpected interpreter {group} entry {name}"
                    );
                    if package == "z42-rs" {
                        assert_eq!(
                            spec.get("default-features").and_then(toml::Value::as_bool),
                            Some(false),
                            "z42-interp must use no_std z42-rs (default-features = false)"
                        );
                        let features: Vec<&str> = spec
                            .get("features")
                            .and_then(toml::Value::as_array)
                            .map(|a| a.iter().filter_map(toml::Value::as_str).collect())
                            .unwrap_or_default();
                        assert_eq!(features, ["engine"], "z42-interp must enable only z42-rs `engine` feature");
                    }
                }
            }
        }
    };
    check(&manifest);
    if let Some(targets) = manifest.get("target") {
        for target in targets.as_table().expect("target table").values() {
            check(target.as_table().expect("target configuration"));
        }
    }
}

#[test]
fn core_has_no_production_dependency_on_execution_engines() {
    let manifest: toml::Table =
        toml::from_str(include_str!("../Cargo.toml")).expect("core Cargo.toml");
    let check = |table: &toml::Table| {
        for group in ["dependencies", "build-dependencies"] {
            if let Some(deps) = table.get(group) {
                for (name, spec) in deps.as_table().expect("dependency table") {
                    let package = spec.get("package").and_then(toml::Value::as_str).unwrap_or(name);
                    assert!(
                        package != "z42-interp"
                            && package != "z42-jit"
                            && package != "z42-aot"
                            && !package.starts_with("cranelift"),
                        "z42 Core must not depend on execution engine `{package}` in production {group} (`{name}`)"
                    );
                }
            }
        }
    };
    check(&manifest);
    if let Some(targets) = manifest.get("target") {
        for target in targets.as_table().expect("target table").values() {
            check(target.as_table().expect("target configuration"));
        }
    }
}

#[test]
fn jit_and_aot_components_have_no_production_dependency_on_core_or_zpkg() {
    for (label, raw) in [
        ("z42-jit", include_str!("../crates/z42-jit/Cargo.toml")),
        ("z42-aot", include_str!("../crates/z42-aot/Cargo.toml")),
    ] {
        let manifest: toml::Table = toml::from_str(raw).expect(label);
        let check = |table: &toml::Table| {
            for group in ["dependencies", "build-dependencies"] {
                if let Some(deps) = table.get(group) {
                    for (name, spec) in deps.as_table().expect("dependency table") {
                        let package = spec.get("package").and_then(toml::Value::as_str).unwrap_or(name);
                        assert!(
                            package != "z42" && package != "z42-zpkg",
                            "{label} must not depend on `{package}` in production {group} (`{name}`)"
                        );
                    }
                }
            }
        };
        check(&manifest);
        if let Some(targets) = manifest.get("target") {
            for target in targets.as_table().expect("target table").values() {
                check(target.as_table().expect("target configuration"));
            }
        }
    }
}

#[test]
fn exec_contains_no_concrete_engine_implementations() {
    let exec_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/exec");
    for forbidden in ["interp", "jit_rt", "jit_tests", "aot_rt"] {
        assert!(
            !exec_dir.join(forbidden).exists(),
            "src/exec/{forbidden} must not exist in Core; concrete engines live in crates/z42-interp, crates/z42-jit, and crates/z42-aot"
        );
    }
}

#[test]
fn test_modules_are_private_and_follow_file_layout() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut violations = Vec::new();
    let mut stack = vec![root.join("src"), root.join("crates")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().and_then(|n| n.to_str()) != Some("tests") {
                    stack.push(path);
                }
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if fname == "tests.rs" {
                violations.push(format!("{rel}: bare `tests.rs` (use `<stem>_tests.rs`)"));
            }
            if fname.ends_with("_tests.rs") || rel.contains("_tests/") {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            let parsed = syn::parse_file(&src)
                .unwrap_or_else(|e| panic!("architecture: cannot parse `{rel}`: {e}"));
            for item in &parsed.items {
                let syn::Item::Mod(m) = item else { continue };
                let name = m.ident.to_string();
                if (name == "tests" || name.ends_with("_tests")) && matches!(m.vis, syn::Visibility::Public(_)) {
                    violations.push(format!("{rel}: `pub mod {name}` must be private"));
                }
                if name == "tests" && m.content.is_some() && rel != "src/cli.rs" && rel != "src/main.rs" {
                    violations.push(format!("{rel}: inline `mod tests {{ ... }}` (extract to sibling `*_tests.rs`)"));
                }
            }
        }
    }
    violations.sort();
    assert!(violations.is_empty(), "Test layout violations:\n{}", violations.join("\n"));
}

/// Default line budget for production `.rs` files under `src/` and `crates/`.
const MAX_PRODUCTION_FILE_LINES: usize = 1000;

/// Existing large production files grandfathered with a strictly shrinking line cap.
///
/// Rules:
/// - New production files must stay within [`MAX_PRODUCTION_FILE_LINES`].
/// - Listed files must not grow past their recorded cap.
/// - Once a listed file is split to `<= MAX_PRODUCTION_FILE_LINES`, remove it from this list.
const LEGACY_LARGE_FILES: &[(&str, usize)] = &[
    ("crates/z42-interp/src/exec/bytecode/dispatch.rs", 1340),
];

#[test]
fn production_files_stay_within_line_budget() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let caps: std::collections::BTreeMap<&str, usize> =
        LEGACY_LARGE_FILES.iter().copied().collect();
    let mut seen_legacy = BTreeSet::new();
    let mut violations = Vec::new();
    let mut stack = vec![root.join("src"), root.join("crates")];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !matches!(name, "tests" | "benches" | "examples" | "target")
                    && !name.ends_with("_tests")
                {
                    stack.push(path);
                }
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if is_test_file(&rel) {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            let lines = src.lines().count();
            if let Some(&cap) = caps.get(rel.as_str()) {
                seen_legacy.insert(rel.clone());
                if lines > cap {
                    violations.push(format!(
                        "{rel}: {lines} lines exceeds legacy cap {cap} (split instead of growing)"
                    ));
                } else if lines <= MAX_PRODUCTION_FILE_LINES {
                    violations.push(format!(
                        "{rel}: {lines} lines is now <= {MAX_PRODUCTION_FILE_LINES}; remove it from LEGACY_LARGE_FILES"
                    ));
                }
            } else if lines > MAX_PRODUCTION_FILE_LINES {
                violations.push(format!(
                    "{rel}: {lines} lines exceeds budget {MAX_PRODUCTION_FILE_LINES} (split into cohesive submodules)"
                ));
            }
        }
    }

    for &(rel, _) in LEGACY_LARGE_FILES {
        if !seen_legacy.contains(rel) {
            violations.push(format!(
                "{rel}: listed in LEGACY_LARGE_FILES but no longer exists; remove stale entry"
            ));
        }
    }

    violations.sort();
    assert!(
        violations.is_empty(),
        "Production file line-budget violations:\n{}",
        violations.join("\n")
    );
}

const FORBIDDEN_LOCAL_TYPE_TAG_CONSTS: &[&str] = &[
    "T_VOID", "T_BOOL", "T_CHAR", "T_I8", "T_I16", "T_I32", "T_I64", "T_U8", "T_U16", "T_U32",
    "T_U64", "T_F32", "T_F64", "T_STR", "T_NULL", "T_OBJECT",
];

fn find_local_type_tag_consts(src: &str) -> Vec<String> {
    struct ConstFinder(Vec<String>);
    impl<'ast> Visit<'ast> for ConstFinder {
        fn visit_item_const(&mut self, node: &'ast syn::ItemConst) {
            let name = node.ident.to_string();
            if FORBIDDEN_LOCAL_TYPE_TAG_CONSTS.contains(&name.as_str()) {
                self.0.push(name);
            }
            visit::visit_item_const(self, node);
        }
        fn visit_impl_item_const(&mut self, node: &'ast syn::ImplItemConst) {
            let name = node.ident.to_string();
            if FORBIDDEN_LOCAL_TYPE_TAG_CONSTS.contains(&name.as_str()) {
                self.0.push(name);
            }
            visit::visit_impl_item_const(self, node);
        }
    }
    let parsed = syn::parse_file(src).expect("parse Rust source");
    let mut finder = ConstFinder(Vec::new());
    finder.visit_file(&parsed);
    finder.0
}

#[test]
fn no_local_type_tag_magic_constants_in_execution_engines() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut violations = Vec::new();
    let mut stack = vec![
        root.join("crates/z42-codegen/src"),
        root.join("crates/z42-jit/src"),
        root.join("crates/z42-aot/src"),
        root.join("crates/z42-interp/src"),
    ];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if is_test_file(&rel) {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            for name in find_local_type_tag_consts(&src) {
                violations.push(format!(
                    "{rel}: local `const {name}` forbidden; use `z42_abi::types::type_tag` instead"
                ));
            }
        }
    }
    violations.sort();
    assert!(
        violations.is_empty(),
        "Local wire type_tag constant violations:\n{}",
        violations.join("\n")
    );
}

#[test]
fn local_type_tag_scanner_catches_magic_constants() {
    assert_eq!(
        find_local_type_tag_consts("const T_CHAR: u8 = 0x01; const OTHER: u8 = 2;"),
        vec!["T_CHAR".to_string()]
    );
    assert!(
        find_local_type_tag_consts("use z42_abi::types::type_tag; fn f() -> u8 { type_tag::CHAR }")
            .is_empty()
    );
}

const MAX_DOMAIN_SERVICE_EXTERN_C_PARAMS: usize = 8;

/// Cranelift JIT direct-bound `*_frame` callbacks emitted inline by native codegen without an
/// intermediate Rust wrapper; all other Rust-to-Rust `extern "C"` domain service callbacks must
/// pack wide call sites into `#[repr(C)]` `Abi*Req` descriptors (`<= 8` parameters).
const JIT_DIRECT_BOUND_WIDE_SERVICE_FNS: &[&str] = &[
    "ArrayService::array_new_frame",
    "DispatchService::vcall_mta_frame",
    "ObjectService::obj_new_frame",
];

fn find_domain_service_extern_c_arities(src: &str) -> Vec<(String, usize)> {
    let parsed = syn::parse_file(src).expect("parse Rust source");
    let mut out = Vec::new();
    for item in &parsed.items {
        let syn::Item::Struct(item_struct) = item else { continue };
        let struct_name = item_struct.ident.to_string();
        for field in &item_struct.fields {
            let Some(field_ident) = &field.ident else { continue };
            let syn::Type::BareFn(bare_fn) = &field.ty else { continue };
            let is_extern_c = bare_fn.abi.as_ref().is_some_and(|abi| {
                abi.name.as_ref().is_none_or(|lit| lit.value() == "C")
            });
            if is_extern_c {
                out.push((format!("{struct_name}::{field_ident}"), bare_fn.inputs.len()));
            }
        }
    }
    out
}

#[test]
fn domain_service_extern_c_signatures_stay_within_param_budget() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let services_dir = root.join("crates/z42-rs/src/engine/services");
    let allowed_wide: BTreeSet<&str> = JIT_DIRECT_BOUND_WIDE_SERVICE_FNS.iter().copied().collect();
    let mut seen_wide = BTreeSet::new();
    let mut violations = Vec::new();

    for entry in std::fs::read_dir(&services_dir).expect("read engine/services").flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
        if is_test_file(&rel) {
            continue;
        }
        let src = std::fs::read_to_string(&path).unwrap();
        for (qual_name, arity) in find_domain_service_extern_c_arities(&src) {
            if arity > MAX_DOMAIN_SERVICE_EXTERN_C_PARAMS {
                if allowed_wide.contains(qual_name.as_str()) {
                    seen_wide.insert(qual_name);
                } else {
                    violations.push(format!(
                        "{rel}: `{qual_name}` has {arity} parameters (> {MAX_DOMAIN_SERVICE_EXTERN_C_PARAMS}); pack operands into a `#[repr(C)]` `Abi*Req` descriptor"
                    ));
                }
            } else if allowed_wide.contains(qual_name.as_str()) {
                violations.push(format!(
                    "{rel}: `{qual_name}` now has {arity} <= {MAX_DOMAIN_SERVICE_EXTERN_C_PARAMS} parameters; remove from JIT_DIRECT_BOUND_WIDE_SERVICE_FNS"
                ));
            }
        }
    }

    for &exempt in JIT_DIRECT_BOUND_WIDE_SERVICE_FNS {
        if !seen_wide.contains(exempt) {
            violations.push(format!(
                "`{exempt}` listed in JIT_DIRECT_BOUND_WIDE_SERVICE_FNS but not found with > {MAX_DOMAIN_SERVICE_EXTERN_C_PARAMS} parameters"
            ));
        }
    }

    violations.sort();
    assert!(
        violations.is_empty(),
        "Domain service `extern \"C\"` arity violations:\n{}",
        violations.join("\n")
    );
}

#[test]
fn domain_service_arity_scanner_counts_extern_c_bare_fns() {
    let sample = r#"
        pub struct DemoService {
            pub narrow: unsafe extern "C" fn(a: u32, b: u64) -> u8,
            pub rust_fn: fn(a: u32, b: u32, c: u32),
        }
    "#;
    assert_eq!(
        find_domain_service_extern_c_arities(sample),
        vec![("DemoService::narrow".to_string(), 2)]
    );
}


