//! The architecture ratchet: production-code counts may only go down.
//!
//! `architecture_baseline.txt` holds the current counts. A new file that makes one module name
//! another, a path reaching deep into another module, new by-name identity work on an execution
//! path, a new `pub` definition, or a new directory under `src/` fails here. Put the reference
//! behind its owner (see `docs/internals/src/runtime/module-boundaries.md`), or — when that
//! page lists the edge as open debt — remove at least as much of it elsewhere. Regenerate with
//! `Z42_ARCH_BASELINE_WRITE=1 cargo test --test architecture` and review the diff like code.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{Attribute, Expr, Meta, UnOp, UseTree, Visibility};

/// The core crate's top-level modules; the first segment after the crate root names one.
const CORE_MODULES: &[&str] = &[
    "cli", "components", "config", "corelib", "diagnostics", "exec", "gc", "host", "interop", "loader",
    "metadata", "object", "pal", "threads", "vm",
];
/// Component crates name core domains directly or rebind them at their crate root.
const BACKENDS: &[&str] = &["z42-interp", "z42-jit", "z42-profiler", "z42-debugger"];
const LOADER_LOOKUPS: &[&str] = &["try_lookup_type", "try_lookup_function"];
const NAME_UTILS: &[&str] = &["type_names", "type_param_markers"];
/// Segments of a path that reaches a third level under the crate root: `crate::domain::sub::subsub::item`.
const DEEP_PATH: usize = 5;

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
    /// Modules named through crate paths, with the number of paths naming each.
    modules: BTreeMap<String, usize>,
    /// Paths reaching a third level or deeper, with the number naming each module.
    deep: BTreeMap<String, usize>,
    /// A caller reached through the compatibility namespace for Tier 1 C exports.
    legacy_interop_exports: bool,
    /// Identity decided through type-name strings.
    by_name: ByName,
    /// Definitions carrying a plain `pub`.
    public: usize,
    /// Production `no_mangle` functions exported from this file.
    c_exports: Vec<CExport>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ByName {
    /// `try_lookup_type(..)` / `try_lookup_function(..)` calls.
    lookups: usize,
    /// `x.name == y` / `x.name != y` comparisons.
    name_cmps: usize,
    /// Uses of `type_names::*` / `type_param_markers::*` outside `use` items.
    name_utils: usize,
}

/// The module, `root` or backend crate that owns a source file.
fn owner_of(rel: &str) -> &'static str {
    if let Some(b) = backend_of(rel) {
        return b;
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

/// How a file names the core.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The core crate: `crate` and the `extern crate self as z42` alias name Core.
    Core,
    /// A backend crate: `z42::<module>`, or `crate::<module>` through the crate-root rebinding.
    Backend(&'static str),
    /// `src/main.rs` is a bin of its own: its `crate::` names nothing of the core.
    Bin,
}

impl Kind {
    fn of(rel: &str) -> Option<Kind> {
        match backend_of(rel) {
            Some(b) => Some(Kind::Backend(b.strip_prefix("z42-")?)),
            None if rel == "src/main.rs" => Some(Kind::Bin),
            None if rel.starts_with("src/") => Some(Kind::Core),
            None => None,
        }
    }

    /// The owner a path's two leading segments name, when they name a module of the core.
    fn target(&self, [root, second]: [&str; 2]) -> Option<&'static str> {
        let names_core = match self {
            Kind::Core => matches!(root, "crate" | "z42"),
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
            _ => None,
        }
    }
}

/// Scan one source file. `rel` is relative to the runtime directory.
fn scan_source(rel: &str, src: &str) -> FileRefs {
    let file = syn::parse_file(src).unwrap_or_else(|e| panic!("architecture: cannot parse `{rel}`: {e}"));
    let mut c = Collector {
        kind: Kind::of(rel).unwrap_or(Kind::Core),
        in_interop: owner_of(rel) == "interop",
        refs: FileRefs::default(),
    };
    c.visit_file(&file);
    c.refs
}

