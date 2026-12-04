//! Source scan behind the architecture ratchet: which production files of one module name
//! another module, and where execution code still identifies types by name.
//!
//! The ratchet itself lives in `arch_scan_tests.rs`: the counts are compared with
//! `arch_scan_baseline.txt` and may only go down. The scan is syntactic, so grouped imports,
//! aliases, paths inside macros and test-only items are classified exactly where a text scan
//! cannot. This module exists only in lib test builds.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{Attribute, Expr, Meta, UnOp, UseTree};

/// The core crate's top-level modules; the first segment after the crate root names one.
pub(super) const CORE_MODULES: &[&str] = &[
    "components", "config", "corelib", "diagnostics", "exec", "gc", "host", "interop", "loader",
    "metadata", "object", "pal", "threads", "vm",
];
/// Modules declared in `lib.rs` beside the domain roots; `root` owns them and `lib.rs`.
const ROOT_MODULES: &[&str] = &["composition", "main_command", "main_startup"];
/// Backend crates reach the core through the domains rebound at their crate root.
pub(super) const BACKENDS: &[&str] = &["z42-interp", "z42-jit", "z42-profiler"];
/// Each backend's own root module, parallel to `BACKENDS`.
const BACKEND_ROOTS: &[&str] = &["interp", "jit", "profiler"];
const LOADER_LOOKUPS: &[&str] = &["try_lookup_type", "try_lookup_function"];
const NAME_UTILS: &[&str] = &["type_names", "type_param_markers"];

/// What the production code of one file names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct FileRefs {
    /// Modules named through crate paths, with the number of paths naming each.
    pub modules: BTreeMap<String, usize>,
    /// A caller reached through the compatibility namespace for Tier 1 C exports.
    pub legacy_interop_exports: bool,
    /// Identity decided through type-name strings.
    pub by_name: ByName,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ByName {
    /// `try_lookup_type(..)` / `try_lookup_function(..)` calls.
    pub lookups: usize,
    /// `x.name == y` / `x.name != y` comparisons.
    pub name_cmps: usize,
    /// Uses of `type_names::*` / `type_param_markers::*` outside `use` items.
    pub name_utils: usize,
}

/// The module, `root` or backend crate that owns a source file.
pub(super) fn owner_of(rel: &str) -> &'static str {
    if let Some(b) = backend_of(rel) {
        return b;
    }
    let first = rel.strip_prefix("src/").and_then(|rest| rest.split('/').next()).unwrap_or("");
    CORE_MODULES.iter().chain(ROOT_MODULES).find(|m| **m == first).copied().unwrap_or("root")
}

/// Test sources are not production code: `<mod>_tests.rs`, `tests.rs`, and anything under a
/// `tests/` or `<mod>_tests/` directory.
pub(super) fn is_test_file(rel: &str) -> bool {
    let stem = rel.rsplit('/').next().unwrap_or("").trim_end_matches(".rs");
    stem.ends_with("_tests") || stem == "tests" || rel.split('/').any(|c| c == "tests" || c.ends_with("_tests"))
}

fn backend_of(rel: &str) -> Option<&'static str> {
    let name = rel.strip_prefix("crates/")?.split('/').next()?;
    BACKENDS.iter().find(|b| **b == name).copied()
}

/// How a file names the core.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The core crate: modules are `crate::<module>`.
    Core,
    /// A backend crate: `z42::<module>`, or `crate::<module>` through the crate-root rebinding.
    Backend(&'static str),
    /// `src/main.rs` is a bin of its own: its `crate::` names nothing of the core.
    Bin,
}

impl Kind {
    fn of(rel: &str) -> Option<Kind> {
        match backend_of(rel) {
            Some(b) => Some(Kind::Backend(BACKEND_ROOTS[BACKENDS.iter().position(|x| *x == b)?])),
            None if rel == "src/main.rs" => Some(Kind::Bin),
            None if rel.starts_with("src/") => Some(Kind::Core),
            None => None,
        }
    }

    /// The owner a path's two leading segments name, when they name a module of the core.
    fn target(&self, [root, second]: [&str; 2]) -> Option<&'static str> {
        let names_core = match self {
            Kind::Core => root == "crate",
            // The rebinding covers the core domains only: `crate::<own root>` is the backend itself.
            Kind::Backend(own) => root == "z42" || (root == "crate" && second != *own),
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
            s if ROOT_MODULES.contains(&s) => Some("root"),
            _ => None,
        }
    }
}

/// Scan one source file. `rel` is relative to the runtime directory.
pub(super) fn scan_source(rel: &str, src: &str) -> FileRefs {
    let file = syn::parse_file(src).unwrap_or_else(|e| panic!("arch_scan: cannot parse `{rel}`: {e}"));
    let mut c = Collector {
        kind: Kind::of(rel).unwrap_or(Kind::Core),
        in_interop: owner_of(rel) == "interop",
        refs: FileRefs::default(),
    };
    c.visit_file(&file);
    c.refs
}

/// Every production source under `root` (the runtime directory), ordered by path.
pub(super) fn scan_tree(root: &Path) -> Vec<(String, FileRefs)> {
    let mut files = Vec::new();
    for dir in std::iter::once(root.join("src"))
        .chain(BACKENDS.iter().map(|b| root.join("crates").join(b).join("src"))) {
        collect_rs(&dir, &mut files);
    }
    files.sort();
    files.into_iter().filter_map(|path| {
        let rel = path.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
        if is_test_file(&rel) {
            return None;
        }
        let src = std::fs::read_to_string(&path).ok()?;
        let refs = scan_source(&rel, &src);
        Some((rel, refs))
    }).collect()
}

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs(&path, out);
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

struct Collector {
    kind: Kind,
    in_interop: bool,
    refs: FileRefs,
}

