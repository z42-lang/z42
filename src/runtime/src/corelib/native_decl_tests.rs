//! add-native-decl-consistency-check: the stdlib's `[Native("__x")]` declarations and the
//! VM's registered provider catalog are two hand-maintained lists that must agree. Before this test the
//! first sign of drift was a load-time `unknown builtin` panic when the mismatched function
//! was first resolved (and only if that code path ran). The test scans `src/libraries/**/*.z42`
//! at `cargo test` time and enforces both directions:
//!
//! * every declared `[Native("__x")]` name must exist in registered provider catalog (a typo / a removed builtin
//!   fails here, not at runtime);
//! * every registered provider catalog name must be declared somewhere in the stdlib **or** be on the explicit
//!   allowlist of names that are legitimately never declared in z42 source (emitted directly by
//!   the compiler / used by the VM internally / host-only). Adding a builtin without declaring
//!   it and without extending the allowlist fails here, which keeps the allowlist honest.
//!
//! * **（split-null-sentinel-channels ④）** 声明的返回类型是否 `void` 必须与表项的
//!   `RetKind::Void` 一致。没有这一条，下次加 builtin 时两边会悄悄漂开：一个声明为
//!   `void` 的 builtin 若登出 `RetKind::Str`，它就又能产出 `Value` 了 ——
//!   而「用 `Value::Null` 表示无返回值」正是本 change 要消掉的那个混用。
//!
//! P1-8 批次 12b 后表里只有类型化 builtin；删表项的判据照旧——「已发布种子里还有没有
//! z42 源声明这个名字」（`strings -n 3 | grep <name>`，必须先 strings；直接 grep 二进制
//! 会假缺席）。
//!
//! Only the positional `[Native("__x")]` form is checked: the `[Native(lib=..., entry=...)]`
//! form binds to native extensions (`crates/z42-compression/src/registration.rs`), not to registered provider catalog.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};