/// Every production source under `root` (the runtime directory), ordered by path.
fn scan_tree(root: &Path) -> Vec<(String, FileRefs)> {
    let mut files = Vec::new();
    for dir in std::iter::once(root.join("src"))
        .chain(BACKENDS.iter().map(|b| root.join("crates").join(b).join("src"))) {
        walk(&dir, false, &mut files);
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

/// Directories under `dir`, or its Rust sources at any depth.
fn walk(dir: &Path, directories: bool, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if directories {
                out.push(path.clone());
            }
            walk(&path, directories, out);
        } else if !directories && path.extension().is_some_and(|e| e == "rs") {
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

/// Visibility of an item node that can declare one.
macro_rules! item_vis {
    ($enum:ident, $node:expr, [$($variant:ident),* $(,)?]) => {
        match $node { $(syn::$enum::$variant(it) => Some(&it.vis),)* _ => None }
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
    /// An item node of any kind enters production code unless it is test-only; its `pub` is counted.
    fn enter(&mut self, vis: Option<&Visibility>, attrs: &[Attribute]) -> bool {
        if test_only(attrs) {
            return false;
        }
        self.refs.public += vis.is_some_and(is_public) as usize;
        true
    }

    /// `path` names the core when its two leading segments do; its length is how far it reaches.
    fn note(&mut self, path: &[String]) {
        let [root, domain, rest @ ..] = path else { return };
        if self.in_interop && matches!(root.as_str(), "self" | "super") && domain == "exports" {
            self.refs.legacy_interop_exports = true;
        }
        if let Some(t) = self.kind.target([root, domain]) {
            if t == "interop" && rest.first().map(String::as_str) == Some("exports") {
                self.refs.legacy_interop_exports = true;
            }
            *self.refs.modules.entry(t.to_owned()).or_default() += 1;
            if path.len() >= DEEP_PATH {
                *self.refs.deep.entry(t.to_owned()).or_default() += 1;
            }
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
                    let mut path = vec![id.to_string()];
                    let mut j = i + 1;
                    while colon(trees.get(j)) && colon(trees.get(j + 1)) {
                        match trees.get(j + 2) {
                            Some(TokenTree::Ident(next)) => path.push(next.to_string()),
                            _ => break,
                        }
                        j += 3;
                    }
                    self.note(&path);
                }
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Collector {
    fn visit_item(&mut self, i: &'ast syn::Item) {
        let vis = item_vis!(Item, i, [Const, Enum, Fn, Static, Struct, Trait, TraitAlias, Type, Union]);
        if self.enter(vis, item_attrs(i)) {
            if let syn::Item::Fn(f) = i {
                if let Some(unsafe_attr) = no_mangle_attr(&f.attrs) {
                    self.refs.c_exports.push(CExport {
                        name: f.sig.ident.to_string(),
                        public: is_public(&f.vis),
                        unsafe_attr,
                    });
                }
            }
            visit::visit_item(self, i);
        }
    }

    fn visit_impl_item(&mut self, i: &'ast syn::ImplItem) {
        if self.enter(item_vis!(ImplItem, i, [Const, Fn, Type]),
                      item_attrs!(ImplItem, i, [Const, Fn, Type, Macro])) {
            visit::visit_impl_item(self, i);
        }
    }

    fn visit_trait_item(&mut self, i: &'ast syn::TraitItem) {
        if self.enter(None, item_attrs!(TraitItem, i, [Const, Fn, Type, Macro])) {
            visit::visit_trait_item(self, i);
        }
    }

    fn visit_foreign_item(&mut self, i: &'ast syn::ForeignItem) {
        if self.enter(item_vis!(ForeignItem, i, [Fn, Static, Type]),
                      item_attrs!(ForeignItem, i, [Fn, Static, Type, Macro])) {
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

    /// `use` trees are idents to the visitor, not paths: flatten them here.
    fn visit_item_use(&mut self, u: &'ast syn::ItemUse) {
        let mut paths = Vec::new();
        flatten_use(&u.tree, &mut Vec::new(), &mut paths);
        for path in &paths {
            self.note(path);
        }
    }

    fn visit_path(&mut self, p: &'ast syn::Path) {
        let path: Vec<String> = p.segments.iter().map(|s| s.ident.to_string()).collect();
        self.note(&path);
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

fn is_public(vis: &Visibility) -> bool {
    matches!(vis, Visibility::Public(_))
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

const BASELINE: &str = include_str!("architecture_baseline.txt");
/// When set, the ratchet rewrites the baseline instead of checking it.
const WRITE: &str = "Z42_ARCH_BASELINE_WRITE";
const HEADER: &str = "\
// Architecture ratchet baseline; regenerate with `Z42_ARCH_BASELINE_WRITE=1 cargo test --test architecture`.
// cell <owner> <target> <n>: n production files of <owner> name <target>.
// deep <owner> <target> <n>: n paths in <owner>'s production code reach a third level or deeper into <target>.
// byname <owner> <kind> <n>: n occurrences in <owner>'s production code of by-name identity work.
// pub <owner> <n>: n definitions in <owner>'s production code of the core crate carry a plain `pub`.
// dir src <n>: n directories under src/.
";

fn names(rel: &str, src: &str) -> Vec<String> {
    let mut named: Vec<String> = scan_source(rel, src).modules.into_keys().collect();
    named.sort();
    named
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
fn interop_consumers_name_the_domain_api() {
    let offenders: Vec<_> = production().into_iter()
        .filter_map(|(path, refs)| refs.legacy_interop_exports.then_some(path))
        .collect();
    assert!(offenders.is_empty(),
        "use interop for native C entries and exec for VmGuard: {offenders:?}");
}

#[test]
fn interop_path_check_distinguishes_compatibility_imports_from_the_domain_api() {
    let file = "crates/z42-jit/src/lib.rs";
    for source in [
        "use z42::{interop::{exports as native}};",
        "fn f() { crate::interop::exports::z42_last_error(); }",
        "macro_rules! read { () => { z42::interop::exports::z42_last_error() }; }",
    ] {
        assert!(scan_source(file, source).legacy_interop_exports, "{source}");
    }
    assert!(scan_source("src/interop/install.rs", "use super::exports::VmGuard;").legacy_interop_exports);
    assert!(!scan_source("src/host/ffi.rs", "use super::exports::host;").legacy_interop_exports);
    assert!(!scan_source(file, "use z42::{interop::z42_last_error, exec::VmGuard};").legacy_interop_exports);
}

#[test]
fn test_only_items_are_not_production_code() {
    let src = r#"
        #[cfg(test)] use crate::gc::Heap;
        #[cfg(all(test, z42_test_facade))] mod t { use crate::exec::Engine; }
        #[cfg(any(test, z42_test_facade, feature = "jit-test-support"))] fn a() { crate::vm::x(); }
        #[cfg(not(test))] fn b() { crate::loader::y(); }
        #[cfg(feature = "net")] fn c() { crate::pal::z(); }
        #[cfg(z42_jit_supported)] fn d() { crate::config::w(); }
        impl S {
            #[cfg(test)] fn t(&self) { crate::gc::Heap::new(); }
            #[cfg(all(test, z42_test_facade))] const P: crate::gc::Heap = crate::gc::Heap::NONE;
            #[cfg(not(test))] fn p(&self) { crate::diagnostics::q(); }
        }
    "#;
    assert_eq!(names("src/exec/x.rs", src), ["config", "diagnostics", "loader", "pal", "vm"]);
}

#[test]
fn backends_and_the_launcher_name_the_core_by_their_own_rules() {
    let src = "use crate::jit::compile::state::JitRuntime; use crate::exec::ops::scalar;
               fn f() { crate::metadata::Function::new(); z42::object::Value::Null; crate::jit::helpers::call::jit_call(); }";
    assert_eq!(names("crates/z42-jit/src/jit/x.rs", src), ["exec", "metadata", "object"]);
    let debugger = "use z42::components::bridge; use crate::debugger::x;";
    assert_eq!(owner_of("crates/z42-debugger/src/component.rs"), "z42-debugger");
    assert_eq!(names("crates/z42-debugger/src/component.rs", debugger), ["components"]);
    let launcher = "fn f() { crate::vm::x(); z42::gc::Heap::new(); }";
    assert!(names("src/main.rs", launcher).is_empty());
}

#[test]
fn runtime_source_root_contains_only_entry_files() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files: Vec<_> = src.read_dir().unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "rs"))
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    files.sort();
    assert_eq!(files, ["cli.rs", "lib.rs", "main.rs"]);
    assert_eq!(owner_of("src/cli.rs"), "cli");
}

#[test]
fn by_name_identity_is_counted() {
    let src = r#"
        use crate::zpkg::index::type_names;
        fn f(ctx: &Ctx, a: &T, b: &T) -> bool {
            let td = ctx.loader().try_lookup_type(a.name);
            let fun = ctx.loader().try_lookup_function(&n);
            let same = a.type_desc.name == b.type_desc.name;
            let other = *a.type_desc().name != *b.name.as_str();
            let plain = a.value == b.value;
            let erased = type_names::erased(&a.name);
            let markers = crate::zpkg::index::type_param_markers::has_markers(&a.name);
            same || other || plain || erased.is_empty() || markers
        }
    "#;
    assert_eq!(scan_source("src/exec/x.rs", src).by_name,
               ByName { lookups: 2, name_cmps: 2, name_utils: 2 });
}

#[test]
fn paths_reaching_a_third_level_are_deep() {
    let src = r#"
        use crate::exec::{ops, Engine};
        use crate::gc::heap::Heap;
        use crate::metadata::ids::func_table as func_table;
        use crate::object::value::types::Value;
        use crate::pal::fs::*;
        fn f(x: crate::exec::ops::Value, h: &crate::gc::heap::Heap) -> crate::vm::VmContext { todo!() }
        pub(crate) fn g() { let _ = crate::exec::ops::cast::is(); crate::loader::runtime::package::install(); }
        macro_rules! m { () => { crate::corelib::io::file::open() }; }
        fn d() { /* crate::pal::sys::unix::fs */ let _ = "crate::pal::sys::unix::fs"; }
        #[cfg(test)] fn t() { crate::vm::core::x::y(); }
    "#;
    assert_eq!(scan_source("src/exec/ops/x.rs", src).deep, BTreeMap::from([
        ("corelib".to_owned(), 1), ("exec".to_owned(), 1), ("loader".to_owned(), 1), ("object".to_owned(), 1),
    ]));
    let jit = "use crate::jit::compile::state::JitRuntime; use z42::exec::ops::cast::is;";
    assert_eq!(scan_source("crates/z42-jit/src/jit/x.rs", jit).deep, BTreeMap::from([("exec".to_owned(), 1)]));
}

#[test]
fn public_definitions_are_counted() {
    let src = r#"
        pub fn entry() {}
        pub unsafe extern "C" fn native() {}
        pub(crate) fn internal() {}
        pub(super) struct Hidden;
        pub struct Open { pub field: u8 }
        pub enum Choice { A }
        pub trait Shape { fn area(&self) -> f64; }
        pub trait Alias = Shape;
        pub type Id = u32;
        pub const N: u8 = 1;
        pub static S: u8 = 2;
        pub union U { a: u8 }
        pub mod inner { pub fn nested() {} }
        pub use crate::exec::Engine;
        extern "C" { fn declared(); }
        extern "C" { pub fn exported(); }
        impl Open {
            pub fn new() -> Self { todo!() }
            pub const TAG: u8 = 1;
            fn private(&self) {}
        }
        #[cfg(test)] mod tests { pub fn helper() {} }
        #[cfg(test)] pub fn only_in_tests() {}
        #[cfg(not(test))] pub fn always() {}
    "#;
    assert_eq!(scan_source("src/exec/x.rs", src).public, 15);
}

/// `"<kind> <key words> <n>"` records of the tree, with the files behind each count.
type Records = BTreeMap<String, (usize, Vec<String>)>;

fn production() -> Vec<(String, FileRefs)> {
    scan_tree(std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
}

fn cells(files: &[(String, FileRefs)]) -> Records {
    let mut out = Records::new();
    for (rel, refs) in files {
        let owner = owner_of(rel);
        for target in refs.modules.keys().filter(|t| **t != owner) {
            out.entry(format!("cell {owner} {target}")).or_default().1.push(rel.clone());
        }
    }
    for (_, (n, who)) in &mut out {
        *n = who.len();
    }
    out
}

fn deep(files: &[(String, FileRefs)]) -> Records {
    let mut out = Records::new();
    for (rel, refs) in files {
        let owner = owner_of(rel);
        for (target, n) in refs.deep.iter().filter(|(t, _)| t.as_str() != owner) {
            let entry = out.entry(format!("deep {owner} {target}")).or_default();
            entry.0 += n;
            entry.1.push(format!("{rel} ({n})"));
        }
    }
    out
}

/// `pub` is an export of the core crate only: backends and the launcher keep their own visibility rules.
fn publics(files: &[(String, FileRefs)]) -> Records {
    let mut out = Records::new();
    for (rel, refs) in files {
        if !matches!(Kind::of(rel), Some(Kind::Core)) || refs.public == 0 {
            continue;
        }
        let entry = out.entry(format!("pub {}", owner_of(rel))).or_default();
        entry.0 += refs.public;
        entry.1.push(format!("{rel} ({})", refs.public));
    }
    out
}

fn dirs() -> Records {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut paths = Vec::new();
    walk(&root.join("src"), true, &mut paths);
    let mut who: Vec<String> = paths.iter()
        .map(|p| p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"))
        .collect();
    who.sort();
    Records::from([("dir src".to_owned(), (who.len(), who))])
}

fn by_name(files: &[(String, FileRefs)]) -> Records {
    let mut out = Records::new();
    for (rel, refs) in files {
        let owner = owner_of(rel);
        for (kind, n) in [("lookups", refs.by_name.lookups), ("name_cmps", refs.by_name.name_cmps),
                          ("name_utils", refs.by_name.name_utils)] {
            if n > 0 {
                let entry = out.entry(format!("byname {owner} {kind}")).or_default();
                entry.0 += n;
                entry.1.push(format!("{rel} ({n})"));
            }
        }
    }
    out
}

fn baseline_text(files: &[(String, FileRefs)]) -> String {
    let mut out = HEADER.to_owned();
    for records in [cells(files), deep(files), by_name(files), publics(files), dirs()] {
        for (key, (n, _)) in records {
            out.push_str(&format!("{key} {n}\n"));
        }
    }
    out
}

/// The records of one kind in baseline text; the words before the number name the record.
fn limits(text: &str, kind: &str) -> BTreeMap<String, usize> {
    text.lines().filter_map(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let (n, key) = words.split_last()?;
        (key.len() > 1 && key[0] == kind).then(|| (key.join(" "), n.parse().unwrap()))
    }).collect()
}

/// Records above their limit, each with the files behind it, and those below it.
fn compare(actual: Records, allowed: &BTreeMap<String, usize>) -> (Vec<String>, Vec<String>) {
    let (mut grown, mut shrank) = (Vec::new(), Vec::new());
    for (key, (n, who)) in actual {
        let limit = allowed.get(&key).copied().unwrap_or(0);
        if n > limit {
            grown.push(format!("{key}: {n} (baseline {limit})\n{}",
                who.iter().map(|file| format!("    {file}\n")).collect::<String>()));
        } else if n < limit {
            shrank.push(format!("{key}: {n} < {limit}"));
        }
    }
    (grown, shrank)
}

/// The records of one kind (`cell` / `deep` / `byname` / `pub` / `dir`) may not exceed the baseline.
fn ratchet(kind: &str, actual: Records, files: &[(String, FileRefs)]) {
    if std::env::var_os(WRITE).is_some() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/architecture_baseline.txt");
        std::fs::write(&path, baseline_text(files)).unwrap();
        return;
    }
    let (grown, shrank) = compare(actual, &limits(BASELINE, kind));
    if !shrank.is_empty() {
        eprintln!("below the baseline — lower it:\n  {}", shrank.join("\n  "));
    }
    assert!(grown.is_empty(),
        "records above the baseline (docs/internals/src/runtime/module-boundaries.md):\n  {}",
        grown.join("\n  "));
}

#[test]
fn production_files_naming_another_module_do_not_exceed_the_baseline() {
    let files = production();
    ratchet("cell", cells(&files), &files);
}

#[test]
fn paths_reaching_into_another_module_do_not_exceed_the_baseline() {
    let files = production();
    ratchet("deep", deep(&files), &files);
}

#[test]
fn by_name_identity_work_does_not_exceed_the_baseline() {
    let files = production();
    ratchet("byname", by_name(&files), &files);
}

#[test]
fn public_definitions_do_not_exceed_the_baseline() {
    let files = production();
    ratchet("pub", publics(&files), &files);
}

#[test]
fn source_directories_do_not_exceed_the_baseline() {
    ratchet("dir", dirs(), &[]);
}

#[test]
fn public_definitions_are_counted_in_the_core_crate_only() {
    let files = [
        ("src/exec/x.rs", "pub fn a() {} pub(crate) fn b() {} pub struct S;"),
        ("src/main.rs", "pub fn c() {}"),
        ("crates/z42-jit/src/lib.rs", "pub fn d() {}"),
        ("src/exec/y.rs", "pub const K: u8 = 0;"),
    ].map(|(rel, src)| (rel.to_owned(), scan_source(rel, src)));
    let records: Vec<_> = publics(&files).into_iter().map(|(k, (n, who))| (k, n, who)).collect();
    assert_eq!(records, [(
        "pub exec".to_owned(), 3, vec!["src/exec/x.rs (2)".to_owned(), "src/exec/y.rs (1)".to_owned()],
    )]);
}

#[test]
fn directories_are_counted_at_every_depth() {
    let root = std::env::temp_dir().join(format!("z42-arch-dirs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for rel in ["a/b", "a", "c"] {
        std::fs::create_dir_all(root.join(rel)).unwrap();
    }
    std::fs::write(root.join("a/b/x.rs"), "").unwrap();
    std::fs::write(root.join("d.rs"), "").unwrap();
    let (mut dirs, mut files) = (Vec::new(), Vec::new());
    walk(&root, true, &mut dirs);
    walk(&root, false, &mut files);
    std::fs::remove_dir_all(&root).unwrap();
    dirs.sort();
    files.sort();
    assert_eq!(dirs, [root.join("a"), root.join("a/b"), root.join("c")]);
    assert_eq!(files, [root.join("a/b/x.rs"), root.join("d.rs")]);
}

#[test]
fn baseline_records_end_with_their_number() {
    let text = "\
// cell <owner> <target> <n>: n production files of <owner> name <target>.
cell exec vm 3
deep exec vm 2
pub exec 41
dir src 7
";
    assert_eq!(limits(text, "cell"), BTreeMap::from([("cell exec vm".to_owned(), 3)]));
    assert_eq!(limits(text, "deep"), BTreeMap::from([("deep exec vm".to_owned(), 2)]));
    assert_eq!(limits(text, "pub"), BTreeMap::from([("pub exec".to_owned(), 41)]));
    assert_eq!(limits(text, "dir"), BTreeMap::from([("dir src".to_owned(), 7)]));
    assert!(limits(text, "byname").is_empty());
}

#[test]
fn a_record_may_only_shrink() {
    let allowed = limits("deep exec vm 2\ndeep exec gc 1\n", "deep");
    let (grown, shrank) = compare(BTreeMap::from([
        ("deep exec vm".to_owned(), (3, vec!["src/exec/x.rs (3)".to_owned()])),
        ("deep exec gc".to_owned(), (0, vec![])),
        ("deep exec pal".to_owned(), (1, vec!["src/exec/y.rs (1)".to_owned()])),
    ]), &allowed);
    assert_eq!(grown, [
        "deep exec pal: 1 (baseline 0)\n    src/exec/y.rs (1)\n",
        "deep exec vm: 3 (baseline 2)\n    src/exec/x.rs (3)\n",
    ]);
    assert_eq!(shrank, ["deep exec gc: 0 < 1"]);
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
/// Private `z42_*` dynamic-load entry points that are intentionally omitted from public C headers.
const INTERNAL_C_EXPORTS: &[(&str, &str)] = &[("src/cli.rs", "z42_main_v1")];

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

fn parse_header_z42_fns(src: &str) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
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

#[test]
fn c_exports_follow_layout_and_match_headers() {
    use std::collections::BTreeSet;

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = production();
    let mut legacy_attr = Vec::new();
    let mut misplaced = Vec::new();
    let mut rust_public = BTreeSet::new();
    let mut rust_private = BTreeSet::new();

    for (rel, refs) in &files {
        for export in &refs.c_exports {
            if !export.unsafe_attr {
                legacy_attr.push(format!("{rel}: {}", export.name));
            }
            if !export.name.starts_with("z42_") {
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
        Z42Error z42_last_error(void);
        Z42HostStatus z42_host_initialize(const Z42HostConfig* cfg);
    "#;
    let parsed: Vec<_> = parse_header_z42_fns(header).into_iter().collect();
    assert_eq!(parsed, vec!["z42_host_initialize", "z42_last_error"]);
}