impl Collector {
    fn note(&mut self, root: &str, domain: &str, child: Option<&str>) {
        if self.in_interop && matches!(root, "self" | "super") && domain == "exports" {
            self.refs.legacy_interop_exports = true;
        }
        if let Some(t) = self.kind.target([root, domain]) {
            if t == "interop" && child == Some("exports") {
                self.refs.legacy_interop_exports = true;
            }
            *self.refs.modules.entry(t.to_owned()).or_default() += 1;
        }
    }

    /// Macro bodies expose literal path heads as token sequences.
    fn scan_tokens(&mut self, tokens: &TokenStream) {
        let trees: Vec<TokenTree> = tokens.clone().into_iter().collect();
        for (i, tree) in trees.iter().enumerate() {
            match tree {
                TokenTree::Group(g) => self.scan_tokens(&g.stream()),
                TokenTree::Ident(id) if id == "crate" || id == "z42" => {
                    let colon = |t: Option<&TokenTree>| matches!(t, Some(TokenTree::Punct(p)) if p.as_char() == ':');
                    let next = (colon(trees.get(i + 1)), colon(trees.get(i + 2)), trees.get(i + 3));
                    if let (true, true, Some(TokenTree::Ident(second))) = next {
                        let (first, second) = (id.to_string(), second.to_string());
                        let child = match (colon(trees.get(i + 4)), colon(trees.get(i + 5)), trees.get(i + 6)) {
                            (true, true, Some(TokenTree::Ident(name))) => Some(name.to_string()),
                            _ => None,
                        };
                        self.note(&first, &second, child.as_deref());
                    }
                }
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Collector {
    fn visit_item(&mut self, i: &'ast syn::Item) {
        if test_only(item_attrs(i)) {
            return;
        }
        visit::visit_item(self, i);
    }

    fn visit_impl_item(&mut self, i: &'ast syn::ImplItem) {
        if test_only(item_attrs!(ImplItem, i, [Const, Fn, Type, Macro])) {
            return;
        }
        visit::visit_impl_item(self, i);
    }

    fn visit_trait_item(&mut self, i: &'ast syn::TraitItem) {
        if test_only(item_attrs!(TraitItem, i, [Const, Fn, Type, Macro])) {
            return;
        }
        visit::visit_trait_item(self, i);
    }

    fn visit_foreign_item(&mut self, i: &'ast syn::ForeignItem) {
        if test_only(item_attrs!(ForeignItem, i, [Fn, Static, Type, Macro])) {
            return;
        }
        visit::visit_foreign_item(self, i);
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

    /// `use` trees are idents to the visitor, not paths: flatten them here.
    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        let mut paths = Vec::new();
        flatten_use(&u.tree, &mut Vec::new(), &mut paths);
        for path in paths {
            if let [root, domain, rest @ ..] = path.as_slice() {
                self.note(root, domain, rest.first().map(String::as_str));
            }
        }
    }

    fn visit_path(&mut self, p: &'ast syn::Path) {
        let mut segments = p.segments.iter().map(|s| s.ident.to_string());
        if let (Some(root), Some(domain)) = (segments.next(), segments.next()) {
            self.note(&root, &domain, segments.next().as_deref());
        }
        if p.segments.iter().any(|s| NAME_UTILS.iter().any(|n| s.ident == *n)) {
            self.refs.by_name.name_utils += 1;
        }
        visit::visit_path(self, p);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        if LOADER_LOOKUPS.iter().any(|n| m.method == *n) {
            self.refs.by_name.lookups += 1;
        }
        visit::visit_expr_method_call(self, m);
    }

    fn visit_expr_binary(&mut self, b: &'ast syn::ExprBinary) {
        let cmp = matches!(b.op, syn::BinOp::Eq(_) | syn::BinOp::Ne(_));
        if cmp && (names_a_name(&b.left) || names_a_name(&b.right)) {
            self.refs.by_name.name_cmps += 1;
        }
        visit::visit_expr_binary(self, b);
    }

    fn visit_macro(&mut self, m: &'ast syn::Macro) {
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

/// `use a::{b, c::d};` → `["a", "b"]`, `["a", "c", "d"]`.
fn flatten_use(tree: &UseTree, prefix: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    match tree {
        UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            flatten_use(&p.tree, prefix, out);
            prefix.pop();
        }
        UseTree::Name(n) => leaf(prefix, &n.ident.to_string(), out),
        UseTree::Rename(r) => leaf(prefix, &r.ident.to_string(), out),
        UseTree::Glob(_) => out.push(prefix.clone()),
        UseTree::Group(g) => g.items.iter().for_each(|item| flatten_use(item, prefix, out)),
    }
}

fn leaf(prefix: &[String], name: &str, out: &mut Vec<Vec<String>>) {
    let mut full = prefix.to_vec();
    if name != "self" {
        full.push(name.to_owned());
    }
    out.push(full);
}

/// `x.name`, `(*p).name`, `td.name()`, `s.name.as_str()`.
fn names_a_name(expr: &Expr) -> bool {
    let mut e = expr;
    loop {
        e = match e {
            Expr::Paren(p) => &p.expr,
            Expr::Group(g) => &g.expr,
            Expr::Reference(r) => &r.expr,
            Expr::Unary(u) if matches!(u.op, UnOp::Deref(_)) => &u.expr,
            _ => break,
        };
    }
    match e {
        Expr::Field(f) => matches!(&f.member, syn::Member::Named(n) if n == "name"),
        Expr::MethodCall(m) if m.method == "name" => true,
        Expr::MethodCall(m) if m.method == "as_str" => names_a_name(&m.receiver),
        _ => false,
    }
}

#[cfg(test)]
#[path = "arch_scan_tests.rs"]
mod arch_scan_tests;