/// Builtins that are intentionally absent from every `[Native]` declaration in `src/libraries`.
/// Keep this list minimal and documented — an entry here is a claim that the name is consumed by
/// something other than stdlib source.
const UNDECLARED_ALLOWLIST: &[(&str, &str)] = &[
    // Emitted directly by the compiler (value boxing lowering), never spelled in stdlib source.
    ("__box_prim",   "compiler-emitted: add-primitive-value-boxing"),
    ("__box_struct", "compiler-emitted: add-struct-value-semantics"),
    ("__box_imported_struct", "compiler-emitted: imported struct boxing with a closed identity"),
    ("__struct_field_receiver", "compiler-emitted: frame-local view of an inline struct field"),
    ("__project_interface", "compiler-emitted: implicit interface variance"),
    ("__adapt_imported_struct", "compiler-emitted: imported struct cast layout"),
    // Emitted by the compiler for `available!(X)`. Doubly undeclarable: it is never spelled in
    // stdlib source, AND on the normal path it never *executes* — `fold_availability` replaces
    // the call with a `ConstBool` at module load. The runtime impl is a diagnostic fallback
    // (debug_assert on reach) whose whole job is to make "the fold pass didn't run" loud.
    ("__sym_available", "compiler-emitted: add-symbol-availability-macro"),
    // Emitted by the compiler for `methodof(Type.Member(sig))`. The overload is resolved at
    // bind time and lowered to `__methodof("<declaring FQN>.<RegKey>")`, so the name never
    // appears in stdlib source — the same shape as `__box_prim`/`__box_struct`.
    ("__methodof", "compiler-emitted: add-method-reference"),
    // Current MethodInfo.Invoke forwards suspension via __method_invoke_async.
    // Remove this entry and the blocking builtin once supported seed z42.core packages
    // no longer bind MethodInfo.Invoke to the old name.
    ("__method_invoke", "bootstrap: blocking MethodInfo.Invoke in published seed SDKs"),
    // Emitted by the compiler for `fieldof(Type.Field)` / `propertyof(Type.Prop)`. The
    // member is resolved at bind time and lowered to `__fieldof("<declaring FQN>.<Name>")`
    // / `__propertyof("<declaring FQN>.<Name>")` — same shape as `__methodof`.
    ("__fieldof",   "compiler-emitted: add-field-property-reference"),
    ("__propertyof","compiler-emitted: add-field-property-reference"),
    // Emitted by the compiler for a **class-level** `typeof(T)` — lowered to
    // `__class_type_arg(this, <classParamIndex>)`, reading the receiver's per-instance
    // `type_args`. Same shape as `__box_prim`/`__methodof`: the name never appears in stdlib
    // source, and there is no z42-callable surface for it (the index is a compile-time fact).
    ("__class_type_arg", "compiler-emitted: fix-class-level-typeof"),
    ("__class_default", "compiler-emitted: 继承链按声明类寻址（类级 default(T)）"),
    // Invoked by the VM itself (boxed-struct `GetHashCode` protocol intercept in exec/ops/vcall),
    // and emitted by the compiler at statically-typed struct `GetHashCode()` sites (any
    // representation — no box).
    // Emitted by the compiler for struct `==`/`!=` and unoverridden `Equals` on float-free
    // layouts — a single-instruction value comparison over any struct representation.
    ("__struct_eq", "compiler-emitted: add-struct-value-eq-fastpath"),
    ("__struct_eq_same_type", "compiler-emitted: same closed imported struct type"),
    ("__struct_copy_region", "compiler-emitted: raw region copy for CUnion/Explicit/Size structs"),
    ("__native_read_i8", "compiler-emitted: off-heap i8 load for extern fields and Ptr<T>"),
    ("__native_read_u8", "compiler-emitted: off-heap u8 load for extern fields and Ptr<T>"),
    ("__native_read_i16", "compiler-emitted: off-heap i16 load for extern fields and Ptr<T>"),
    ("__native_read_u16", "compiler-emitted: off-heap u16 load for extern fields and Ptr<T>"),
    ("__native_read_i32", "compiler-emitted: off-heap i32 load for extern fields and Ptr<T>"),
    ("__native_read_u32", "compiler-emitted: off-heap u32 load for extern fields and Ptr<T>"),
    ("__native_read_i64", "compiler-emitted: off-heap i64 load for extern fields and Ptr<T>"),
    ("__native_read_u64", "compiler-emitted: off-heap u64 load for extern fields and Ptr<T>"),
    ("__native_read_f32", "compiler-emitted: off-heap f32 load for extern fields and Ptr<T>"),
    ("__native_read_f64", "compiler-emitted: off-heap f64 load for extern fields and Ptr<T>"),
    ("__native_read_bool", "compiler-emitted: off-heap bool load for extern fields and Ptr<T>"),
    ("__native_read_char", "compiler-emitted: off-heap char load for extern fields and Ptr<T>"),
    ("__native_read_struct_into", "compiler-emitted: off-heap struct load for extern fields and Ptr<T>"),
    ("__native_write_i8", "compiler-emitted: off-heap i8 store for extern fields and Ptr<T>"),
    ("__native_write_u8", "compiler-emitted: off-heap u8 store for extern fields and Ptr<T>"),
    ("__native_write_i16", "compiler-emitted: off-heap i16 store for extern fields and Ptr<T>"),
    ("__native_write_u16", "compiler-emitted: off-heap u16 store for extern fields and Ptr<T>"),
    ("__native_write_i32", "compiler-emitted: off-heap i32 store for extern fields and Ptr<T>"),
    ("__native_write_u32", "compiler-emitted: off-heap u32 store for extern fields and Ptr<T>"),
    ("__native_write_i64", "compiler-emitted: off-heap i64 store for extern fields and Ptr<T>"),
    ("__native_write_u64", "compiler-emitted: off-heap u64 store for extern fields and Ptr<T>"),
    ("__native_write_f32", "compiler-emitted: off-heap f32 store for extern fields and Ptr<T>"),
    ("__native_write_f64", "compiler-emitted: off-heap f64 store for extern fields and Ptr<T>"),
    ("__native_write_bool", "compiler-emitted: off-heap bool store for extern fields and Ptr<T>"),
    ("__native_write_char", "compiler-emitted: off-heap char store for extern fields and Ptr<T>"),
    ("__native_write_struct", "compiler-emitted: off-heap struct store for extern fields and Ptr<T>"),
    ("__union_pack_slot", "compiler-emitted: materialize a packed union before boxing"),
    ("__union_unpack_slot", "compiler-emitted: recover a packed union after unboxing"),
    ("__union_cell", "compiler-emitted: read a frame union cell"),
    ("__union_ref", "compiler-emitted: read a frame union reference slot"),
    ("__union_store", "compiler-emitted: replace a frame union value"),
    ("__union_array_read", "compiler-emitted: copy an inline union into a frame slot"),
    ("__union_static_read", "compiler-emitted: copy a static union into a frame slot"),
    ("__union_static_write", "compiler-emitted: replace a static union value"),
    ("__union_field_tag", "compiler-emitted: read an inline union discriminant"),
    ("__union_field_read", "compiler-emitted: read an inline union instance field"),
    ("__union_struct_read_word", "compiler-emitted: read a packed union field of a struct"),
    ("__union_struct_read", "compiler-emitted: copy a union field of a struct into a frame slot"),
    ("__union_struct_write", "compiler-emitted: replace a union field of a struct"),
    ("__async_suspend", "compiler-emitted: await suspend barrier on direct async call"),
    ("__sync_await", "compiler-emitted: sync bridge on direct async call"),
    ("__sync_task", "compiler-emitted: sync bridge on Task handle"),
    ("__task_wait_any_success", "bootstrap: Task.WhenAny in published seed SDKs"),
    ("__task_find_first_completed", "bootstrap: Task.WhenAny in published seed SDKs"),
    // 🪦 store-sync-values-in-heap 阶段 2 已落地：旧同步原语的 19 条豁免连同它们的
    // 表槽、`corelib/sync.rs`、三个 registry 一并删除 —— 所以这里**不再需要**对应条目。
    //
    // 📌 删得掉的依据（读码核实，与本文件原注的说法不同）：zbc 存的是 builtin **名字**，
    // `BuiltinId` 是 resolver 在加载期按名填的派发令牌、不跨进程持久化 ⇒ 抽掉槽位不会让既有 zbc
    // 错位。真正的判据是「已发布种子里还有没有 z42 源声明这个名字」，按归档
    // `2026-09-14-store-sync-values-in-heap` 规定的 `strings -n 3 | grep` 核过：0 引用。
];

/// 扫描根 —— **两个都要**（relocate-compiler-domain-libs）：用户 stdlib 在
/// `src/libraries/`，编译器域（`z42.scripting` / `z42.package` / `z42c.*` …）在 `src/compiler/`。
/// 只扫前者时 `__repl_complete_probe` / `__repl_member_names` / `__load_bytecode_in_memory`
/// 当场变成「未声明」——它们声明在 `z42.scripting` 里，而那个包挪去了 `src/compiler/`。
fn z42_source_roots() -> Vec<PathBuf> {
    let base = Path::new(env!("Z42_RUNTIME_DIR"));
    vec![base.join("../libraries"), base.join("../compiler"), base.join("../toolchain/interactive")]
}

fn collect_z42_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_z42_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "z42") {
            out.push(p);
        }
    }
}

/// `[Native("__name")]` occurrences outside line comments. Returns (name, "file:line").
fn declared_natives() -> Vec<(String, String)> {
    declared_natives_full().into_iter().map(|(n, _, w)| (n, w)).collect()
}

/// 同上，外加**声明的返回类型是不是 `void`**（split-null-sentinel-channels ④）。
///
/// 判据：`[Native("__x")]` 之后（同一行的剩余部分，或随后第一行非空非注释）的声明里
/// 是否出现 `void` 后紧跟一个标识符 —— 即 `... void Name(...)`。这是与 `declared_natives`
/// 同一套启发式扫描（本文件一贯手法），足以覆盖 stdlib 的实际写法。
fn declared_natives_full() -> Vec<(String, bool, String)> {
    let roots = z42_source_roots();
    let mut files = Vec::new();
    for root in &roots {
        collect_z42_files(root, &mut files);
    }
    assert!(!files.is_empty(), "no .z42 files under {:?}", roots);
    let mut out = Vec::new();
    for f in files {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        for (ln, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            let mut rest = code;
            // 两种形态同 loop 收集:位置参数 `[Native("__x")]` 与 ext 库形态
            // `[Native(lib = "...", entry = "__x")]`(P1-8 批次 9 起 entry 名进主表,
            // typed builtin 的名字即 entry 名)。entry 出现在 lib 之后,先扫到谁处理谁。
            loop {
                let (i, off, tagged) = match (
                    rest.find("[Native(\""),
                    rest.find("entry = \""),
                ) {
                    (Some(a), Some(b)) if b < a => (b, "entry = \"".len(), true),
                    (Some(a), _) => (a, "[Native(\"".len(), false),
                    (None, Some(b)) => (b, "entry = \"".len(), true),
                    (None, None) => break,
                };
                let _ = tagged;
                let after = &rest[i + off..];
                if let Some(end) = after.find('"') {
                    let name = &after[..end];
                    if name.starts_with("__") {
                        let rel = roots.iter()
                            .find_map(|r| f.strip_prefix(r).ok())
                            .unwrap_or(&f)
                            .display().to_string();
                        // 声明体 = 本行 `[Native(..)]` 之后的剩余部分；为空则往下找第一行
                        // 非空非注释（stdlib 两种写法都有）。
                        // `end` 指向关闭引号 ⇒ 从 end+1 起，再剥掉 `)]` 与空白。
                        let tail = after[end + 1..].trim_start_matches(&[')', ']', ' ', '\t'][..]);
                        let decl: String = if !tail.trim().is_empty() {
                            tail.to_string()
                        } else {
                            text.lines().skip(ln + 1)
                                .map(|l| l.trim())
                                .find(|l| !l.is_empty() && !l.starts_with("//"))
                                .unwrap_or("").to_string()
                        };
                        let is_void = decl.split_whitespace().collect::<Vec<_>>()
                            .windows(2)
                            .any(|w| w[0] == "void"
                                 && w[1].chars().next().is_some_and(|c| c.is_alphabetic() || c == '_'));
                        out.push((name.to_string(), is_void, format!("{}:{}", rel, ln + 1)));
                    }
                    rest = &after[end..];
                } else {
                    break;
                }
            }
        }
    }
    out
}

fn registered_functions() -> Vec<(&'static str, bool)> {
    let registry = crate::vm::core_registry();
    let mut functions: Vec<_> = registry.functions().iter()
        .map(|function| (function.name, function.ret == crate::exec::builtin_abi::RetKind::Void)).collect();
    for module in registry.modules() {
        functions.extend(module.functions().map(|(name, function)| (name, function.result == z42_abi::module::Z42_NATIVE_VALUE_VOID)));
    }
    // Test the libraries' own descriptors directly. Runtime Core initialization
    // must not pre-register independent modules just to support this audit.
    let repl = unsafe { crate::interop::module::NativeModule::parse(z42_repl::z42_repl_module()) }.unwrap();
    let compression = unsafe { crate::interop::module::NativeModule::declaration(z42_compression::registration::declaration()) }.unwrap();
    let crypto = unsafe { crate::interop::module::NativeModule::declaration(z42_crypto::registration::declaration()) }.unwrap();
    for module in [&repl, &compression, &crypto] {
        functions.extend(module.functions().map(|(name, function)| (name, function.result == z42_abi::module::Z42_NATIVE_VALUE_VOID)));
    }
    functions
}

#[test]
fn every_declared_native_has_a_builtin() {
    let table: BTreeSet<&str> = registered_functions().into_iter().map(|(name, _)| name).collect();
    let missing: Vec<String> = declared_natives().into_iter()
        .filter(|(name, _)| !table.contains(name.as_str()))
        .map(|(name, at)| format!("{name} (declared at {at})"))
        .collect();
    assert!(missing.is_empty(),
        "stdlib declares [Native] names with no crate::vm::core_functions() entry (add the Rust builtin or fix the name):\n  {}",
        missing.join("\n  "));
}

#[test]
fn every_builtin_is_declared_or_allowlisted() {
    let declared: BTreeSet<String> = declared_natives().into_iter().map(|(n, _)| n).collect();
    let allow: BTreeSet<&str> = UNDECLARED_ALLOWLIST.iter().map(|(n, _)| *n).collect();
    // `__test_abi_*`: the builtin ABI's own test builtins (`exec::call::builtin_abi::test_builtins`,
    // registered under `cfg(test)` only).
    let undeclared: Vec<&str> = registered_functions().into_iter().map(|(name, _)| name)
        .filter(|n| !declared.contains(*n) && !allow.contains(n) && !n.starts_with("__test_abi_"))
        .collect();
    assert!(undeclared.is_empty(),
        "crate::vm::core_functions() entries neither declared via [Native] in src/libraries nor allowlisted \
         (declare them in stdlib, or add to UNDECLARED_ALLOWLIST with a reason):\n  {}",
        undeclared.join("\n  "));
    // The allowlist must not go stale either: an allowlisted name that IS now declared should
    // simply be removed from the allowlist.
    let stale: Vec<&str> = allow.iter().copied().filter(|n| declared.contains(*n)).collect();
    assert!(stale.is_empty(),
        "UNDECLARED_ALLOWLIST entries are now declared in stdlib — drop them from the allowlist:\n  {}",
        stale.join("\n  "));
    // …and must only name real builtins.
    let table: BTreeSet<&str> = registered_functions().into_iter().map(|(name, _)| name).collect();
    let unknown: Vec<&str> = allow.iter().copied().filter(|n| !table.contains(n)).collect();
    assert!(unknown.is_empty(),
        "UNDECLARED_ALLOWLIST names are not crate::vm::core_functions() at all:\n  {}", unknown.join("\n  "));
}

/// 🔴 stdlib 声明的 `void` ⟺ 表项的 `RetKind` 是 `Void`（split-north-null ④ 的闭环门）。
///
/// **为什么需要它**：builtin 的 Rust 签名决定 `RetKind`，与 stdlib 声明的返回类型
/// 必须一致。漂开的后果不是崩，而是**悄悄退回旧行为** —— 一个 `void` builtin 登出
/// 非 Void 的 `RetKind` 就又能产出 `Value` 了，而「用 `Value::Null` 表示无返回值」
/// 正是本 change 要消掉的混用。名字那两条方向的对账已在上面；这条管「味」。
#[test]
fn declared_voidness_matches_the_builtin_table() {
    let table: std::collections::BTreeMap<&str, bool> =
        registered_functions().into_iter().collect();
    let mut bad = Vec::new();
    for (name, decl_void, where_) in declared_natives_full() {
        let Some(&tbl_void) = table.get(name.as_str()) else { continue };  // 名字那条门管这格
        if decl_void != tbl_void {
            bad.push(format!(
                "  {name}: stdlib 声明{}，而 crate::vm::core_functions() 的 RetKind 是{}  ({where_})",
                if decl_void { "返回 void" } else { "有返回值" },
                if tbl_void { "Void" } else { "非 Void" },
            ));
        }
    }
    bad.sort();
    bad.dedup();
    assert!(
        bad.is_empty(),
        "stdlib 的 [Native] 返回类型与 crate::vm::core_functions() 的 RetKind 登记不一致：\n{}\n\
         修法：让 Rust 签名与声明一致——声明 void 的返回 `()`（`RetKind::Void`），\n\
         有返回值的返回具体值类型。\n\
         （change split-null-sentinel-channels ④：void 不再用 `Value::Null` 表示）",
        bad.join("\n")
    );
}
